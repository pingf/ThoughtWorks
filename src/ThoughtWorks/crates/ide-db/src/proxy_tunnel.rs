//! Local TCP forwarder that tunnels database connections (PostgreSQL, MySQL,
//! SQL Server, Oracle) through a configured SOCKS5h or HTTP CONNECT proxy.

#![allow(dead_code)]

use base64::Engine;
use ide_core::proxy_settings::{ProxyKind, ProxySettings};
use ide_core::{CancellationToken, IdeError, IdeResult, error::ErrorKind};
use parking_lot::Mutex;
use std::net::IpAddr;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_HTTP_HEADER_BYTES: usize = 16 * 1024;

/// A local TCP listener forwarding each accepted connection to `(target_host, target_port)`
/// through `proxy` (SOCKS5h with remote DNS resolution, or HTTP CONNECT).
pub(crate) struct ProxyTunnel {
    port: u16,
    proxy: ProxySettings,
    target_host: String,
    target_port: u16,
    label: String,
    last_error: Arc<Mutex<Option<String>>>,
    cancel: CancellationToken,
    closed: Arc<AtomicBool>,
}

impl ProxyTunnel {
    pub(crate) async fn open(proxy: ProxySettings, target_host: String, target_port: u16) -> IdeResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| IdeError::new(ErrorKind::Io, format!("proxy tunnel bind: {e}")))?;
        let port = listener
            .local_addr()
            .map_err(|e| IdeError::new(ErrorKind::Io, format!("proxy tunnel addr: {e}")))?
            .port();
        let scheme = match proxy.kind {
            ProxyKind::Socks => "socks5h",
            ProxyKind::Http => "http",
        };
        let label = format!("{scheme}://{}:{}", proxy.host.trim(), proxy.port);
        let last_error = Arc::new(Mutex::new(None));
        let cancel = CancellationToken::new();
        let closed = Arc::new(AtomicBool::new(false));

        let loop_proxy = proxy.clone();
        let loop_host = target_host.clone();
        let loop_err = last_error.clone();
        let loop_cancel = cancel.clone();
        let loop_closed = closed.clone();

        tokio::spawn(async move {
            loop {
                let accepted = tokio::select! {
                    () = loop_cancel.cancelled() => break,
                    res = listener.accept() => res,
                };
                let (mut local, _) = match accepted {
                    Ok(pair) => pair,
                    Err(e) => {
                        tracing::warn!("db proxy tunnel accept error: {e}");
                        break;
                    }
                };
                let conn_proxy = loop_proxy.clone();
                let conn_host = loop_host.clone();
                let conn_err = loop_err.clone();
                let conn_cancel = loop_cancel.clone();
                tokio::spawn(async move {
                    let _ = local.set_nodelay(true);
                    let upstream = tokio::select! {
                        () = conn_cancel.cancelled() => return,
                        res = tokio::time::timeout(
                            HANDSHAKE_TIMEOUT,
                            connect_via_proxy(&conn_proxy, &conn_host, target_port),
                        ) => match res {
                            Ok(Ok(stream)) => stream,
                            Ok(Err(msg)) => {
                                tracing::warn!("db proxy tunnel handshake failed: {msg}");
                                *conn_err.lock() = Some(msg);
                                return;
                            }
                            Err(_) => {
                                let msg = format!(
                                    "timed out connecting to proxy {}:{}",
                                    conn_proxy.host.trim(),
                                    conn_proxy.port
                                );
                                tracing::warn!("db proxy tunnel: {msg}");
                                *conn_err.lock() = Some(msg);
                                return;
                            }
                        },
                    };
                    *conn_err.lock() = None;
                    let mut remote = upstream;
                    let _ = remote.set_nodelay(true);
                    tokio::select! {
                        () = conn_cancel.cancelled() => {}
                        _ = tokio::io::copy_bidirectional(&mut local, &mut remote) => {}
                    }
                });
            }
            loop_closed.store(true, Ordering::Relaxed);
        });

        Ok(Self { port, proxy, target_host, target_port, label, last_error, cancel, closed })
    }

    pub(crate) fn port(&self) -> u16 {
        self.port
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }

    pub(crate) fn matches(&self, proxy: &ProxySettings, target_host: &str, target_port: u16) -> bool {
        !self.is_closed() && &self.proxy == proxy && self.target_host == target_host && self.target_port == target_port
    }

    pub(crate) fn matches_proxy(&self, proxy: &ProxySettings) -> bool {
        !self.is_closed()
            && &self.proxy == proxy
            && matches!(proxy.route(Some(&self.target_host)), ide_core::proxy_settings::ProxyRoute::Via(_))
    }

    pub(crate) fn label(&self) -> &str {
        &self.label
    }

    pub(crate) fn last_error(&self) -> Option<String> {
        self.last_error.lock().clone()
    }
}

