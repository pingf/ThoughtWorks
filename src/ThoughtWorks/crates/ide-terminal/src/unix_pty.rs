//! Multiplexed Unix PTY driver built on Tokio `AsyncFd`.
//!
//! Replaces 4 dedicated OS threads per terminal session (`read`, `write`, `wait`, `pump`) with a
//! single lightweight async task running on the shared host Tokio runtime (or a single lazy
//! fallback reactor thread for standalone tests).

use crate::{
    BATCH_BYTES, EXIT_DRAIN, KILL_GRACE, OutputState, Sessions, TerminalExitHook, batch_interval,
};
use ide_core::utf8::Utf8Decoder;
use ide_core::{IdeEvent, IdeResult, SharedSink, TerminalId};
use parking_lot::Mutex;
use portable_pty::Child;
use std::collections::VecDeque;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio::io::Interest;
use tokio::io::unix::AsyncFd;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc;

static HOST_RUNTIME: OnceLock<tokio::runtime::Handle> = OnceLock::new();

/// Registers the host's Tokio runtime so Unix PTY tasks run on the shared async pool with zero
/// dedicated terminal OS threads.
pub fn install_runtime(handle: tokio::runtime::Handle) {
    let _ = HOST_RUNTIME.set(handle);
}

pub(crate) fn runtime_handle() -> tokio::runtime::Handle {
    if let Some(handle) = HOST_RUNTIME.get() {
        return handle.clone();
    }
    if let Ok(current) = tokio::runtime::Handle::try_current() {
        return current;
    }
    static FALLBACK: OnceLock<tokio::runtime::Handle> = OnceLock::new();
    FALLBACK
        .get_or_init(|| {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::Builder::new()
                .name("thoughtworks-term-io".into())
                .spawn(move || {
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .expect("terminal fallback tokio runtime");
                    let _ = tx.send(rt.handle().clone());
                    rt.block_on(std::future::pending::<()>());
                })
                .expect("spawn terminal fallback reactor thread");
            rx.recv().expect("terminal fallback runtime handle")
        })
        .clone()
}

/// Non-blocking async writer handle for a Unix PTY session (replaces per-session `InputWriter` thread).
pub(crate) struct UnixPtyWriter {
    tx: Mutex<Option<mpsc::UnboundedSender<Vec<u8>>>>,
    closed: AtomicBool,
}

impl UnixPtyWriter {
    pub(crate) fn write(&self, data: &[u8]) -> IdeResult<()> {
        if data.is_empty() {
            return Ok(());
        }
        if self.closed.load(Ordering::Acquire) {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "terminal closed").into());
        }
        let guard = self.tx.lock();
        let Some(tx) = guard.as_ref() else {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "terminal closed").into());
        };
        tx.send(data.to_vec())
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "terminal closed").into())
    }

    pub(crate) fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.tx.lock().take();
    }
}

/// Duplicates `master_fd` with `FD_CLOEXEC` and `O_NONBLOCK` so the async task owns an independent
/// descriptor while `MasterPty` retains its own fd for `resize` / `tcgetpgrp`.
fn dup_nonblocking(master_fd: RawFd) -> io::Result<OwnedFd> {
    let duped = unsafe { libc::fcntl(master_fd, libc::F_DUPFD_CLOEXEC, 0) };
    if duped < 0 {
        return Err(io::Error::last_os_error());
    }
    let fd = unsafe { OwnedFd::from_raw_fd(duped) };
    let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(fd)
}

fn read_nonblocking(fd: RawFd, buf: &mut [u8]) -> io::Result<usize> {
    let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
    if n < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(n as usize)
    }
}

fn write_nonblocking(fd: RawFd, buf: &[u8]) -> io::Result<usize> {
    let n = unsafe { libc::write(fd, buf.as_ptr().cast(), buf.len()) };
    if n < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(n as usize)
    }
}

fn try_reap(child: &mut Box<dyn Child + Send + Sync>, id: TerminalId) -> Option<Option<i32>> {
    match child.try_wait() {
        Ok(Some(status)) => Some(if status.signal().is_none() { Some(status.exit_code() as i32) } else { None }),
        Ok(None) => None,
        Err(e) => {
            tracing::warn!(%id, "waiting for shell failed: {e}");
            Some(None)
        }
    }
}

