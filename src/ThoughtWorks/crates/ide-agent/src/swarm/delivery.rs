//! A wake is acknowledged when the task accepts the prompt (possibly into its queue).
//! Only acknowledged cursors are persisted. Restarting retries any unconfirmed work.
use super::{AgentManager, AgentPrompt, Run, SwarmMember, SwarmMode, SwarmPost, SwarmState};
use super::{COORDINATOR, READ_LIMIT, SYSTEM_AUTHOR, idle_text, in_group, is_system_author, wake_text};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

const BACKOFF: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(4)];

#[derive(Clone, Default)]
pub(super) struct Delivery {
    // Dropping a cancelled tick releases its reservations, including wakes still waiting on Git.
    pending: Weak<()>,
    failures: usize,
    retry_at: Option<Instant>,
    exhausted_through: Option<u32>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Direct,
    Broadcast,
    Idle,
}

pub(super) struct Wake {
    token: Arc<()>,
    name: String,
    task: String,
    window: Option<String>,
    mode: SwarmMode,
    head: u32,
    read: u32,
    woken: u32,
    read_through: Option<u32>,
    kind: Kind,
    text: String,
}

enum Outcome {
    Ignore,
    Accepted,
    Report(String),
}

impl Delivery {
    pub(super) fn in_flight(&self) -> bool {
        self.pending.strong_count() > 0
    }

    pub(super) fn backing_off(&self) -> bool {
        self.retry_at.is_some_and(|at| Instant::now() < at)
    }

    pub(super) fn reserve(
        &mut self,
        member: &SwarmMember,
        mode: SwarmMode,
        head: u32,
        unread: &[&SwarmPost],
        kind: Kind,
    ) -> Option<Wake> {
        let task = member.task.as_ref()?;
        if self.in_flight() || self.backing_off() {
            return None;
        }
        if let Some(seq) = self.exhausted_through {
            // Only a fresh mention can rearm an exhausted wake. In particular, neither an
            // idle scan of our own failure notice nor a system mention via a group can do so.
            if kind == Kind::Idle || !unread.iter().any(|p| p.seq > seq && !is_system_author(&p.author)) {
                return None;
            }
            *self = Self::default();
        }
        let more = unread.len() > READ_LIMIT;
        let shown = &unread[..unread.len().min(READ_LIMIT)];
        let last = shown.last()?.seq;
        let token = Arc::new(());
        self.pending = Arc::downgrade(&token);
        Some(Wake {
            token,
            name: member.name.clone(),
            task: task.clone(),
            window: member.window.clone(),
            mode,
            head,
            read: member.read_seq,
            woken: member.woken_seq,
            read_through: (!more).then_some(last),
            kind,
            text: if kind == Kind::Idle { idle_text(shown, more) } else { wake_text(shown, more) },
        })
    }
}

