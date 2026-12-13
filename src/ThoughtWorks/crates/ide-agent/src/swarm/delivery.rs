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
    retry: Option<Retry>,
    exhausted_through: Option<u32>,
}

#[derive(Clone)]
struct Retry {
    through: u32,
    failures: usize,
    at: Instant,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Mention,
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
    target: u32,
    more: bool,
    broadcast: bool,
    text: String,
}

enum Outcome {
    Ignore,
    Accepted,
    Report(String),
}

impl Delivery {
    // Invalidate even across a rapid mode round trip. A prompt already accepted by
    // the task cannot be withdrawn. A handoff may expedite the next retry but
    // cannot replenish the budget or rearm an exhausted coordinator.
    pub(super) fn mode_changed(&mut self, handoff: bool) {
        self.pending = Weak::new();
        if handoff && let Some(retry) = &mut self.retry {
            retry.at = Instant::now();
        }
    }

    // A redirected tail may leave earlier legal mentions in the failed batch.
    // Never transfer its failure count to a post added after that batch.
    pub(super) fn retarget_retry(
        &mut self,
        member: &SwarmMember,
        posts: &[SwarmPost],
        redirected: &std::collections::BTreeSet<u32>,
    ) {
        let Some(retry) = self.retry.as_mut().filter(|r| redirected.contains(&r.through)) else { return };
        let after = member.read_seq.max(member.woken_seq);
        let last = posts.iter().rev().find(|p| {
            p.seq > after
                && p.seq <= retry.through
                && !redirected.contains(&p.seq)
                && p.author != member.name
                && super::addressed_to(p, &member.name)
        });
        if let Some(post) = last {
            retry.through = post.seq;
        } else {
            self.retry = None;
        }
    }

    pub(super) fn in_flight(&self) -> bool {
        self.pending.strong_count() > 0
    }

    // Appending to a failed batch cannot extend its budget. Reading it independently
    // retires both the delay and the count, even if unrelated posts advanced the board.
    fn retry_for(&self, member: &SwarmMember) -> Option<&Retry> {
        self.retry.as_ref().filter(|retry| member.read_seq.max(member.woken_seq) < retry.through)
    }