impl Drop for ProxyTunnel {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Relaxed);
        self.cancel.cancel();
    }
}

async fn connect_via_proxy(proxy: &ProxySettings, target_host: &str, target_port: u16) -> Result<TcpStream, String> {
    let proxy_host = proxy.host.trim();
    let mut stream = TcpStream::connect((proxy_host, proxy.port))
        .await
        .map_err(|e| format!("cannot connect to proxy {proxy_host}:{}: {e}", proxy.port))?;
    match proxy.kind {
        ProxyKind::Socks => socks5h_handshake(&mut stream, proxy, target_host, target_port).await?,
        ProxyKind::Http => http_connect_handshake(&mut stream, proxy, target_host, target_port).await?,
    }
    Ok(stream)
}

/// RFC 1928 + RFC 1929 SOCKS5 handshake with remote DNS resolution (`socks5h`, ATYP = 0x03).
async fn socks5h_handshake(
    stream: &mut TcpStream,
    proxy: &ProxySettings,
    target_host: &str,
    target_port: u16,
) -> Result<(), String> {
    let use_auth = proxy.authenticate && !proxy.login.is_empty();
    if use_auth {
        stream.write_all(&[0x05, 0x02, 0x00, 0x02]).await.map_err(|e| format!("SOCKS5 greeting write: {e}"))?;
    } else {
        stream.write_all(&[0x05, 0x01, 0x00]).await.map_err(|e| format!("SOCKS5 greeting write: {e}"))?;
    }

    let mut method_resp = [0u8; 2];
    stream.read_exact(&mut method_resp).await.map_err(|e| format!("SOCKS5 greeting read: {e}"))?;
    if method_resp[0] != 0x05 {
        return Err(format!("invalid SOCKS5 server version: {}", method_resp[0]));
    }
    match method_resp[1] {
        0x00 => {}
        0x02 => {
            if !use_auth {
                return Err("SOCKS5 proxy requires username/password authentication".into());
            }
            let user = proxy.login.as_bytes();
            let pass = proxy.password.as_bytes();
            if user.len() > 255 || pass.len() > 255 {
                return Err("SOCKS5 username or password exceeds 255 bytes".into());
            }
            let mut auth_req = Vec::with_capacity(3 + user.len() + pass.len());
            auth_req.push(0x01);
            auth_req.push(user.len() as u8);
            auth_req.extend_from_slice(user);
            auth_req.push(pass.len() as u8);
            auth_req.extend_from_slice(pass);
            stream.write_all(&auth_req).await.map_err(|e| format!("SOCKS5 auth write: {e}"))?;
            let mut auth_resp = [0u8; 2];
            stream.read_exact(&mut auth_resp).await.map_err(|e| format!("SOCKS5 auth read: {e}"))?;
            if auth_resp[1] != 0x00 {
                return Err("SOCKS5 proxy authentication failed".into());
            }
        }
        0xFF => return Err("SOCKS5 proxy rejected authentication methods".into()),
        other => return Err(format!("unsupported SOCKS5 auth method: 0x{other:02x}")),
    }

    let mut req = Vec::with_capacity(7 + target_host.len());
    req.extend_from_slice(&[0x05, 0x01, 0x00]); // VER=5, CMD=CONNECT, RSV=0
    match target_host.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => {
            req.push(0x01);
            req.extend_from_slice(&ip.octets());
        }
        Ok(IpAddr::V6(ip)) => {
            req.push(0x04);
            req.extend_from_slice(&ip.octets());
        }
        Err(_) => {
            let host_bytes = target_host.as_bytes();
            if host_bytes.len() > 255 {
                return Err(format!("target host too long for SOCKS5: {target_host}"));
            }
            req.push(0x03); // DOMAINNAME — resolved by the proxy (socks5h)
            req.push(host_bytes.len() as u8);
            req.extend_from_slice(host_bytes);
        }
    }
    req.extend_from_slice(&target_port.to_be_bytes());
    stream.write_all(&req).await.map_err(|e| format!("SOCKS5 connect write: {e}"))?;

    let mut header = [0u8; 4];
    stream.read_exact(&mut header).await.map_err(|e| format!("SOCKS5 connect read: {e}"))?;
    if header[0] != 0x05 {
        return Err(format!("invalid SOCKS5 reply version: {}", header[0]));
    }
    if header[1] != 0x00 {
        let reason = match header[1] {
            0x01 => "general SOCKS server failure",
            0x02 => "connection not allowed by ruleset",
            0x03 => "network unreachable",
            0x04 => "host unreachable",
            0x05 => "connection refused",
            0x06 => "TTL expired",
            0x07 => "command not supported",
            0x08 => "address type not supported",
            _ => "unknown error",
        };
        return Err(format!("SOCKS5 proxy rejected {target_host}:{target_port}: {reason} (0x{:02x})", header[1]));
    }
    // Consume BND.ADDR + BND.PORT before handing the stream to the database driver.
    match header[3] {
        0x01 => {
            let mut skip = [0u8; 6];
            stream.read_exact(&mut skip).await.map_err(|e| format!("SOCKS5 reply addr read: {e}"))?;
        }
        0x04 => {
            let mut skip = [0u8; 18];
            stream.read_exact(&mut skip).await.map_err(|e| format!("SOCKS5 reply addr read: {e}"))?;
        }
        0x03 => {
            let mut len = [0u8; 1];
            stream.read_exact(&mut len).await.map_err(|e| format!("SOCKS5 reply domain len: {e}"))?;
            let mut skip = vec![0u8; len[0] as usize + 2];
            stream.read_exact(&mut skip).await.map_err(|e| format!("SOCKS5 reply domain read: {e}"))?;
        }
        other => return Err(format!("unknown SOCKS5 reply ATYP: 0x{other:02x}")),
    }
    Ok(())
}

