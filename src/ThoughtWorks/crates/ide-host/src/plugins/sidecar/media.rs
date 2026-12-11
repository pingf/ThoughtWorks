//! One latest JPEG per subscribed channel. TCP ingress never waits for a consumer.
use ide_core::{CancellationToken, IdeError, IdeResult};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex as AsyncMutex, watch};

const FRAME_HEADER: usize = 9;
const MAX_FRAME: usize = 16 << 20;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_CHANNELS: usize = 16;
const MAX_SUBSCRIBERS: usize = 32;
type Frame = bytes::Bytes;

#[derive(Default)]
pub(super) struct Media {
    channels: Mutex<HashMap<String, Slot>>,
    visible: watch::Sender<bool>,
}

struct Slot {
    latest: watch::Sender<Option<Frame>>,
    consumers: usize,
    endpoint: Option<Endpoint>,
}

struct Endpoint {
    port: u16,
    stop: CancellationToken,
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

pub struct Receiver {
    media: Arc<Media>,
    channel: String,
    latest: AsyncMutex<watch::Receiver<Option<Frame>>>,
    closed: CancellationToken,
    web: AtomicBool,
}

impl Receiver {
    pub(crate) fn claim_web(&self) -> bool {
        !self.web.swap(true, Ordering::AcqRel)
    }

    pub(crate) fn cancellation(&self) -> &CancellationToken {
        &self.closed
    }

    pub(crate) async fn next(&self) -> IdeResult<Frame> {
        let Ok(mut frames) = self.latest.try_lock() else {
            return Err(IdeError::invalid("already waiting for a media frame"));
        };
        loop {
            if self.closed.is_cancelled() {
                return Err(IdeError::cancelled());
            }
            if let Some(frame) =
                frames.has_changed().ok().filter(|&yes| yes).and_then(|_| frames.borrow_and_update().clone())
            {
                return Ok(frame);
            }
            tokio::select! {
                _ = self.closed.cancelled() => return Err(IdeError::cancelled()),
                result = frames.changed() => {
                    result.map_err(|_| IdeError::cancelled())?;
                    if let Some(frame) = frames.borrow_and_update().clone() {
                        return Ok(frame);
                    }
                }
            }
        }
    }

    pub(super) fn close(&self) {
        let mut channels = self.media.channels.lock();
        if self.closed.is_cancelled() {
            return;
        }
        self.closed.cancel();
        if let Some(slot) = channels.get_mut(&self.channel) {
            slot.consumers -= 1;
            if slot.consumers == 0 {
                channels.remove(&self.channel);
            }
        }
        if channels.is_empty() {
            self.media.visible.send_replace(false);
        }
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        self.close();
    }
}

impl Media {
    pub(super) fn subscribe(self: &Arc<Self>, name: &str) -> IdeResult<Arc<Receiver>> {
        if name.is_empty()
            || name.len() > 64
            || !name.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
        {
            return Err(IdeError::invalid("invalid media channel name"));
        }
        let mut channels = self.channels.lock();
        if channels.values().map(|slot| slot.consumers).sum::<usize>() >= MAX_SUBSCRIBERS
            || (channels.len() >= MAX_CHANNELS && !channels.contains_key(name))
        {
            return Err(IdeError::unavailable("too many media subscriptions"));
        }
        let first = channels.is_empty();
        let slot = channels.entry(name.into()).or_insert_with(|| Slot {
            latest: watch::Sender::new(None),
            consumers: 0,
            endpoint: None,
        });
        slot.consumers += 1;
        let mut latest = slot.latest.subscribe();
        latest.mark_changed();
        if first {
            self.visible.send_replace(true);
        }
        Ok(Arc::new(Receiver {
            media: self.clone(),
            channel: name.into(),
            latest: AsyncMutex::new(latest),
            closed: CancellationToken::new(),
            web: AtomicBool::new(false),
        }))
    }

    pub(super) fn is_visible(&self) -> bool {
        *self.visible.borrow()
    }

    pub(super) fn visibility(&self) -> watch::Receiver<bool> {
        self.visible.subscribe()
    }

