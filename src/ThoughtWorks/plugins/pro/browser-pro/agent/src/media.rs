//! Media channel (plan §1.3): after `media/open` returns a port, connect to
//! `127.0.0.1:<port>`, write the 64-char hex token, then stream frames:
//! `u32 BE frameLength | u8 kind | u32 BE seq | u16 BE width | u16 BE height | JPEG`.
use anyhow::{Result, bail};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio::sync::watch;

pub const KIND_FRAME: u8 = 0;
pub const HEADER_LEN: usize = 9;
pub const MAX_FRAME: usize = 16 << 20;
pub const CHANNEL: &str = "live";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub seq: u32,
    pub width: u16,
    pub height: u16,
    pub jpeg: Arc<[u8]>,
}

/// Length prefix plus frame body.
pub fn encode(frame: &Frame) -> Result<Vec<u8>> {
    let body = HEADER_LEN + frame.jpeg.len();
    if body > MAX_FRAME {
        bail!("frame exceeds 16 MiB");
    }
    let mut out = Vec::with_capacity(4 + body);
    out.extend_from_slice(&(body as u32).to_be_bytes());
    out.push(KIND_FRAME);
    out.extend_from_slice(&frame.seq.to_be_bytes());
    out.extend_from_slice(&frame.width.to_be_bytes());
    out.extend_from_slice(&frame.height.to_be_bytes());
    out.extend_from_slice(&frame.jpeg);
    Ok(out)
}

pub fn valid_token(token: &str) -> bool {
    token.len() == 64 && token.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Reads width and height from the first SOFn marker of a JPEG.
pub fn jpeg_size(data: &[u8]) -> Option<(u16, u16)> {
    if data.get(..2)? != [0xFF, 0xD8] {
        return None;
    }
    let mut i = 2;
    while i + 4 <= data.len() {
        if data[i] != 0xFF {
            return None;
        }
        let marker = data[i + 1];
        if marker == 0xFF {
            i += 1;
            continue;
        }
        if marker == 0xD8 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            i += 2;
            continue;
        }
        let len = u16::from_be_bytes([data[i + 2], data[i + 3]]) as usize;
        let is_sof = matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC);
        if is_sof {
            let s = data.get(i + 4..i + 9)?;
            return Some((u16::from_be_bytes([s[3], s[4]]), u16::from_be_bytes([s[1], s[2]])));
        }
        i += 2 + len;
    }
    None
}

/// A connected media stream. Holds only the newest frame (single slot), so a slow
/// reader drops frames instead of queueing them.
pub struct Link {
    slot: watch::Sender<Option<Frame>>,
    alive: Arc<AtomicBool>,
}

impl Link {
    pub async fn connect(port: u16, token: &str) -> Result<Self> {
        if !valid_token(token) {
            bail!("TW_SIDECAR_TOKEN must be 64 lowercase hex characters");
        }
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await?;
        stream.set_nodelay(true)?;
        stream.write_all(token.as_bytes()).await?;
        let (slot, mut rx) = watch::channel::<Option<Frame>>(None);
        let alive = Arc::new(AtomicBool::new(true));
        let flag = alive.clone();
        tokio::spawn(async move {
            while rx.changed().await.is_ok() {
                let Some(frame) = rx.borrow_and_update().clone() else { continue };
                let Ok(bytes) = encode(&frame) else { continue };
                if stream.write_all(&bytes).await.is_err() {
                    break;
                }
            }
            flag.store(false, Ordering::Release);
        });
        Ok(Self { slot, alive })
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    pub fn push(&self, frame: Frame) {
        self.slot.send_replace(Some(frame));
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;

    /// A minimal JPEG header with a baseline SOF0 segment.
    pub fn tiny_jpeg(width: u16, height: u16) -> Vec<u8> {
        let mut data = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0x4A, 0x46];
        data.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x0B, 0x08]);
        data.extend_from_slice(&height.to_be_bytes());
        data.extend_from_slice(&width.to_be_bytes());
        data.extend_from_slice(&[0x01, 0x01, 0x11, 0x00, 0xFF, 0xD9]);
        data
    }

    #[test]
    fn encodes_the_frame_layout() {
        let frame = Frame { seq: 0x01020304, width: 1280, height: 720, jpeg: Arc::from(&b"JPG"[..]) };
        let bytes = encode(&frame).unwrap();
        assert_eq!(&bytes[..4], &12u32.to_be_bytes());
        assert_eq!(bytes[4], KIND_FRAME);
        assert_eq!(&bytes[5..9], &[1, 2, 3, 4]);
        assert_eq!(&bytes[9..11], &1280u16.to_be_bytes());
        assert_eq!(&bytes[11..13], &720u16.to_be_bytes());
        assert_eq!(&bytes[13..], b"JPG");
    }

    #[test]
    fn rejects_frames_over_16_mib() {
        let frame = Frame { seq: 0, width: 1, height: 1, jpeg: vec![0; MAX_FRAME].into() };
        assert!(encode(&frame).is_err());
    }

    #[test]
    fn reads_jpeg_dimensions() {
        assert_eq!(jpeg_size(&tiny_jpeg(800, 600)), Some((800, 600)));
        assert_eq!(jpeg_size(b"not a jpeg"), None);
        assert_eq!(jpeg_size(&[0xFF, 0xD8, 0xFF]), None);
    }

    #[test]
    fn validates_tokens() {
        assert!(valid_token(&"ab".repeat(32)));
        assert!(!valid_token(&"AB".repeat(32)));
        assert!(!valid_token("abc"));
    }

    #[tokio::test]
    async fn writes_token_then_length_prefixed_frames() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let token = "0f".repeat(32);
        let link = Link::connect(port, &token).await.unwrap();
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut head = [0u8; 64];
        socket.read_exact(&mut head).await.unwrap();
        assert_eq!(&head[..], token.as_bytes());

        link.push(Frame { seq: 7, width: 2, height: 3, jpeg: Arc::from(&b"ab"[..]) });
        let mut len = [0u8; 4];
        socket.read_exact(&mut len).await.unwrap();
        let mut body = vec![0; u32::from_be_bytes(len) as usize];
        socket.read_exact(&mut body).await.unwrap();
        assert_eq!(body, [0, 0, 0, 0, 7, 0, 2, 0, 3, b'a', b'b']);
        assert!(link.is_alive());
    }

    #[tokio::test]
    async fn single_slot_keeps_only_the_newest_frame() {
        let (slot, mut rx) = watch::channel::<Option<Frame>>(None);
        for seq in 0..5 {
            slot.send_replace(Some(Frame { seq, width: 1, height: 1, jpeg: Arc::from(&b""[..]) }));
        }
        rx.changed().await.unwrap();
        assert_eq!(rx.borrow_and_update().as_ref().unwrap().seq, 4);
        assert!(!rx.has_changed().unwrap());
    }
}