/// HTTP CONNECT tunnel handshake for HTTP proxies.
async fn http_connect_handshake(
    stream: &mut TcpStream,
    proxy: &ProxySettings,
    target_host: &str,
    target_port: u16,
) -> Result<(), String> {
    let authority = if target_host.contains(':') && !target_host.starts_with('[') {
        format!("[{target_host}]:{target_port}")
    } else {
        format!("{target_host}:{target_port}")
    };
    let mut req = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n");
    if proxy.authenticate && !proxy.login.is_empty() {
        let token = base64::engine::general_purpose::STANDARD.encode(format!("{}:{}", proxy.login, proxy.password));
        req.push_str(&format!("Proxy-Authorization: Basic {token}\r\n"));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await.map_err(|e| format!("HTTP CONNECT write: {e}"))?;

    let mut buf = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    while buf.len() < MAX_HTTP_HEADER_BYTES {
        stream.read_exact(&mut byte).await.map_err(|e| format!("HTTP CONNECT response read: {e}"))?;
        buf.push(byte[0]);
        if buf.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    if !buf.ends_with(b"\r\n\r\n") {
        return Err("HTTP proxy CONNECT response headers too large".into());
    }
    let header_text = String::from_utf8_lossy(&buf);
    let status_line = header_text.lines().next().unwrap_or("").trim();
    let code = status_line.split_whitespace().nth(1).and_then(|s| s.parse::<u16>().ok());
    match code {
        Some(200) => Ok(()),
        Some(407) => Err("HTTP proxy authentication required (407)".into()),
        Some(c) => Err(format!("HTTP proxy rejected CONNECT to {authority}: {status_line} ({c})")),
        None => Err(format!("invalid HTTP proxy CONNECT response: {status_line}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ide_core::proxy_settings::ProxyMode;

    #[tokio::test]
    async fn socks5h_tunnel_forwards_domain_and_auth() {
        // Mock SOCKS5 server that requires username/password auth and echoes back bytes.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut greet = [0u8; 4];
            s.read_exact(&mut greet).await.unwrap();
            assert_eq!(greet, [0x05, 0x02, 0x00, 0x02]);
            s.write_all(&[0x05, 0x02]).await.unwrap();

            // RFC 1929 auth
            let mut ver_ulen = [0u8; 2];
            s.read_exact(&mut ver_ulen).await.unwrap();
            assert_eq!(ver_ulen[0], 0x01);
            let mut user = vec![0u8; ver_ulen[1] as usize];
            s.read_exact(&mut user).await.unwrap();
            let mut plen = [0u8; 1];
            s.read_exact(&mut plen).await.unwrap();
            let mut pass = vec![0u8; plen[0] as usize];
            s.read_exact(&mut pass).await.unwrap();
            assert_eq!(user, b"alice");
            assert_eq!(pass, b"secret");
            s.write_all(&[0x01, 0x00]).await.unwrap();

            // CONNECT with ATYP=0x03 (socks5h domain name)
            let mut head = [0u8; 4];
            s.read_exact(&mut head).await.unwrap();
            assert_eq!(head, [0x05, 0x01, 0x00, 0x03]);
            let mut dlen = [0u8; 1];
            s.read_exact(&mut dlen).await.unwrap();
            let mut domain = vec![0u8; dlen[0] as usize];
            s.read_exact(&mut domain).await.unwrap();
            let mut port = [0u8; 2];
            s.read_exact(&mut port).await.unwrap();
            assert_eq!(domain, b"pg.internal.corp");
            assert_eq!(u16::from_be_bytes(port), 5432);

            // Success reply (BND.ADDR = 127.0.0.1:0)
            s.write_all(&[0x05, 0x00, 0x00, 0x01, 127, 0, 0, 1, 0, 0]).await.unwrap();

            // Echo payload
            let mut payload = [0u8; 4];
            s.read_exact(&mut payload).await.unwrap();
            s.write_all(&payload).await.unwrap();
        });

        let proxy = ProxySettings {
            mode: ProxyMode::Manual,
            kind: ProxyKind::Socks,
            host: "127.0.0.1".into(),
            port: proxy_port,
            authenticate: true,
            login: "alice".into(),
            password: "secret".into(),
            ..Default::default()
        };
        let tunnel = ProxyTunnel::open(proxy, "pg.internal.corp".into(), 5432).await.unwrap();
        let mut client = TcpStream::connect(("127.0.0.1", tunnel.port())).await.unwrap();
        client.write_all(b"ping").await.unwrap();
        let mut resp = [0u8; 4];
        client.read_exact(&mut resp).await.unwrap();
        assert_eq!(&resp, b"ping");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn http_connect_tunnel_forwards_with_basic_auth() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut buf = Vec::new();
            let mut b = [0u8; 1];
            while !buf.ends_with(b"\r\n\r\n") {
                s.read_exact(&mut b).await.unwrap();
                buf.push(b[0]);
            }
            let text = String::from_utf8(buf).unwrap();
            assert!(text.starts_with("CONNECT db.internal:5432 HTTP/1.1\r\n"));
            assert!(text.contains("Proxy-Authorization: Basic "));
            s.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await.unwrap();

            let mut payload = [0u8; 4];
            s.read_exact(&mut payload).await.unwrap();
            s.write_all(&payload).await.unwrap();
        });

        let proxy = ProxySettings {
            mode: ProxyMode::Manual,
            kind: ProxyKind::Http,
            host: "127.0.0.1".into(),
            port: proxy_port,
            authenticate: true,
            login: "bob".into(),
            password: "pw".into(),
            ..Default::default()
        };
        let tunnel = ProxyTunnel::open(proxy, "db.internal".into(), 5432).await.unwrap();
        let mut client = TcpStream::connect(("127.0.0.1", tunnel.port())).await.unwrap();
        client.write_all(b"pong").await.unwrap();
        let mut resp = [0u8; 4];
        client.read_exact(&mut resp).await.unwrap();
        assert_eq!(&resp, b"pong");
        server.await.unwrap();
    }
}
