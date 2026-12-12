//! Prevents OS idle system sleep and App Nap while one or more agent tasks are running,
//! while still allowing the display to turn off (screen sleep / lock) and respecting
//! explicit user sleep, hibernate, or shutdown.
//!
//! - **macOS**: `NSProcessInfo.beginActivityWithOptions(NSActivityUserInitiated)` disables App Nap
//!   and holds a `PreventUserIdleSystemSleep` power assertion without setting
//!   `NSActivityIdleDisplaySleepDisabled`, so the display can turn off while agents keep running.
//! - **Windows**: Dedicated worker thread calls `SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED)`
//!   (without `ES_DISPLAY_REQUIRED`) so the screen can turn off while the system stays awake.
//! - **Linux**: Best-effort `systemd-inhibit --what=idle --mode=block` child process.

use parking_lot::Mutex;
use std::sync::LazyLock;

const REASON: &str = "ThoughtWorks agent task running";

struct State {
    count: usize,
    platform: Option<platform::Hold>,
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(|| Mutex::new(State { count: 0, platform: None }));

/// RAII guard keeping the host awake (against idle system sleep & App Nap) until dropped.
pub(crate) struct KeepAwakeGuard {
    _private: (),
}

/// Acquires a process-wide keep-awake guard. Multiple concurrent agent tasks share one OS assertion.
pub(crate) fn acquire() -> KeepAwakeGuard {
    let mut state = STATE.lock();
    state.count += 1;
    if state.count == 1 {
        state.platform = platform::acquire(REASON);
        tracing::debug!("agent keep-awake acquired (idle system sleep & App Nap inhibited)");
    }
    KeepAwakeGuard { _private: () }
}

impl Drop for KeepAwakeGuard {
    fn drop(&mut self) {
        let mut state = STATE.lock();
        state.count = state.count.saturating_sub(1);
        if state.count == 0 {
            state.platform = None;
            tracing::debug!("agent keep-awake released");
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use objc2::rc::Retained;
    use objc2::runtime::ProtocolObject;
    use objc2_foundation::{NSActivityOptions, NSObjectProtocol, NSProcessInfo, NSString};

    pub(super) struct Hold {
        token: Retained<ProtocolObject<dyn NSObjectProtocol>>,
    }

    // Apple documents `NSProcessInfo` activity begin/end as thread-safe.
    unsafe impl Send for Hold {}

    pub(super) fn acquire(reason: &str) -> Option<Hold> {
        // `UserInitiated` includes `IdleSystemSleepDisabled`, `SuddenTerminationDisabled`,
        // `AutomaticTerminationDisabled`, and disables App Nap, while intentionally NOT
        // setting `IdleDisplaySleepDisabled` so the display may turn off normally.
        let options = NSActivityOptions::UserInitiated;
        let process_info = NSProcessInfo::processInfo();
        let ns_reason = NSString::from_str(reason);
        let token = process_info.beginActivityWithOptions_reason(options, &ns_reason);
        Some(Hold { token })
    }

    impl Drop for Hold {
        fn drop(&mut self) {
            let process_info = NSProcessInfo::processInfo();
            // Safety: `self.token` was returned by `beginActivityWithOptions_reason` on the
            // process's `NSProcessInfo` and is ended exactly once here.
            unsafe {
                process_info.endActivity(&self.token);
            }
        }
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use std::sync::mpsc::{self, Sender};
    use std::thread::JoinHandle;

    const ES_SYSTEM_REQUIRED: u32 = 0x0000_0001;
    const ES_CONTINUOUS: u32 = 0x8000_0000;

    unsafe extern "system" {
        fn SetThreadExecutionState(es_flags: u32) -> u32;
    }

    pub(super) struct Hold {
        stop: Option<Sender<()>>,
        thread: Option<JoinHandle<()>>,
    }

    pub(super) fn acquire(_reason: &str) -> Option<Hold> {
        // `SetThreadExecutionState` is per-thread; hold it on a dedicated thread so async
        // worker threads never retain stale execution state.
        let (tx, rx) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("ide-agent-keep-awake".into())
            .spawn(move || {
                unsafe {
                    SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED);
                }
                let _ = rx.recv();
                unsafe {
                    SetThreadExecutionState(ES_CONTINUOUS);
                }
            })
            .ok()?;
        Some(Hold { stop: Some(tx), thread: Some(thread) })
    }

    impl Drop for Hold {
        fn drop(&mut self) {
            self.stop.take();
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
        }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod platform {
    use std::process::{Child, Command, Stdio};

    pub(super) struct Hold {
        child: Child,
    }

    pub(super) fn acquire(reason: &str) -> Option<Hold> {
        let child = Command::new("systemd-inhibit")
            .args([
                "--what=idle",
                "--who=ThoughtWorks",
                &format!("--why={reason}"),
                "--mode=block",
                "cat",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        Some(Hold { child })
    }

    impl Drop for Hold {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows", unix)))]
mod platform {
    pub(super) struct Hold;
    pub(super) fn acquire(_reason: &str) -> Option<Hold> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refcount_acquires_once_and_releases_on_last_drop() {
        let g1 = acquire();
        assert_eq!(STATE.lock().count, 1);
        let g2 = acquire();
        assert_eq!(STATE.lock().count, 2);
        drop(g1);
        assert_eq!(STATE.lock().count, 1);
        drop(g2);
        assert_eq!(STATE.lock().count, 0);
        assert!(STATE.lock().platform.is_none());
    }
}