    pub(super) async fn open(self: &Arc<Self>, name: &str, token: &str, peer: &CancellationToken) -> IdeResult<u16> {
        {
            let channels = self.channels.lock();
            let slot = channels.get(name).ok_or_else(|| IdeError::unavailable("media channel has no subscribers"))?;
            if let Some(endpoint) = &slot.endpoint
                && !endpoint.stop.is_cancelled()
            {
                return Ok(endpoint.port);
            }
        }
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
        let port = listener.local_addr()?.port();
        let stop = peer.child_token();
        let mut channels = self.channels.lock();
        let slot = channels.get_mut(name).ok_or_else(|| IdeError::unavailable("media channel has no subscribers"))?;
        if let Some(endpoint) = &slot.endpoint
            && !endpoint.stop.is_cancelled()
        {
            return Ok(endpoint.port);
        }
        slot.endpoint = Some(Endpoint { port, stop: stop.clone() });
        let incoming = slot.latest.clone();
        let token = token.to_owned();
        tokio::spawn(async move {
            let _guard = stop.clone().drop_guard();
            tokio::select! {
                _ = stop.cancelled() => {}
                stream = authenticate(&listener, token.as_bytes()) => {
                    // The authenticated connection is the only producer for this listener.
                    drop(listener);
                    if let Ok(mut stream) = stream {
                        tokio::select! {
                            _ = stop.cancelled() => {}
                            _ = receive(&mut stream, &incoming) => {}
                        }
                    }
                }
            }
        });
        Ok(port)
    }
}

async fn authenticate(listener: &TcpListener, token: &[u8]) -> std::io::Result<TcpStream> {
    loop {
        let (mut stream, _) = listener.accept().await?;
        let mut presented = [0u8; 64];
        if tokio::time::timeout(HANDSHAKE_TIMEOUT, stream.read_exact(&mut presented)).await.is_ok_and(|r| r.is_ok())
            && presented.iter().zip(token).fold(0u8, |diff, (a, b)| diff | (a ^ b)) == 0
        {
            return Ok(stream);
        }
    }
}

async fn receive(stream: &mut TcpStream, latest: &watch::Sender<Option<Frame>>) -> std::io::Result<()> {
    loop {
        let size = stream.read_u32().await? as usize;
        if !(FRAME_HEADER + 1..=MAX_FRAME).contains(&size) {
            return Err(std::io::Error::other("invalid media frame length"));
        }
        let mut data = vec![0; size];
        stream.read_exact(&mut data).await?;
        if data[0] != 0 || data[5..7] == [0, 0] || data[7..9] == [0, 0] {
            return Err(std::io::Error::other("invalid media frame header"));
        }
        latest.send_replace(Some(data.into()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    #[tokio::test]
    async fn no_subscribers_no_port_and_slow_consumers_get_only_the_latest_frame() {
        let media = Arc::new(Media::default());
        let stop = CancellationToken::new();
        let token = "a".repeat(64);
        assert!(media.open("live", &token, &stop).await.is_err());
        let mut visible = media.visibility();
        let receiver = media.subscribe("live").unwrap();
        let slow = media.subscribe("live").unwrap();
        visible.changed().await.unwrap();
        assert!(*visible.borrow());
        let port = media.open("live", &token, &stop).await.unwrap();
        let mut wrong = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        wrong.write_all(&[0; 64]).await.unwrap();
        drop(wrong);
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        stream.write_all(token.as_bytes()).await.unwrap();
        for seq in 1..=3 {
            stream.write_u32(10).await.unwrap();
            stream.write_all(&[0, 0, 0, 0, seq, 0, 1, 0, 1, 255]).await.unwrap();
            assert_eq!(receiver.next().await.unwrap()[4], seq);
        }
        assert_eq!(slow.next().await.unwrap()[4], 3);
        assert!(tokio::time::timeout(Duration::from_millis(30), slow.next()).await.is_err());
        receiver.close();
        assert!(*visible.borrow());
        slow.close();
        visible.changed().await.unwrap();
        assert!(!*visible.borrow_and_update());
        assert!(media.open("live", &token, &stop).await.is_err());
    }
}
