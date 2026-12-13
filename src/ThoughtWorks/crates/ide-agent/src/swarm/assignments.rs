//! The board is the log. Keep assignment data out of the public post and return-contract body.
use super::*;

#[derive(Serialize, Deserialize)]
pub(super) struct BoardEntry<P> {
    #[serde(flatten)]
    pub post: P,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignment: Option<Change>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Change {
    Handoff {
        mode: SwarmMode,
        recipients: routing::Handoffs,
    },
    Track {
        reassigned: Vec<String>,
        cancelled: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        round: Option<u32>,
    },
    Report {
        id: String,
        attempt: u32,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Assignment {
    #[serde(flatten)]
    item: SwarmWorkItem,
    attempt: u32,
    report_seq: Option<u32>,
    cancelled: bool,
    #[serde(skip)]
    round: Option<u32>,
}

pub(super) type Assignments = BTreeMap<String, Assignment>;

/// Apply only server-authored metadata. Old board lines derive their attempt from the first
/// track, change of owner or reopen. A progress update preserves any pending report.
pub(super) fn apply(work: &mut Assignments, post: &SwarmPost, change: Option<&Change>) {
    if let Some(Change::Report { id, attempt }) = change
        && let Some(a) = work.get_mut(id)
        && a.attempt == *attempt
        && a.item.owner == post.author
        && a.item.state != SwarmWorkState::Done
    {
        a.report_seq.get_or_insert(post.seq);
    }
    for item in &post.work_items {
        let retry = matches!(change, Some(Change::Track { reassigned, .. }) if reassigned.contains(&item.id));
        let cancelled = matches!(change, Some(Change::Track { cancelled, .. }) if cancelled.contains(&item.id));
        let previous = work.get(&item.id).filter(|a| {
            !retry
                && a.item.owner == item.owner
                && !(a.item.state == SwarmWorkState::Done && item.state != SwarmWorkState::Done)
        });
        let assignment = Assignment {
            item: item.clone(),
            attempt: previous.map_or(post.seq, |a| a.attempt),
            report_seq: previous.and_then(|a| a.report_seq),
            cancelled,
            round: match change {
                Some(Change::Track { round, .. }) => *round,
                _ => None,
            },
        };
        work.insert(item.id.clone(), assignment);
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Update {
    #[serde(flatten)]
    item: SwarmWorkItem,
    attempt: Option<u32>,
    #[serde(default)]
    reassign: bool,
    #[serde(default)]
    cancelled: bool,
}

pub(super) enum ReportCheck {
    Post(Option<Change>),
    AlreadyPosted(u32),
}

impl Run {
    pub(super) fn check_pdca_execution(&self, round: u32) -> IdeResult<()> {
        self.check_finish()?;
        if !self.assignments.values().any(|a| a.round == Some(round) && a.item.owner != COORDINATOR) {
            return Err(IdeError::invalid(
                "Dispatch and track member work for this round before submitting execution.",
            ));
        }
        if self.swarm.workers().any(|m| {
            m.task.is_none()
                || self.pending(m).is_some()
                || self.seen.get(&m.name).is_some_and(|s| s.delivery.in_flight())
        }) {
            return Err(IdeError::invalid(
                "Wait for queued or pending member dispatches before Check. Remove obsolete members.",
            ));
        }
        Ok(())
    }

    pub(super) fn check_finish(&self) -> IdeResult<()> {
        if self.swarm.state == SwarmState::Stopped {
            return Err(IdeError::invalid("the user stopped the swarm"));
        }
        let open: Vec<_> = self
            .assignments
            .values()
            .filter(|a| a.item.state != SwarmWorkState::Done)
            .map(|a| format!("{} ({} {:?}, attempt {})", a.item.id, a.item.owner, a.item.state, a.attempt))
            .collect();
        if open.is_empty() {
            return Ok(());
        }
        Err(IdeError::invalid(format!(
            "Unfinished work: {}. Check swarm status. Use track with the current attempt and state done after reviewing each report, or include cancelled:true and a summary explaining why.",
            open.join(", ")
        )))
    }

    pub(super) fn check_report(&self, author: &str, args: &Value, text: &str) -> IdeResult<ReportCheck> {
        if args.get("workId").is_none() && args.get("attempt").is_none() {
            return Ok(ReportCheck::Post(None));
        }
        let (Some(id), Some(attempt)) =
            (args["workId"].as_str(), args["attempt"].as_u64().and_then(|n| u32::try_from(n).ok()))
        else {
            return Err(IdeError::invalid("provide both workId and integer attempt from swarm status"));
        };
        let (kind, body) = parse_post_header(text);
        if !matches!(kind, Some(SwarmPostKind::Report | SwarmPostKind::Done)) || body.is_empty() {
            return Err(IdeError::invalid("use [report] or [done] with evidence for a bound report"));
        }
        let a = self.assignments.get(id).ok_or_else(|| IdeError::invalid("unknown workId, check swarm status"))?;
        if a.item.owner != author || a.attempt != attempt {
            return Err(IdeError::invalid(format!("wrong owner or stale attempt for {id}, check swarm status")));
        }
        if self.swarm.state != SwarmState::Running || a.item.state == SwarmWorkState::Done {
            return Err(IdeError::invalid("the assignment is closed or the swarm is not running"));
        }
        if let Some(seq) = a.report_seq {
            if self.posts.iter().rev().any(|p| p.seq == seq && p.text == text) {
                return Ok(ReportCheck::AlreadyPosted(seq));
            }
            return Err(IdeError::invalid(format!(
                "Already reported {id} attempt {attempt} in #{seq}. Use an ordinary message for clarification or ask the coordinator to reassign."
            )));
        }
        Ok(ReportCheck::Post(Some(Change::Report { id: id.to_owned(), attempt })))
    }
}

impl AgentManager {
    pub(super) fn track_swarm_work(&self, id: &str, author: &str, args: &Value) -> IdeResult<String> {
        if author != COORDINATOR {
            return Err(IdeError::invalid("only the coordinator can track work"));
        }
        let updates: Vec<Update> = serde_json::from_value(args["items"].clone())
            .map_err(|e| IdeError::invalid(format!("invalid work items: {e}")))?;
        if updates.is_empty() || updates.len() > 64 {
            return Err(IdeError::invalid("track 1 to 64 work items at a time"));
        }
        let mut runs = self.swarms.runs.lock();
        let run = runs.get_mut(id).ok_or_else(|| IdeError::not_found("the swarm no longer exists"))?;
        if run.swarm.state == SwarmState::Stopped {
            return Err(IdeError::invalid("the user stopped the swarm"));
        }
        run.swarm.pdca_dispatch()?;
        let active = |name: &str| run.swarm.member(name).is_some_and(|m| !m.removed);
        let mut seen = HashSet::new();
        let mut items = Vec::new();
        let mut reassigned = Vec::new();
        let mut cancelled = Vec::new();
        for Update { item, attempt, reassign, cancelled: cancel } in updates {
            let id = &item.id;
            if [id, &item.title, &item.thread].iter().any(|s| s.trim().is_empty() || s.len() > 512)
                || item.summary.len() > 4096
                || !seen.insert(id.clone())
                || (!cancel && !active(&item.owner))
                || item.waiting_on.as_ref().is_some_and(|name| name == &item.owner || !active(name))
            {
                return Err(IdeError::invalid("use unique item ids, a title, a thread and active member names"));
            }
            let prior = run.assignments.get(id);
            let done = item.state == SwarmWorkState::Done;
            if (attempt.is_some() || done || reassign) && prior.is_none_or(|a| Some(a.attempt) != attempt) {
                return Err(IdeError::invalid(format!("missing or stale attempt for {id}, check swarm status")));
            }
            if cancel && (!done || item.summary.trim().is_empty()) {
                return Err(IdeError::invalid("to cancel use state done, cancelled:true and a summary explaining why"));
            }
            if reassign && done {
                return Err(IdeError::invalid("reassign requires an open state"));
            }
            if !reassign && prior.is_some_and(|a| a.item == item && a.cancelled == cancel) {
                continue;
            }
            if done {
                let a = prior.ok_or_else(|| IdeError::invalid("track work before closing it"))?;
                if a.item.owner != item.owner || a.item.state == SwarmWorkState::Done {
                    return Err(IdeError::invalid(format!(
                        "cannot change owner or revise a closed outcome while closing {id}"
                    )));
                }
                if cancel {
                    cancelled.push(id.clone());
                } else if a.report_seq.is_none() && (item.owner != COORDINATOR || item.summary.trim().is_empty()) {
                    return Err(IdeError::invalid(format!(
                        "{id} needs a report from {} via post_message with workId and attempt {}, or cancel with cancelled:true and a reason in summary",
                        item.owner, a.attempt
                    )));
                }
            }
            if reassign {
                reassigned.push(id.clone());
            }
            items.push(item);
        }
        if items.is_empty() {
            return Ok("Work items are up to date.".into());
        }
        let message = items
            .iter()
            .map(|item| {
                let outcome =
                    if cancelled.contains(&item.id) { "Cancelled".to_owned() } else { format!("{:?}", item.state) };
                format!("- {} [{}] ({}, {outcome}) {}", item.title, item.id, item.owner, item.summary)
            })
            .collect::<Vec<_>>()
            .join("\n");
        let change = Change::Track { reassigned, cancelled, round: run.swarm.enabled_pdca().map(|s| s.round) };
        let post = run.prepare_post(author, &message, items);
        let seq = self.record_post(run, post, Some(change))?;
        let attempts: BTreeMap<_, _> = seen.iter().map(|id| (id, run.assignments[id].attempt)).collect();
        Ok(format!("Work items updated in #{seq}. Current attempts by workId: {}", json!(attempts)))
    }
}
