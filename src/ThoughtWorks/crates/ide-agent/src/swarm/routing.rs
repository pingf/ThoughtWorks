//! A mode switch can redirect part of a group post. Never advance the shared read cursor
//! to suppress it: an earlier message in the same batch may still need delivery.
use super::*;

pub(super) type Handoffs = BTreeMap<String, std::collections::BTreeSet<u32>>;
const NOTICE: &str = "@coordinator [handoff]";

fn allowed(swarm: &AgentSwarm, author: &str, recipient: &SwarmMember) -> bool {
    author == COORDINATOR
        || is_system_author(author)
        || recipient.name == COORDINATOR
        || recipient.parent.as_deref() == Some(author)
        || swarm.member(author).is_some_and(|m| m.boss() == recipient.name)
}

pub(super) fn validate_conductor_mentions(swarm: &AgentSwarm, author: &str, targets: &[String]) -> IdeResult<()> {
    if swarm.mode != SwarmMode::Conductor || author == COORDINATOR {
        return Ok(());
    }
    for target in targets {
        let mut recipients = swarm
            .members
            .iter()
            .filter(|m| !m.removed && m.name != author && (m.name == *target || in_group(&m.name, target)))
            .peekable();
        if target == "all" || recipients.peek().is_none() || !recipients.all(|m| allowed(swarm, author, m)) {
            let boss = swarm.member(author).map_or(COORDINATOR, SwarmMember::boss);
            return Err(IdeError::invalid(format!(
                "conductor 模式：只能 @{boss}（或 @coordinator / 自己的 helper），不能 @{target}"
            )));
        }
    }
    Ok(())
}

impl Run {
    pub(super) fn routed(&self, post: &SwarmPost, member: &SwarmMember) -> bool {
        if is_system_author(&post.author) && post.text.starts_with(NOTICE) {
            return member.name == COORDINATOR;
        }
        post.author != member.name
            && addressed_to(post, &member.name)
            && !self.handoffs.get(&member.name).is_some_and(|seqs| seqs.contains(&post.seq))
            && (self.swarm.mode == SwarmMode::Blackboard || allowed(&self.swarm, &post.author, member))
    }

    pub(super) fn pending(&self, member: &SwarmMember) -> Option<&SwarmPost> {
        let after = member.read_seq.max(member.woken_seq);
        self.posts.iter().find(|p| p.seq > after && self.routed(p, member))
    }

    fn to_redirect(&self) -> Handoffs {
        let mut redirects = Handoffs::new();
        for member in self.swarm.workers() {
            let after = member.read_seq.max(member.woken_seq);
            for post in self.posts.iter().filter(|p| p.seq > after) {
                if post.author != member.name
                    && addressed_to(post, &member.name)
                    && !allowed(&self.swarm, &post.author, member)
                    && !self.handoffs.get(&member.name).is_some_and(|seqs| seqs.contains(&post.seq))
                {
                    redirects.entry(member.name.clone()).or_default().insert(post.seq);
                }
            }
        }
        redirects
    }
}

pub(super) fn remember(handoffs: &mut Handoffs, change: Option<&Change>) {
    if let Some(Change::Handoff { recipients: batch, .. }) = change {
        for (name, seqs) in batch {
            handoffs.entry(name.clone()).or_default().extend(seqs);
        }
    }
}

impl AgentManager {
    pub(super) fn change_swarm_mode(&self, run: &mut Run, mode: SwarmMode) -> IdeResult<()> {
        // Check both directions, including a conductor board saved by an older build.
        let batch = run.to_redirect();
        let notice = if batch.is_empty() {
            let updated = AgentSwarm { mode, ..run.swarm.clone() };
            self.swarms.write_state(&updated)?;
            None
        } else {
            let refs = batch
                .iter()
                .map(|(name, seqs)| {
                    let ids = seqs.iter().map(|seq| format!("#{seq}")).collect::<Vec<_>>().join(", ");
                    format!("{name}: {ids}")
                })
                .collect::<Vec<_>>()
                .join("\n");
            let text = format!(
                "{NOTICE} Review these undelivered mentions with read_board and route any remaining work.\n{refs}"
            );
            let post = run.prepare_post(SYSTEM_AUTHOR, &text, Vec::new());
            let entry = BoardEntry { post: &post, assignment: Some(Change::Handoff { mode, recipients: batch }) };
            self.swarms.append_post(&run.swarm.id, &entry)?;
            remember(&mut run.handoffs, entry.assignment.as_ref());
            Some(post)
        };
        run.swarm.mode = mode;
        run.idle_ticks = 0;
        for (name, seen) in &mut run.seen {
            seen.delivery.mode_changed(name == COORDINATOR && notice.is_some());
        }
        if let Some(post) = notice {
            self.publish_post(run, post);
        } else {
            self.emit_swarm(&run.swarm);
            self.swarms.kick.notify_one();
        }
        Ok(())
    }
}