    pub(super) fn backing_off(&self, member: &SwarmMember) -> bool {
        self.retry_for(member).is_some_and(|retry| Instant::now() < retry.at)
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
        if self.in_flight() || self.backing_off(member) {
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
        let target = unread.last()?.seq;
        let broadcast = kind == Kind::Mention && unread.iter().all(|post| post.mentions.iter().all(|m| m == "all"));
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
            target,
            more,
            broadcast,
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
            && (self.name == COORDINATOR || run.swarm.pdca_dispatch().is_ok())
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
            seen.broadcast = self.broadcast;
            member.woken_seq = member.woken_seq.max(self.head);
            if !self.more {
                member.read_seq = member.read_seq.max(self.target);
            }
            return Outcome::Accepted;
        }

        if member.read_seq != self.read || member.woken_seq != self.woken {
            return Outcome::Ignore;
        }
        let delivery = &mut seen.delivery;
        delivery.pending = Weak::new();
        let failures = delivery.retry_for(member).map_or(0, |retry| retry.failures);
        if let Some(delay) = BACKOFF.get(failures) {
            delivery.retry = Some(Retry { through: self.target, failures: failures + 1, at: Instant::now() + *delay });
            return Outcome::Ignore;
        }
        delivery.retry = None;
        delivery.exhausted_through = Some(self.head);
        let boss = member.boss();
        let target =
            if self.name == COORDINATOR || in_group(&self.name, boss) { String::new() } else { format!("@{boss} ") };
        Outcome::Report(format!(
            "{target}[error] Could not wake {} after {} attempts (board through #{}). Automatic wakes are paused. Retry with a new non-system mention of this member, or stop and resume the swarm.",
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
        manager.observe_pdca(id);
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
        Run {
            swarm,
            posts: vec![post(1, COORDINATOR, "@api check")],
            assignments: Default::default(),
            handoffs: Default::default(),
            seen: Default::default(),
            idle_ticks: 0,
        }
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
            .filter(|p| p.seq > m.read_seq && p.author != name && (kind == Kind::Idle || run.routed(p, m)))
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
        let wake = reserve(&mut run, "api", Kind::Mention).unwrap();
        assert!(reserve(&mut run, "api", Kind::Mention).is_none());
        assert_eq!(cursors(&run, "api"), (0, 0));
        assert!(!run.seen["api"].busy);
        drop(wake);
        assert!(reserve(&mut run, "api", Kind::Mention).is_some());
    }

    #[test]
    fn failure_preserves_unread_then_success_only_acknowledges_the_snapshot() {
        let mut run = fixture();
        let wake = reserve(&mut run, "api", Kind::Mention).unwrap();
        assert!(matches!(wake.finish(&mut run, false), Outcome::Ignore));
        assert_eq!(cursors(&run, "api"), (0, 0));
        assert!(!run.seen["api"].busy);
        assert!(reserve(&mut run, "api", Kind::Mention).is_none());
        run.seen.get_mut("api").unwrap().delivery.retry.as_mut().unwrap().at = Instant::now();
        let retry = reserve(&mut run, "api", Kind::Mention).unwrap();
        run.posts.push(post(2, COORDINATOR, "@api later"));
        run.swarm.head = 2;
        assert!(retry.ready(&run));
        assert!(matches!(retry.finish(&mut run, true), Outcome::Accepted));
        assert_eq!(cursors(&run, "api"), (1, 1));
        assert_eq!(wake_trigger(run.swarm.member("api").unwrap(), &run.posts).unwrap().seq, 2);
        assert_eq!(run.seen["api"].head_at_start, 1);
        assert!(run.seen["api"].busy);
        assert!(run.seen["api"].delivery.retry.is_none());
    }

    #[test]
    fn concurrent_reads_invalidate_unsent_wakes_and_are_never_rolled_back() {
        for accepted in [true, false] {
            let mut run = fixture();
            let wake = reserve(&mut run, "api", Kind::Mention).unwrap();
            let member = run.swarm.member_mut("api").unwrap();
            member.read_seq = 8;
            member.woken_seq = 7;
            assert!(!wake.ready(&run));
            wake.finish(&mut run, accepted);
            assert_eq!(cursors(&run, "api"), (8, 7));
            assert!(run.seen["api"].delivery.retry.is_none());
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
            let wake = reserve(&mut run, "api", Kind::Mention).unwrap();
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
        let old = reserve(&mut run, "api", Kind::Mention).unwrap();
        run.seen.get_mut("api").unwrap().delivery = Delivery::default();
        let new = reserve(&mut run, "api", Kind::Mention).unwrap();
        assert!(!old.ready(&run));
        assert!(matches!(old.finish(&mut run, true), Outcome::Ignore));
        assert!(new.ready(&run));
        assert_eq!(cursors(&run, "api"), (0, 0));
    }

    #[test]
    fn consuming_a_failed_batch_clears_its_delay_and_failure_count() {
        for (name, kind) in [("api", Kind::Mention), (COORDINATOR, Kind::Idle)] {
            let mut run = fixture();
            if kind == Kind::Idle {
                run.posts[0] = post(1, "api", "progress");
            }
            // The board head can be newer than the last post for this recipient.
            run.posts.push(post(2, COORDINATOR, "unrelated"));
            run.swarm.head = 2;
            let first = reserve(&mut run, name, kind).unwrap();
            assert!(matches!(first.finish(&mut run, false), Outcome::Ignore));
            run.seen.get_mut(name).unwrap().delivery.retry.as_mut().unwrap().at = Instant::now();
            let second = reserve(&mut run, name, kind).unwrap();
            assert!(matches!(second.finish(&mut run, false), Outcome::Ignore));
            run.swarm.member_mut(name).unwrap().read_seq = 1;
            run.posts.push(post(3, "reviewer", &format!("@{name} next")));
            run.swarm.head = 3;
            let fresh = reserve(&mut run, name, Kind::Mention).expect("new work must not inherit the delay");
            assert!(matches!(fresh.finish(&mut run, false), Outcome::Ignore));
            assert_eq!(run.seen[name].delivery.retry.as_ref().unwrap().failures, 1);
        }
    }

    #[test]
    fn partial_read_does_not_reset_a_paginated_idle_retry() {
        let mut run = fixture();
        run.swarm.head = READ_LIMIT as u32 + 5;
        run.posts = (1..=run.swarm.head).map(|seq| post(seq, "api", "progress")).collect();
        run.swarm.member_mut(COORDINATOR).unwrap().woken_seq = run.swarm.head - 1;
        let first = reserve(&mut run, COORDINATOR, Kind::Idle).unwrap();
        assert!(matches!(first.finish(&mut run, false), Outcome::Ignore));
        run.swarm.member_mut(COORDINATOR).unwrap().read_seq = READ_LIMIT as u32;
        assert!(reserve(&mut run, COORDINATOR, Kind::Idle).is_none());
        assert_eq!(run.seen[COORDINATOR].delivery.retry.as_ref().unwrap().through, run.swarm.head);
    }

    #[test]
    fn appending_mentions_does_not_extend_the_retry_budget() {
        let mut run = fixture();
        for seq in 2..=3 {
            let wake = reserve(&mut run, "api", Kind::Mention).unwrap();
            assert!(matches!(wake.finish(&mut run, false), Outcome::Ignore));
            run.posts.push(post(seq, COORDINATOR, "@api more"));
            run.swarm.head = seq;
            assert!(reserve(&mut run, "api", Kind::Mention).is_none());
            run.seen.get_mut("api").unwrap().delivery.retry.as_mut().unwrap().at = Instant::now();
        }
        let third = reserve(&mut run, "api", Kind::Mention).unwrap();
        assert!(matches!(third.finish(&mut run, false), Outcome::Report(_)));
    }

    #[test]
    fn a_targeted_post_anywhere_in_a_broadcast_batch_requires_a_reply() {
        for position in [1, 2, READ_LIMIT as u32 + 1] {
            let mut run = fixture();
            run.swarm.head = READ_LIMIT as u32 + 1;
            run.posts = (1..=run.swarm.head)
                .map(|seq| post(seq, COORDINATOR, if seq == position { "@api check" } else { "@all update" }))
                .collect();
            let wake = reserve(&mut run, "api", Kind::Mention).unwrap();
            assert!(matches!(wake.finish(&mut run, true), Outcome::Accepted));
            assert!(!run.seen["api"].broadcast);
        }
    }

    #[test]
    fn exhaustion_reports_once_and_only_a_new_mention_rearms_delivery() {
        for (name, kind) in [("api", Kind::Mention), (COORDINATOR, Kind::Idle)] {
            let mut run = fixture();
            if kind == Kind::Idle {
                run.posts[0] = post(1, "api", "progress");
            }
            for delay in BACKOFF {
                let wake = reserve(&mut run, name, kind).unwrap();
                let before = Instant::now();
                assert!(matches!(wake.finish(&mut run, false), Outcome::Ignore));
                assert!(run.seen[name].delivery.retry.as_ref().unwrap().at >= before + delay);
                assert!(reserve(&mut run, name, kind).is_none());
                run.seen.get_mut(name).unwrap().delivery.retry.as_mut().unwrap().at = Instant::now();
            }
            let wake = reserve(&mut run, name, kind).unwrap();
            let Outcome::Report(text) = wake.finish(&mut run, false) else { panic!("missing failure notice") };
            assert!(text.contains("[error]"));
            assert!(text.contains("non-system mention"));
            assert!(text.contains("stop and resume"));
            assert_eq!(mentions(&text).iter().any(|m| m == COORDINATOR), name != COORDINATOR);
            run.posts.push(post(2, SYSTEM_AUTHOR, &text));
            run.swarm.head = 2;
            assert!(reserve(&mut run, name, kind).is_none());
            assert_eq!(cursors(&run, name), (0, 0));
            run.posts.push(post(3, SYSTEM_AUTHOR, &format!("@{name} reminder")));
            run.swarm.head = 3;
            assert!(reserve(&mut run, name, Kind::Mention).is_none());
            run.posts.push(post(4, "reviewer", &format!("@{name} retry")));
            run.swarm.head = 4;
            assert!(reserve(&mut run, name, Kind::Mention).is_some());
        }
    }

    #[test]
    fn paginated_broadcast_preserves_read_cursor_and_suppresses_silent_reports() {
        let mut run = fixture();
        run.swarm.head = READ_LIMIT as u32 + 1;
        run.posts = (1..=run.swarm.head).map(|seq| post(seq, COORDINATOR, "@all review")).collect();
        let wake = reserve(&mut run, "api", Kind::Mention).unwrap();
        assert!(wake.text.contains("call read_board"));
        assert!(matches!(wake.finish(&mut run, true), Outcome::Accepted));
        assert_eq!(cursors(&run, "api"), (0, run.swarm.head));
        assert!(run.seen["api"].broadcast);
    }

    async fn idle_manager(root: &std::path::Path) -> (AgentManager, Arc<crate::Task>) {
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
        (manager, handle)
    }

    fn broadcast_backlog(manager: &AgentManager, sparse: bool) -> Run {
        let mut run = fixture();
        for name in ["web", "worker-1", "worker-2", "worker-3", "worker-4", "worker-5", "worker-6"] {
            let mut member = run.swarm.member("api").unwrap().clone();
            member.name = name.to_owned();
            run.swarm.members.push(member);
        }
        run.swarm.head = if sparse { 1000 } else { 500 };
        run.posts = (1..=run.swarm.head)
            .map(|seq| post(seq, "web", if sparse && seq % 2 == 0 { "note" } else { "@all progress" }))
            .collect();
        manager.swarms.save_state(&run.swarm);
        let mut bytes = Vec::new();
        for p in &run.posts {
            serde_json::to_writer(&mut bytes, p).unwrap();
            bytes.push(b'\n');
        }
        std::fs::write(manager.swarms.folder("test").join("board.jsonl"), bytes).unwrap();
        run
    }

    #[tokio::test]
    async fn consecutive_handoff_references_fit_and_survive_reload() {
        let tmp = tempfile::tempdir().unwrap();
        let (manager, _) = idle_manager(tmp.path()).await;
        let mut run = broadcast_backlog(&manager, false);
        manager.change_swarm_mode(&mut run, SwarmMode::Conductor).unwrap();
        let loaded = crate::swarm::Swarms::load(manager.swarms.dir.clone());
        let runs = loaded.runs.lock();
        let restored = &runs["test"];
        let notice = restored.posts.last().unwrap();
        assert_eq!(notice.seq, 501);
        assert_eq!(notice.text.matches(": #1-#500").count(), 7);
        assert_eq!(restored.handoffs.len(), 7);
        for (name, seqs) in &restored.handoffs {
            assert!(notice.text.contains(&format!("{name}: #1-#500")));
            assert!(seqs.iter().copied().eq(1..=500));
        }
    }

    #[tokio::test]
    async fn oversized_sparse_handoff_keeps_mode_reservations_cursors_and_log() {
        let tmp = tempfile::tempdir().unwrap();
        let (manager, _) = idle_manager(tmp.path()).await;
        let mut run = broadcast_backlog(&manager, true);
        let wake = reserve(&mut run, "api", Kind::Mention).unwrap();
        let before = run.swarm.clone();
        let dir = manager.swarms.folder("test");
        let disk = || (std::fs::read(dir.join("board.jsonl")).unwrap(), std::fs::read(dir.join("state.json")).unwrap());
        let original = disk();
        let err = manager.change_swarm_mode(&mut run, SwarmMode::Conductor).unwrap_err();
        assert!(err.message.contains("read_board") && err.message.contains("retry") && err.message.contains("api"));
        assert_eq!(run.swarm, before);
        assert!(run.handoffs.is_empty() && wake.ready(&run));
        assert_eq!(run.posts.len(), 1000);
        assert_eq!(disk(), original);
        // Draining some of the backlog makes the exact remaining references fit.
        for member in &mut run.swarm.members {
            member.read_seq = 500;
        }
        manager.change_swarm_mode(&mut run, SwarmMode::Conductor).unwrap();
        assert!(run.posts.last().unwrap().text.ends_with("#999"));
        assert!(run.handoffs["api"].iter().copied().eq((501..=999).step_by(2)));
    }

    #[tokio::test]
    async fn retry_budget_follows_only_surviving_targets_of_the_failed_batch() {
        let tmp = tempfile::tempdir().unwrap();
        let (manager, _) = idle_manager(tmp.path()).await;
        for partial in [false, true] {
            let mut run = fixture();
            run.swarm.id = format!("retry-{partial}");
            let mut peer = run.swarm.member("api").unwrap().clone();
            peer.name = "web".into();
            run.swarm.members.push(peer);
            if !partial {
                run.posts[0] = post(1, "web", "@api peer");
            }
            run.posts.push(post(2, "web", "@api tail"));
            run.swarm.head = 2;
            let failed = reserve(&mut run, "api", Kind::Mention).unwrap();
            assert!(matches!(failed.finish(&mut run, false), Outcome::Ignore));
            // A legal mention arriving after the failed attempt is outside its retry budget.
            run.posts.push(post(3, COORDINATOR, "@api new"));
            run.swarm.head = 3;
            manager.change_swarm_mode(&mut run, SwarmMode::Conductor).unwrap();
            let delivery = &mut run.seen.get_mut("api").unwrap().delivery;
            if partial {
                let retry = delivery.retry.as_mut().unwrap();
                assert_eq!((retry.through, retry.failures), (1, 1));
                retry.at = Instant::now();
            } else {
                assert!(delivery.retry.is_none());
            }
            let next = reserve(&mut run, "api", Kind::Mention).unwrap();
            assert!(!next.text.contains("peer") && !next.text.contains("tail"));
            assert!(matches!(next.finish(&mut run, false), Outcome::Ignore));
            assert_eq!(run.seen["api"].delivery.retry.as_ref().unwrap().failures, if partial { 2 } else { 1 });
        }
    }

    #[tokio::test]
    async fn mode_round_trip_invalidates_reserved_wakes_and_excludes_redirected_text() {
        let tmp = tempfile::tempdir().unwrap();
        let (manager, _) = idle_manager(tmp.path()).await;
        let worker = manager
            .create(crate::NewAgentTask {
                provider: "claude".into(),
                prompt: AgentPrompt { text: "api".into(), ..Default::default() },
                idle: true,
                ..Default::default()
            })
            .await
            .unwrap();
        {
            let mut runs = manager.swarms.runs.lock();
            let run = runs.get_mut("test").unwrap();
            let mut peer = run.swarm.member("api").unwrap().clone();
            peer.name = "web".into();
            run.swarm.members.push(peer);
            run.swarm.member_mut("api").unwrap().task = Some(worker.id);
            run.posts = vec![
                post(1, COORDINATOR, "@api allowed"),
                post(2, "web", "@api peer mention"),
                post(3, "web", "@all old broadcast"),
                post(4, SYSTEM_AUTHOR, "@api system notice"),
            ];
            run.swarm.head = 4;
        }
        let wake_api = || {
            manager
                .swarm_step("test")
                .into_iter()
                .find_map(|action| match action {
                    Action::Wake(wake) if wake.name == "api" => Some(wake),
                    _ => None,
                })
                .unwrap()
        };
        let old = wake_api();
        assert!(old.text.contains("peer mention"));
        for mode in [SwarmMode::Conductor, SwarmMode::Blackboard] {
            {
                let mut runs = manager.swarms.runs.lock();
                let run = runs.get_mut("test").unwrap();
                manager.change_swarm_mode(run, mode).unwrap();
                assert!(!old.ready(run));
                assert!(matches!(old.finish(run, true), Outcome::Ignore));
                assert_eq!(cursors(run, "api"), (0, 0));
            }
            let current = wake_api();
            assert!(current.text.contains("allowed") && current.text.contains("system notice"));
            assert!(!current.text.contains("peer mention") && !current.text.contains("old broadcast"));
        }
    }

    #[tokio::test]
    async fn handoff_expedites_idle_retry_without_replenishing_the_budget() {
        let tmp = tempfile::tempdir().unwrap();
        let (manager, _) = idle_manager(tmp.path()).await;
        manager.swarm_tick().await;
        manager.swarm_tick().await;
        for seq in [2, 4, 7] {
            {
                let mut runs = manager.swarms.runs.lock();
                let run = runs.get_mut("test").unwrap();
                if seq == 2 {
                    let mut peer = run.swarm.member("api").unwrap().clone();
                    peer.name = "web".into();
                    run.swarm.members.push(peer);
                    assert_eq!(run.seen[COORDINATOR].delivery.retry.as_ref().unwrap().failures, 1);
                } else {
                    manager.change_swarm_mode(run, SwarmMode::Blackboard).unwrap();
                }
                run.posts.push(post(seq, "web", "@api peer"));
                run.swarm.head = seq;
                manager.change_swarm_mode(run, SwarmMode::Conductor).unwrap();
            }
            manager.swarm_tick().await;
            let runs = manager.swarms.runs.lock();
            let run = &runs["test"];
            let delivery = &run.seen[COORDINATOR].delivery;
            if seq == 2 {
                assert_eq!(delivery.retry.as_ref().unwrap().failures, 2);
            } else {
                assert_eq!(delivery.exhausted_through, Some(5));
                assert_eq!(run.posts.iter().filter(|p| p.text.contains("Could not wake")).count(), 1);
            }
        }
    }

    #[tokio::test]
    async fn paginated_idle_retry_keeps_budget_until_the_last_unread_post() {
        let tmp = tempfile::tempdir().unwrap();
        let (manager, handle) = idle_manager(tmp.path()).await;
        let last = READ_LIMIT as u32 + 2;
        {
            let mut runs = manager.swarms.runs.lock();
            let run = runs.get_mut("test").unwrap();
            run.swarm.head = last;
            run.posts = (1..=last).map(|seq| post(seq, "api", "progress")).collect();
        }
        let read = |seq| {
            manager.swarm_tool_for_seat(
                crate::swarm::AgentTaskSwarm { swarm_id: "test".into(), member: COORDINATOR.into() },
                &handle.id,
                "read_board",
                serde_json::json!({"seq":seq}),
            )
        };
        for failures in 1..=2 {
            manager.swarm_tick().await;
            manager.swarm_tick().await;
            {
                let mut runs = manager.swarms.runs.lock();
                let run = runs.get_mut("test").unwrap();
                let retry = run.seen.get_mut(COORDINATOR).unwrap().delivery.retry.as_mut().unwrap();
                assert_eq!((retry.through, retry.failures), (last, failures));
                retry.at = Instant::now();
            }
            if failures == 1 {
                read(last - 1).await.unwrap();
            }
        }
        assert_eq!(cursors(&manager.swarms.runs.lock()["test"], COORDINATOR), (last - 1, 0));
        read(last).await.unwrap();
        {
            let mut runs = manager.swarms.runs.lock();
            let run = runs.get_mut("test").unwrap();
            run.swarm.head += 1;
            run.posts.push(post(last + 1, "api", "new batch"));
        }
        manager.swarm_tick().await;
        manager.swarm_tick().await;
        let runs = manager.swarms.runs.lock();
        let run = &runs["test"];
        assert_eq!(cursors(run, COORDINATOR), (last, 0));
        let retry = run.seen[COORDINATOR].delivery.retry.as_ref().unwrap();
        assert_eq!((retry.through, retry.failures), (last + 1, 1));
    }

    #[tokio::test]
    async fn idle_tick_retries_rejected_prompt_and_persists_queue_acceptance() {
        let tmp = tempfile::tempdir().unwrap();
        let (manager, handle) = idle_manager(tmp.path()).await;
        manager.swarm_tick().await;
        manager.swarm_tick().await;
        {
            let mut runs = manager.swarms.runs.lock();
            let run = runs.get_mut("test").unwrap();
            assert_eq!(cursors(run, COORDINATOR), (0, 0));
            assert!(!run.seen[COORDINATOR].busy);
            let delivery = &mut run.seen.get_mut(COORDINATOR).unwrap().delivery;
            assert_eq!(delivery.retry.as_ref().unwrap().failures, 1);
            delivery.retry.as_mut().unwrap().at = Instant::now();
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