impl Wake {
    fn current<'a>(&self, run: &'a Run) -> Option<&'a SwarmMember> {
        let member = run.swarm.member(&self.name)?;
        let token = run.seen.get(&self.name)?.delivery.pending.upgrade()?;
        (Arc::ptr_eq(&token, &self.token)
            && run.swarm.state == SwarmState::Running
            && run.swarm.mode == self.mode
            && !member.removed
            && member.task.as_ref() == Some(&self.task)
            && member.window == self.window)
            .then_some(member)
    }

    fn ready(&self, run: &Run) -> bool {
        self.current(run).is_some_and(|m| m.read_seq == self.read && m.woken_seq == self.woken)
    }

    fn finish(&self, run: &mut Run, accepted: bool) -> Outcome {
        if self.current(run).is_none() {
            return Outcome::Ignore;
        }
        let member = run.swarm.member_mut(&self.name).expect("reserved member");
        let seen = run.seen.get_mut(&self.name).expect("reserved wake");
        if accepted {
            seen.delivery = Delivery::default();
            seen.busy = true;
            seen.head_at_start = self.head;
            seen.broadcast = self.kind == Kind::Broadcast;
            member.woken_seq = member.woken_seq.max(self.head);
            if let Some(last) = self.read_through {
                member.read_seq = member.read_seq.max(last);
            }
            return Outcome::Accepted;
        }

        if member.read_seq != self.read || member.woken_seq != self.woken {
            return Outcome::Ignore;
        }
        let delivery = &mut seen.delivery;
        delivery.pending = Weak::new();
        if let Some(delay) = BACKOFF.get(delivery.failures) {
            delivery.failures += 1;
            delivery.retry_at = Some(Instant::now() + *delay);
            return Outcome::Ignore;
        }
        delivery.retry_at = None;
        delivery.exhausted_through = Some(self.head);
        let boss = member.boss();
        let target =
            if self.name == COORDINATOR || in_group(&self.name, boss) { String::new() } else { format!("@{boss} ") };
        Outcome::Report(format!(
            "{target}[error] Could not wake {} after {} attempts (board through #{}). Check the task and mention it again to retry.",
            self.name,
            BACKOFF.len() + 1,
            self.head
        ))
    }

    pub(super) async fn deliver(mut self, manager: &AgentManager, id: &str) {
        let ready = |wake: &Self| manager.swarms.runs.lock().get(id).is_some_and(|run| wake.ready(run));
        if !ready(&self) {
            return;
        }
        manager.push_to_member(id, &self.task, self.window.as_deref()).await;
        if !ready(&self) {
            return;
        }
        let prompt = AgentPrompt { text: std::mem::take(&mut self.text), ..Default::default() };
        let result = manager.member_prompt(&self.task, self.window.as_deref(), prompt).await;
        if let Err(error) = &result {
            tracing::warn!("waking swarm {id} member {}: {error}", self.name);
        }
        let mut runs = manager.swarms.runs.lock();
        let Some(run) = runs.get_mut(id) else { return };
        match self.finish(run, result.is_ok()) {
            Outcome::Ignore => {}
            Outcome::Accepted => {
                manager.swarms.save_state(&run.swarm);
                manager.emit_swarm(&run.swarm);
            }
            Outcome::Report(text) => {
                manager.post_locked(run, SYSTEM_AUTHOR, &text);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::swarm::{Action, AgentSwarm, mentions, wake_trigger};

    fn fixture() -> Run {
        let swarm: AgentSwarm = serde_json::from_value(serde_json::json!({
            "id": "test", "title": "test", "coordinator": "coord", "state": "running", "createdMs": 0,
            "head": 1, "members": [
                {"name": COORDINATOR, "task": "coord", "provider": "claude"},
                {"name": "api", "task": "worker", "provider": "claude"}
            ]
        }))
        .unwrap();
        Run { swarm, posts: vec![post(1, COORDINATOR, "@api check")], seen: Default::default(), idle_ticks: 0 }
    }

    fn post(seq: u32, author: &str, text: &str) -> SwarmPost {
        SwarmPost {
            seq,
            author: author.into(),
            text: text.into(),
            time_ms: 0.0,
            mentions: mentions(text),
            kind: None,
            work_items: Vec::new(),
            validation: None,
        }
    }

    fn reserve(run: &mut Run, name: &str, kind: Kind) -> Option<Wake> {
        let m = run.swarm.member(name).unwrap();
        let posts: Vec<_> = run
            .posts
            .iter()
            .filter(|p| {
                p.seq > m.read_seq && p.author != name && (kind == Kind::Idle || crate::swarm::addressed_to(p, name))
            })
            .collect();
        run.seen.entry(name.into()).or_default().delivery.reserve(m, run.swarm.mode, run.swarm.head, &posts, kind)
    }

    fn cursors(run: &Run, name: &str) -> (u32, u32) {
        let member = run.swarm.member(name).unwrap();
        (member.read_seq, member.woken_seq)
    }

    #[test]
    fn reservation_is_exclusive_and_cancellation_releases_it() {
        let mut run = fixture();
        let wake = reserve(&mut run, "api", Kind::Direct).unwrap();
        assert!(reserve(&mut run, "api", Kind::Direct).is_none());
        assert_eq!(cursors(&run, "api"), (0, 0));
        assert!(!run.seen["api"].busy);
        drop(wake);
        assert!(reserve(&mut run, "api", Kind::Direct).is_some());
    }

    #[test]
    fn failure_preserves_unread_then_success_only_acknowledges_the_snapshot() {
        let mut run = fixture();
        let wake = reserve(&mut run, "api", Kind::Direct).unwrap();
        assert!(matches!(wake.finish(&mut run, false), Outcome::Ignore));
        assert_eq!(cursors(&run, "api"), (0, 0));
        assert!(!run.seen["api"].busy);
        assert!(reserve(&mut run, "api", Kind::Direct).is_none());
        run.seen.get_mut("api").unwrap().delivery.retry_at = Some(Instant::now());
        let retry = reserve(&mut run, "api", Kind::Direct).unwrap();
        run.posts.push(post(2, COORDINATOR, "@api later"));
        run.swarm.head = 2;
        assert!(retry.ready(&run));
        assert!(matches!(retry.finish(&mut run, true), Outcome::Accepted));
        assert_eq!(cursors(&run, "api"), (1, 1));
        assert_eq!(wake_trigger(run.swarm.member("api").unwrap(), &run.posts).unwrap().seq, 2);
        assert_eq!(run.seen["api"].head_at_start, 1);
        assert!(run.seen["api"].busy);
        assert_eq!(run.seen["api"].delivery.failures, 0);
    }

    #[test]
    fn concurrent_reads_invalidate_unsent_wakes_and_are_never_rolled_back() {
        for accepted in [true, false] {
            let mut run = fixture();
            let wake = reserve(&mut run, "api", Kind::Direct).unwrap();
            let member = run.swarm.member_mut("api").unwrap();
            member.read_seq = 8;
            member.woken_seq = 7;
            assert!(!wake.ready(&run));
            wake.finish(&mut run, accepted);
            assert_eq!(cursors(&run, "api"), (8, 7));
            assert_eq!(run.seen["api"].delivery.failures, 0);
        }
    }

    #[test]
    fn stale_wakes_cannot_acknowledge_or_resurrect_a_seat() {
        for invalidate in [
            (|r: &mut Run| r.swarm.state = SwarmState::Stopped) as fn(&mut Run),
            |r| r.swarm.state = SwarmState::Done,
            |r| r.swarm.mode = SwarmMode::Conductor,
            |r| r.swarm.member_mut("api").unwrap().removed = true,
            |r| r.swarm.member_mut("api").unwrap().task = Some("replacement".into()),
            |r| r.swarm.member_mut("api").unwrap().window = Some("other".into()),
            |r| r.seen.clear(),
        ] {
            let mut run = fixture();
            let wake = reserve(&mut run, "api", Kind::Direct).unwrap();
            invalidate(&mut run);
            assert!(!wake.ready(&run));
            assert!(matches!(wake.finish(&mut run, true), Outcome::Ignore));
            assert_eq!(cursors(&run, "api"), (0, 0));
            assert!(run.seen.values().all(|s| !s.busy));
        }
    }

    #[test]
    fn old_ack_cannot_consume_a_new_reservation_after_resume() {
        let mut run = fixture();
        let old = reserve(&mut run, "api", Kind::Direct).unwrap();
        run.seen.get_mut("api").unwrap().delivery = Delivery::default();
        let new = reserve(&mut run, "api", Kind::Direct).unwrap();
        assert!(!old.ready(&run));
        assert!(matches!(old.finish(&mut run, true), Outcome::Ignore));
        assert!(new.ready(&run));
        assert_eq!(cursors(&run, "api"), (0, 0));
    }

    #[test]
    fn exhaustion_reports_once_and_only_a_new_mention_rearms_delivery() {
        for (name, kind) in [("api", Kind::Direct), (COORDINATOR, Kind::Idle)] {
            let mut run = fixture();
            if kind == Kind::Idle {
                run.posts[0] = post(1, "api", "progress");
            }
            for delay in BACKOFF {
                let wake = reserve(&mut run, name, kind).unwrap();
                let before = Instant::now();
                assert!(matches!(wake.finish(&mut run, false), Outcome::Ignore));
                assert!(run.seen[name].delivery.retry_at.unwrap() >= before + delay);
                assert!(reserve(&mut run, name, kind).is_none());
                run.seen.get_mut(name).unwrap().delivery.retry_at = Some(Instant::now());
            }
            let wake = reserve(&mut run, name, kind).unwrap();
            let Outcome::Report(text) = wake.finish(&mut run, false) else { panic!("missing failure notice") };
            assert!(text.contains("[error]"));
            assert_eq!(mentions(&text).iter().any(|m| m == COORDINATOR), name != COORDINATOR);
            run.posts.push(post(2, SYSTEM_AUTHOR, &text));
            run.swarm.head = 2;
            assert!(reserve(&mut run, name, kind).is_none());
            assert_eq!(cursors(&run, name), (0, 0));
            run.posts.push(post(3, "reviewer", &format!("@{name} retry")));
            run.swarm.head = 3;
            assert!(reserve(&mut run, name, Kind::Direct).is_some());
        }
    }

    #[test]
    fn paginated_broadcast_preserves_read_cursor_and_suppresses_silent_reports() {
        let mut run = fixture();
        run.swarm.head = READ_LIMIT as u32 + 1;
        run.posts = (1..=run.swarm.head).map(|seq| post(seq, COORDINATOR, "@all review")).collect();
        let wake = reserve(&mut run, "api", Kind::Broadcast).unwrap();
        assert!(wake.text.contains("call read_board"));
        assert!(matches!(wake.finish(&mut run, true), Outcome::Accepted));
        assert_eq!(cursors(&run, "api"), (0, run.swarm.head));
        assert!(run.seen["api"].broadcast);
    }

    #[tokio::test]
    async fn idle_tick_retries_rejected_prompt_and_persists_queue_acceptance() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let paths = crate::AgentPaths {
            project_root: root.to_owned(),
            store_dir: root.join("store"),
            worktrees_dir: root.join("worktrees"),
            models_file: root.join("models.json"),
            cli_dir: root.join("cli"),
            catalogs: Arc::default(),
            custom_agents_dir: None,
            home_dir: None,
            env_secrets: None,
        };
        let manager = AgentManager::new(paths, tokio::runtime::Handle::current());
        let task = manager
            .create(crate::NewAgentTask {
                provider: "claude".into(),
                prompt: AgentPrompt { text: "test".into(), ..Default::default() },
                idle: true,
                ..Default::default()
            })
            .await
            .unwrap();
        let handle = manager.task(&task.id).unwrap();
        handle.state.lock().discovering_model = Some(1);
        let mut run = fixture();
        run.swarm.coordinator = task.id.clone();
        run.swarm.member_mut(COORDINATOR).unwrap().task = Some(task.id);
        run.posts[0] = post(1, "api", "progress");
        manager.swarms.runs.lock().insert("test".into(), run);
        manager.swarm_tick().await;
        manager.swarm_tick().await;
        {
            let mut runs = manager.swarms.runs.lock();
            let run = runs.get_mut("test").unwrap();
            assert_eq!(cursors(run, COORDINATOR), (0, 0));
            assert!(!run.seen[COORDINATOR].busy);
            let delivery = &mut run.seen.get_mut(COORDINATOR).unwrap().delivery;
            assert_eq!(delivery.failures, 1);
            delivery.retry_at = Some(Instant::now());
        }
        assert!(manager.swarm_step("test").is_empty());
        let Some(Action::Wake(wake)) = manager.swarm_step("test").pop() else { panic!("missing idle retry") };
        // Another turn started after planning. The task can now accept the wake into its queue.
        {
            let mut state = handle.state.lock();
            state.discovering_model = None;
            state.busy = true;
        }
        wake.deliver(&manager, "test").await;
        assert!(handle.state.lock().task.queue[0].prompt.text.contains("progress"));
        let reloaded = crate::swarm::Swarms::load(manager.swarms.dir.clone());
        assert_eq!(cursors(&reloaded.runs.lock()["test"], COORDINATOR), (1, 1));
    }
}