/// Schedules a graceful SIGHUP → SIGKILL reaper on the shared Tokio runtime (zero dedicated threads).
pub(crate) fn schedule_reaper(pid: i32, exited: Arc<AtomicBool>) {
    runtime_handle().spawn(async move {
        let deadline = tokio::time::Instant::now() + KILL_GRACE;
        while tokio::time::Instant::now() < deadline {
            if exited.load(Ordering::Acquire) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        if !exited.load(Ordering::Acquire) {
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
                libc::kill(pid, libc::SIGKILL);
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_session(
    id: TerminalId,
    master_fd: RawFd,
    mut child: Box<dyn Child + Send + Sync>,
    output: Arc<Mutex<OutputState>>,
    exited: Arc<AtomicBool>,
    sessions: Sessions,
    sink: Arc<Mutex<SharedSink>>,
    on_exit: Option<TerminalExitHook>,
) -> io::Result<UnixPtyWriter> {
    let owned_fd = dup_nonblocking(master_fd)?;
    let (write_tx, mut write_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let writer = UnixPtyWriter { tx: Mutex::new(Some(write_tx)), closed: AtomicBool::new(false) };

    let handle = runtime_handle();
    let started = Instant::now();

    handle.spawn(async move {
        // SAFETY: `owned_fd` is exclusively owned by this `AsyncFd` and remains open until `AsyncFd` drops.
        let async_fd = match unsafe { AsyncFd::register_with_interest(owned_fd, Interest::READABLE | Interest::WRITABLE) } {
            Ok(fd) => fd,
            Err(e) => {
                tracing::warn!(%id, "terminal AsyncFd registration failed: {e}");
                finish_session(id, None, &exited, &sessions, &sink, on_exit);
                return;
            }
        };

        let mut sigchld = signal(SignalKind::child()).ok();
        let mut read_buf = vec![0u8; 16 * 1024];
        let mut decoder = Utf8Decoder::new();
        let mut pending = String::new();
        let mut batch_started: Option<Instant> = None;
        let mut first_output = true;
        let mut write_queue: VecDeque<(Vec<u8>, usize)> = VecDeque::new();
        let mut write_rx_open = true;
        let mut eof = false;
        let mut exit: Option<Option<i32>> = None;
        let mut drain_deadline: Option<Instant> = None;
        let mut reap_poll_deadline: Option<Instant> = None;

        let flush = |pending: &mut String, batch_started: &mut Option<Instant>, first_output: &mut bool| {
            if !pending.is_empty() {
                let text = std::mem::take(pending);
                if *first_output {
                    *first_output = false;
                    let cursor_query = text.contains("\x1b[6n");
                    let ms = started.elapsed().as_millis();
                    tracing::info!(%id, ms, bytes = text.len(), cursor_query, "terminal first output");
                }
                let mut out = output.lock();
                out.scrollback.push(&text);
                if let Some(((_, last), rest)) = out.viewers.split_last() {
                    for (_, show) in rest {
                        show(text.clone());
                    }
                    last(text);
                }
            }
            *batch_started = None;
        };

        loop {
            if eof && exit.is_some() {
                break;
            }
            let now = Instant::now();
            if drain_deadline.is_some_and(|d| now >= d) && exit.is_some() {
                break;
            }

            let next_timer: Option<Instant> = [
                batch_started.map(|t| t + batch_interval()),
                drain_deadline,
                reap_poll_deadline,
                // Safety net when SIGCHLD isn't available or coalesced: light poll only if needed.
                if sigchld.is_none() && exit.is_none() { Some(now + Duration::from_millis(100)) } else { None },
            ]
            .into_iter()
            .flatten()
            .min();

            let has_writes = !write_queue.is_empty();

            tokio::select! {
                biased;

                // 1. Outgoing user keystrokes -> queue
                msg = write_rx.recv(), if write_rx_open => {
                    match msg {
                        Some(chunk) if !chunk.is_empty() => write_queue.push_back((chunk, 0)),
                        Some(_) => {}
                        None => write_rx_open = false,
                    }
                }

                // 2. Drain queued writes to PTY master
                ready = async_fd.writable(), if has_writes => {
                    match ready {
                        Ok(mut guard) => {
                            let res = guard.try_io(|inner| {
                                while let Some((chunk, offset)) = write_queue.front_mut() {
                                    match write_nonblocking(inner.get_ref().as_raw_fd(), &chunk[*offset..]) {
                                        Ok(0) => {
                                            return Err(io::Error::new(io::ErrorKind::WriteZero, "pty write returned 0"));
                                        }
                                        Ok(n) => {
                                            *offset += n;
                                            if *offset >= chunk.len() {
                                                write_queue.pop_front();
                                            }
                                        }
                                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                                        Err(e) => return Err(e),
                                    }
                                }
                                Ok(())
                            });
                            if let Ok(Err(e)) = res {
                                tracing::warn!(%id, "terminal input: {e}");
                                write_queue.clear();
                                write_rx_open = false;
                            }
                        }
                        Err(e) => {
                            tracing::warn!(%id, "terminal writable poll: {e}");
                            write_queue.clear();
                            write_rx_open = false;
                        }
                    }
                }

                // 3. Read PTY output when readable
                ready = async_fd.readable(), if !eof => {
                    match ready {
                        Ok(mut guard) => {
                            let mut hit_would_block = false;
                            let res = guard.try_io(|inner| {
                                let fd = inner.get_ref().as_raw_fd();
                                let mut total = 0usize;
                                loop {
                                    match read_nonblocking(fd, &mut read_buf) {
                                        Ok(0) => {
                                            eof = true;
                                            break;
                                        }
                                        Ok(n) => {
                                            total += n;
                                            decoder.decode_into(&read_buf[..n], &mut pending);
                                            if !pending.is_empty() && batch_started.is_none() {
                                                batch_started = Some(Instant::now());
                                            }
                                            if pending.len() >= BATCH_BYTES {
                                                flush(&mut pending, &mut batch_started, &mut first_output);
                                                // Yield after a full batch so other sessions stay responsive.
                                                break;
                                            }
                                        }
                                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                                            hit_would_block = true;
                                            if total == 0 {
                                                return Err(e);
                                            }
                                            break;
                                        }
                                        Err(e) if e.raw_os_error() == Some(libc::EIO) => {
                                            eof = true;
                                            break;
                                        }
                                        Err(e) => return Err(e),
                                    }
                                }
                                Ok(())
                            });
                            if hit_would_block {
                                guard.clear_ready();
                            }
                            if let Ok(Err(e)) = res {
                                tracing::warn!(%id, "terminal read: {e}");
                                eof = true;
                            }
                            if eof && exit.is_none() {
                                if let Some(code) = try_reap(&mut child, id) {
                                    exit = Some(code);
                                    drain_deadline = Some(Instant::now() + EXIT_DRAIN);
                                } else {
                                    reap_poll_deadline = Some(Instant::now() + Duration::from_millis(10));
                                }
                            }
                        }
                        Err(e) => {
                            tracing::warn!(%id, "terminal readable poll: {e}");
                            eof = true;
                        }
                    }
                }

                // 4. Child process exit signal (SIGCHLD)
                _ = async {
                    if let Some(sig) = sigchld.as_mut() {
                        sig.recv().await
                    } else {
                        std::future::pending::<Option<()>>().await
                    }
                }, if exit.is_none() => {
                    if let Some(code) = try_reap(&mut child, id) {
                        exit = Some(code);
                        drain_deadline = Some(Instant::now() + EXIT_DRAIN);
                        reap_poll_deadline = None;
                    }
                }

                // 5. Batch flush / exit drain / post-EOF reap timer
                _ = async {
                    match next_timer {
                        Some(deadline) => {
                            let wait = deadline.saturating_duration_since(Instant::now());
                            if !wait.is_zero() {
                                tokio::time::sleep(wait).await;
                            }
                        }
                        None => std::future::pending::<()>().await,
                    }
                }, if next_timer.is_some() => {
                    let now = Instant::now();
                    if batch_started.is_some_and(|t| now.saturating_duration_since(t) >= batch_interval()) {
                        flush(&mut pending, &mut batch_started, &mut first_output);
                    }
                    if exit.is_none() && (eof || sigchld.is_none()) {
                        if let Some(code) = try_reap(&mut child, id) {
                            exit = Some(code);
                            drain_deadline = Some(Instant::now() + EXIT_DRAIN);
                            reap_poll_deadline = None;
                        } else if eof {
                            reap_poll_deadline = Some(Instant::now() + Duration::from_millis(20));
                        }
                    }
                    if drain_deadline.is_some_and(|d| Instant::now() >= d) && exit.is_some() {
                        break;
                    }
                }
            }
        }

        // If EOF happened while child was still tearing down, wait briefly for exit status cleanly.
        let code = match exit {
            Some(c) => c,
            None => match tokio::task::spawn_blocking(move || child.wait()).await {
                Ok(Ok(status)) if status.signal().is_none() => Some(status.exit_code() as i32),
                _ => None,
            },
        };

        pending.push_str(&decoder.finish());
        flush(&mut pending, &mut batch_started, &mut first_output);
        finish_session(id, code, &exited, &sessions, &sink, on_exit);
    });

    Ok(writer)
}

fn finish_session(
    id: TerminalId,
    code: Option<i32>,
    exited: &Arc<AtomicBool>,
    sessions: &Sessions,
    sink: &Arc<Mutex<SharedSink>>,
    on_exit: Option<TerminalExitHook>,
) {
    exited.store(true, Ordering::Release);
    sessions.lock().remove(&id);
    tracing::debug!(%id, ?code, "terminal exited");
    let target_sink = sink.lock().clone();
    if let Some(on_exit) = on_exit {
        on_exit(code);
    }
    target_sink.emit(IdeEvent::TerminalExited { terminal: id, code });
}
