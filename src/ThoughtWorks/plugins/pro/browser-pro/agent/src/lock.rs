//! Per-window browser lock (plan §2, D5).
//!
//! ```text
//! Idle ──tool call──▶ AgentLocked ──call done──▶ (held) ──30s idle──▶ Idle
//! AgentLocked ──force unlock──▶ TakenOver   (running call fails with USER_TAKEOVER)
//! TakenOver ──any tool but status/resume──▶ PAUSED_BY_USER
//! TakenOver ──resume──▶ AgentLocked
//! Idle / TakenOver ──user input──▶ unchanged (user may operate freely)
//! ```
use serde::Serialize;
use std::time::{Duration, Instant};

pub const IDLE_RELEASE: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum LockState {
    Idle,
    AgentLocked,
    TakenOver,
}

impl LockState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::AgentLocked => "agentLocked",
            Self::TakenOver => "takenOver",
        }
    }

    pub fn holder(self) -> Option<&'static str> {
        match self {
            Self::Idle => None,
            Self::AgentLocked => Some("agent"),
            Self::TakenOver => Some("user"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockError {
    /// TakenOver: the agent must ask the user before calling `resume`.
    Paused,
    /// Another agent call is already running.
    Busy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserError {
    /// The agent holds the lock; the user has to force unlock first.
    AgentHolds,
}

/// What a tool needs from the lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// `status`: never changes the lock, allowed in every state.
    Observe,
    /// `resume`: the only way out of TakenOver.
    Resume,
    /// Every other tool.
    Operate,
}

impl Access {
    pub fn of(tool: &str) -> Self {
        match tool {
            "status" => Self::Observe,
            "resume" => Self::Resume,
            _ => Self::Operate,
        }
    }
}

#[derive(Debug)]
pub struct Lock {
    state: LockState,
    active: Option<String>,
    released_at: Option<Instant>,
}

impl Default for Lock {
    fn default() -> Self {
        Self { state: LockState::Idle, active: None, released_at: None }
    }
}

impl Lock {
    pub fn state(&self) -> LockState {
        self.state
    }

    #[cfg(test)]
    pub fn active_call(&self) -> Option<&str> {
        self.active.as_deref()
    }

    /// Starts an agent call. `Observe` calls don't take the lock and need no `finish`.
    pub fn begin(&mut self, call_id: &str, access: Access) -> Result<(), LockError> {
        match (self.state, access) {
            (_, Access::Observe) => return Ok(()),
            (LockState::TakenOver, Access::Operate) => return Err(LockError::Paused),
            _ if self.active.is_some() => return Err(LockError::Busy),
            _ => {}
        }
        self.state = LockState::AgentLocked;
        self.active = Some(call_id.to_owned());
        self.released_at = None;
        Ok(())
    }

    /// Ends an agent call. The agent keeps holding the browser until `tick`
    /// observes [`IDLE_RELEASE`] without another call, so the state never changes here.
    pub fn finish(&mut self, call_id: &str, now: Instant) {
        if self.active.as_deref() != Some(call_id) {
            return;
        }
        self.active = None;
        if self.state == LockState::AgentLocked {
            self.released_at = Some(now);
        }
    }

    /// Immediately releases an active hold back to `Idle` (used when script replay completes).
    pub fn release_now(&mut self, call_id: &str) -> bool {
        if self.active.as_deref() != Some(call_id) {
            return false;
        }
        self.active = None;
        self.released_at = None;
        if self.state == LockState::AgentLocked {
            self.state = LockState::Idle;
            true
        } else {
            false
        }
    }

    /// Releases an idle agent hold. Returns `true` when the state changed.
    pub fn tick(&mut self, now: Instant) -> bool {
        match (self.state, self.active.as_ref(), self.released_at) {
            (LockState::AgentLocked, None, Some(at)) if now.duration_since(at) >= IDLE_RELEASE => {
                self.state = LockState::Idle;
                self.released_at = None;
                true
            }
            _ => false,
        }
    }

    /// The user takes the browser. Returns the call to abort, if one was running,
    /// and whether the state changed. Only `AgentLocked` can be taken over.
    pub fn force_unlock(&mut self) -> (Option<String>, bool) {
        if self.state != LockState::AgentLocked {
            return (None, false);
        }
        self.state = LockState::TakenOver;
        self.released_at = None;
        (self.active.take(), true)
    }

    /// Whether panel input (mouse, keys, address bar, clearing data) may run now.
    pub fn user_input(&self) -> Result<(), UserError> {
        match self.state {
            LockState::AgentLocked => Err(UserError::AgentHolds),
            LockState::Idle | LockState::TakenOver => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn locked(call: &str) -> Lock {
        let mut lock = Lock::default();
        lock.begin(call, Access::Operate).unwrap();
        lock
    }

    #[test]
    fn idle_to_agent_locked_on_tool_call() {
        let lock = locked("1");
        assert_eq!(lock.state(), LockState::AgentLocked);
        assert_eq!(lock.active_call(), Some("1"));
        assert_eq!(lock.state().holder(), Some("agent"));
    }

    #[test]
    fn call_done_keeps_the_hold_until_idle_timeout() {
        let start = Instant::now();
        let mut lock = locked("1");
        lock.finish("1", start);
        assert_eq!(lock.state(), LockState::AgentLocked);
        assert_eq!(lock.active_call(), None);
        assert!(!lock.tick(start + IDLE_RELEASE - Duration::from_millis(1)));
        assert_eq!(lock.state(), LockState::AgentLocked);
        assert!(lock.tick(start + IDLE_RELEASE));
        assert_eq!(lock.state(), LockState::Idle);
        assert!(!lock.tick(start + IDLE_RELEASE * 2));
    }

    #[test]
    fn another_call_during_the_hold_resets_the_timer() {
        let start = Instant::now();
        let mut lock = locked("1");
        lock.finish("1", start);
        lock.begin("2", Access::Operate).unwrap();
        assert!(!lock.tick(start + IDLE_RELEASE * 2));
        lock.finish("2", start + IDLE_RELEASE * 2);
        assert!(lock.tick(start + IDLE_RELEASE * 3));
    }

    #[test]
    fn running_call_blocks_a_concurrent_one() {
        let mut lock = locked("1");
        assert_eq!(lock.begin("2", Access::Operate), Err(LockError::Busy));
        assert_eq!(lock.begin("3", Access::Observe), Ok(()));
        assert_eq!(lock.active_call(), Some("1"));
    }

    #[test]
    fn force_unlock_aborts_the_running_call() {
        let mut lock = locked("1");
        assert_eq!(lock.force_unlock(), (Some("1".into()), true));
        assert_eq!(lock.state(), LockState::TakenOver);
        assert_eq!(lock.state().holder(), Some("user"));
        assert_eq!(lock.active_call(), None);
        // The aborted call's own finish is a no-op.
        lock.finish("1", Instant::now());
        assert_eq!(lock.state(), LockState::TakenOver);
    }

    #[test]
    fn force_unlock_during_the_hold_has_no_call_to_abort() {
        let start = Instant::now();
        let mut lock = locked("1");
        lock.finish("1", start);
        assert_eq!(lock.force_unlock(), (None, true));
        assert_eq!(lock.state(), LockState::TakenOver);
        assert!(!lock.tick(start + IDLE_RELEASE * 2), "takeover never times out");
    }

    #[test]
    fn force_unlock_is_ignored_outside_agent_locked() {
        let mut lock = Lock::default();
        assert_eq!(lock.force_unlock(), (None, false));
        assert_eq!(lock.state(), LockState::Idle);
        let mut lock = locked("1");
        lock.force_unlock();
        assert_eq!(lock.force_unlock(), (None, false));
        assert_eq!(lock.state(), LockState::TakenOver);
    }

    #[test]
    fn taken_over_rejects_tools_except_status_and_resume() {
        let mut lock = locked("1");
        lock.force_unlock();
        for tool in [
            "navigate",
            "locate",
            "snapshot",
            "click",
            "hover",
            "fill",
            "press",
            "scroll",
            "screenshot",
            "evaluate",
            "tabs",
            "wait_for",
        ] {
            assert_eq!(lock.begin("2", Access::of(tool)), Err(LockError::Paused), "{tool}");
        }
        assert_eq!(lock.begin("3", Access::of("status")), Ok(()));
        assert_eq!(lock.state(), LockState::TakenOver);
    }

    #[test]
    fn resume_relocks_after_takeover() {
        let mut lock = locked("1");
        lock.force_unlock();
        lock.begin("2", Access::of("resume")).unwrap();
        assert_eq!(lock.state(), LockState::AgentLocked);
        lock.finish("2", Instant::now());
        lock.begin("3", Access::of("click")).unwrap();
        assert_eq!(lock.active_call(), Some("3"));
    }

    #[test]
    fn resume_from_idle_just_locks() {
        let mut lock = Lock::default();
        lock.begin("1", Access::Resume).unwrap();
        assert_eq!(lock.state(), LockState::AgentLocked);
    }

    #[test]
    fn status_never_changes_the_lock() {
        let mut lock = Lock::default();
        lock.begin("1", Access::Observe).unwrap();
        assert_eq!(lock.state(), LockState::Idle);
        assert_eq!(lock.active_call(), None);
    }

    #[test]
    fn user_input_follows_the_lock() {
        let mut lock = Lock::default();
        assert_eq!(lock.user_input(), Ok(()));
        lock.begin("1", Access::Operate).unwrap();
        assert_eq!(lock.user_input(), Err(UserError::AgentHolds));
        lock.force_unlock();
        assert_eq!(lock.user_input(), Ok(()));
        assert_eq!(lock.state(), LockState::TakenOver);
    }
}
