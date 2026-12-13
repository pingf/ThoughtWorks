//! Swarms: a coordinator task splits work among member tasks that talk on one shared,
//! append-only board.
//!
//! Every member is an ordinary task of this project, with its own session and (usually) its own
//! worktree. Members reach the board through three private MCP tools (`swarm`, `post_message`,
//! `read_board`) bound to the calling member session. A member whose
//! turn ended is waiting: it costs nothing until a post @mentions it, and then
//! [`AgentManager::swarm_tick`] sends it a message with the posts it has to read.
//!
//! The board and roster are plain files: `<store>/swarms/<id>/board.jsonl` (one post per line)
//! and `state.json`.
//!
//! A member may run on another machine ([`crate::machines`]): its task and worktree stay here,
//! its agent runs there in a checkout of its branch. Before anyone is woken the commits of
//! members elsewhere come here, and a member elsewhere gets the others' branches before it is
//! woken. Each machine runs at most its Settings › Agents › Swarm number of members at once;
//! the others wait for a free place.

mod assignments;
mod delivery;
mod pdca;
mod pdca_ledger;
mod pdca_runtime;
mod routing;

pub use pdca::{SwarmPdcaConfig, SwarmPdcaDecision, SwarmPdcaExit, SwarmPdcaPhase, SwarmPdcaRound, SwarmPdcaState};
use routing::{Handoffs, validate_conductor_mentions};

use crate::{AgentConfigChoice, AgentManager, AgentPrompt, AgentStatus, AgentTask, Isolation, NewAgentTask};
use assignments::{Assignments, BoardEntry, Change, ReportCheck};
pub use ide_core::settings::SwarmMode;
use ide_core::settings::{AgentSwarmSettings, SWARM_LOCAL_MACHINE};
use ide_core::{IdeError, IdeResult, IpcPath};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use specta::Type;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// The most workers a swarm runs (the coordinator not counted).
pub const MAX_WORKERS: usize = 8;
/// How many posts one `read_board` call or wake-up message carries.
const READ_LIMIT: usize = 30;
/// Longest post text kept on the board.
const MAX_POST_CHARS: usize = 20_000;
/// Longest post text quoted inline in a wake-up message; the rest is a `read_board{seq}` away.
const WAKE_POST_CHARS: usize = 6_000;
/// Total character budget for a multi-post `read_board` response; individual posts can always be
/// fetched completely via `read_board{seq}`.
const READ_BOARD_BUDGET_CHARS: usize = 60_000;
/// Maximum excerpt of a worker's final assistant message captured when it ends a turn silently.
const SILENT_FALLBACK_CHARS: usize = 4_000;
/// Persisted schema version of `AgentSwarm` (`state.json`) and `board.jsonl`.
pub const SWARM_SCHEMA_VERSION: u32 = 2;
/// The board's own author: system notices.
pub const SYSTEM_AUTHOR: &str = "thoughtworks";
/// Legacy system author name migrated to [`SYSTEM_AUTHOR`] on load.
pub const LEGACY_SYSTEM_AUTHOR: &str = "openidea";
pub const COORDINATOR: &str = "coordinator";
/// Names a member can't take.
const RESERVED: [&str; 6] = [COORDINATOR, "all", SYSTEM_AUTHOR, LEGACY_SYSTEM_AUTHOR, "you", "user"];

fn is_system_author(author: &str) -> bool {
    author == SYSTEM_AUTHOR || author == LEGACY_SYSTEM_AUTHOR
}
/// The scheduler's polling interval while a swarm is active.
const TICK: Duration = Duration::from_millis(800);
/// How long a move waits for the member's stopped turn to end.
const MOVE_STOP_WAIT: Duration = Duration::from_secs(15);

/// Which seat a task holds in a swarm.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AgentTaskSwarm {
    pub swarm_id: String,
    /// The member's name on the board (`coordinator` for the coordinator).
    pub member: String,
}

impl AgentTaskSwarm {
    pub fn is_coordinator(&self) -> bool {
        self.member == COORDINATOR
    }
}

/// Where a worker works.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum SwarmWorkspace {
    /// A worktree on a branch of its own: for members who change files.
    #[default]
    Own,
    /// The coordinator's folder: for members who read and review.
    Shared,
    /// A per-task folder for research that does not need project files.
    Scratch,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum SwarmState {
    #[default]
    Running,
    /// The user stopped every member; nobody is woken until it is resumed.
    Stopped,
    /// The coordinator posted `[done]` or PDCA finished (including interruption by a limit).
    Done,
}

/// A member as `swarm{action:"add"}` asks for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewMember {
    pub name: String,
    /// What it owns (files, a module, a question): one line.
    pub owns: String,
    /// Everything the member knows about its job.
    pub brief: String,
    /// [`crate::AgentProvider::id`]; the adding member's own agent when absent.
    pub provider: Option<String>,
    /// The model's value; the agent's default when absent.
    pub model: Option<String>,
    /// The thinking effort's value (`low`, `high`…); the agent's default when absent.
    pub effort: Option<String>,
    pub workspace: SwarmWorkspace,
    /// Where it runs: [`LOCAL_HANDLE`], a machine's handle, or anywhere with room (`None`).
    pub machine: Option<String>,
    /// Target IDE window (label, project name, or root path); `None` = coordinator's window.
    pub window: Option<String>,
}

/// How the coordinator names this computer.
pub const LOCAL_HANDLE: &str = "this-computer";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct SwarmMember {
    pub name: String,
    /// Its task; `None` only for the coordinator while its task is being created.
    pub task: Option<String>,
    pub provider: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub workspace: SwarmWorkspace,
    #[serde(default)]
    pub owns: String,
    /// The post that carries its brief.
    #[serde(default)]
    pub brief_seq: Option<u32>,
    /// The newest post it has read.
    #[serde(default)]
    pub read_seq: u32,
    /// The board's head when it was last woken: a post wakes it once.
    #[serde(default)]
    pub woken_seq: u32,
    /// Its newest post.
    #[serde(default)]
    pub post_seq: u32,
    /// Taken off the swarm; its task and branch stay.
    #[serde(default)]
    pub removed: bool,
    /// The member that added it as a helper; `None` for the coordinator's members.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub parent: Option<String>,
    /// Where it was asked to run: [`LOCAL_HANDLE`], a machine's id, or anywhere (`None`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub want: Option<String>,
    /// The machine it runs on (its id); `None` for this computer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub machine: Option<String>,
    /// That machine's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub machine_label: Option<String>,
    /// Waiting for a free place on a machine; it has no task yet.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[specta(optional)]
    pub queued: bool,
    /// The window hosting this member's task; `None` = the coordinator's window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub window: Option<String>,
    /// Display name of the member's project when running in another window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub project_name: Option<String>,
}

impl SwarmMember {
    /// Whom it reports to: the member that added it, else the coordinator.
    pub fn boss(&self) -> &str {
        self.parent.as_deref().unwrap_or(COORDINATOR)
    }
}

/// A swarm's roster and state, without its posts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AgentSwarm {
    #[serde(default)]
    pub version: u32,
    pub id: String,
    pub title: String,
    /// The coordinator's task.
    pub coordinator: String,
    pub project_root: Option<IpcPath>,
    pub state: SwarmState,
    #[serde(default)]
    pub mode: SwarmMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub policy: Option<crate::workflow::ThoughtDispatchPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub pdca: Option<SwarmPdcaState>,
    pub created_ms: f64,
    /// The newest post's number.
    pub head: u32,
    /// The coordinator first.
    pub members: Vec<SwarmMember>,
}

impl AgentSwarm {
    fn member(&self, name: &str) -> Option<&SwarmMember> {
        self.members.iter().find(|m| m.name == name)
    }
    fn member_mut(&mut self, name: &str) -> Option<&mut SwarmMember> {
        self.members.iter_mut().find(|m| m.name == name)
    }
    fn workers(&self) -> impl Iterator<Item = &SwarmMember> {
        self.members.iter().filter(|m| m.name != COORDINATOR && !m.removed)
    }
    fn names(&self) -> Vec<String> {
        self.members.iter().filter(|m| !m.removed).map(|m| m.name.clone()).collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum SwarmWorkState {
    Planned,
    Running,
    InReview,
    Blocked,
    Done,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct SwarmWorkItem {
    pub id: String,
    pub title: String,
    pub thread: String,
    pub owner: String,
    pub state: SwarmWorkState,
    #[serde(default)]
    pub summary: String,
    pub waiting_on: Option<String>,
}

/// Structured kind parsed from a post's leading tag (`[done]`, `[blocked]`, `[report]`, ...).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum SwarmPostKind {
    Done,
    Blocked,
    Report,
    Error,
    Silent,
    Stall,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct SwarmPost {
    pub seq: u32,
    pub author: String,
    pub text: String,
    pub time_ms: f64,
    /// The members it addresses, as written (`all` for `@all`).
    #[serde(default)]
    pub mentions: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub work_items: Vec<SwarmWorkItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub kind: Option<SwarmPostKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub validation: Option<crate::workflow::ReturnValidationResult>,
}

fn latest_work(posts: &[SwarmPost]) -> BTreeMap<&str, &SwarmWorkItem> {
    posts.iter().flat_map(|p| &p.work_items).map(|i| (i.id.as_str(), i)).collect()
}

/// A swarm with its posts, for the Swarm view.
#[derive(Clone, Debug, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AgentSwarmBoard {
    pub swarm: AgentSwarm,
    pub posts: Vec<SwarmPost>,
}

/// What a new task's seat in a swarm brings with it.
pub(crate) struct Seat {
    pub workspace: SwarmWorkspace,
    pub meta: AgentTaskSwarm,
    /// Sent ahead of the first message and not shown in the conversation.
    pub preface: String,
    /// The other machine the agent runs on.
    pub machine: Option<crate::machines::Machine>,
}

// ---------------------------------------------------------------------------------------------
// Mentions and wake rules

/// `@name` tokens in `text`, in order and without repeats: names of members, `all`, or a
/// group (`@tester` for `tester-1`…). A mention needs a non-word character (or nothing)
/// before the `@`, so an e-mail address is none.
pub fn mentions(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '@' && (i == 0 || !is_name_char(chars[i - 1])) {
            let start = i + 1;
            let mut end = start;
            while end < chars.len() && is_name_char(chars[end]) {
                end += 1;
            }
            // A trailing `-` or `.` ends the sentence, not the name.
            while end > start && matches!(chars[end - 1], '-' | '.') {
                end -= 1;
            }
            if end > start {
                let name: String = chars[start..end].iter().collect::<String>().to_lowercase();
                if !out.contains(&name) {
                    out.push(name);
                }
            }
            i = end.max(start);
        } else {
            i += 1;
        }
    }
    out
}

fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')
}

/// Whether `post` calls on `member`: by name, as `@all`, or through its group
/// (`@tester` reaches `tester-2`).
pub fn addressed_to(post: &SwarmPost, member: &str) -> bool {
    post.mentions.iter().any(|m| m == member || m == "all" || in_group(member, m))
}

fn in_group(member: &str, group: &str) -> bool {
    // The coordinator is a single seat, even when a worker is called coordinator-1.
    if group == COORDINATOR {
        return false;
    }
    member
        .strip_prefix(group)
        .and_then(|rest| rest.strip_prefix('-'))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// The first post that should wake `member`: by someone else, newer than everything it has read
/// or been woken for, and addressed to it.
pub fn wake_trigger<'a>(member: &SwarmMember, posts: &'a [SwarmPost]) -> Option<&'a SwarmPost> {
    let after = member.read_seq.max(member.woken_seq);
    posts.iter().find(|p| p.seq > after && p.author != member.name && addressed_to(p, &member.name))
}

/// A member name: lowercase letters, digits, `-` and `_`, starting with a letter.
pub fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && name.len() <= 32
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
        && !name.ends_with('-')
        && !RESERVED.contains(&name)
}

/// Parses an optional leading `@mentions [kind]` prefix and returns `(kind, body)`.
fn parse_post_header(text: &str) -> (Option<SwarmPostKind>, &str) {
    let mut rest = text.trim_start();
    while let Some(after_at) = rest.strip_prefix('@') {
        let len = after_at.find(|c: char| !is_name_char(c)).unwrap_or(after_at.len());
        if len == 0 {
            break;
        }
        rest = after_at[len..].trim_start_matches(|c: char| c.is_whitespace() || c == ',' || c == ':');
    }
    let Some(after_open) = rest.strip_prefix('[') else {
        return (None, text.trim());
    };
    let Some(close) = after_open.find(']') else {
        return (None, text.trim());
    };
    let tag = after_open[..close].trim().to_ascii_lowercase();
    let kind = match tag.as_str() {
        "done" => Some(SwarmPostKind::Done),
        "blocked" => Some(SwarmPostKind::Blocked),
        "report" => Some(SwarmPostKind::Report),
        "error" => Some(SwarmPostKind::Error),
        "silent" => Some(SwarmPostKind::Silent),
        "stall" => Some(SwarmPostKind::Stall),
        _ => None,
    };
    match kind {
        Some(k) => (Some(k), after_open[close + 1..].trim()),
        None => (None, text.trim()),
    }
}

/// Parses a structured post kind from the leading `@mention [kind]` tag of `text`.
pub fn parse_post_kind(text: &str) -> Option<SwarmPostKind> {
    parse_post_header(text).0
}

fn should_validate_contract(contract: &crate::workflow::AgentReturnContract) -> bool {
    contract.format != crate::workflow::ReturnFormat::Freeform
        || !contract.required_fields.is_empty()
        || contract.max_chars.is_some()
}

// ---------------------------------------------------------------------------------------------
// Text the models see

pub const COORDINATOR_GUIDE: &str = "\
[ThoughtWorks swarm] This task coordinates a swarm. The user asked for it: split the work among \
a team of agents that run at the same time, each in its own task, and report back here. You \
have three tools from the `ThoughtWorksSwarm` MCP server for it: `swarm`, `post_message` and \
`read_board`.

How a swarm works:
- Every member is a separate agent session with a clean context. Everyone shares one \
append-only board. Every post has a number (#7); cite posts by number instead of copying them.
- `@name` in a post wakes that member, `@all` wakes everyone, `@tester` wakes `tester-1`, \
`tester-2`... A member that ends its turn waits for free until someone mentions it. You are \
woken the same way when a post mentions `@coordinator`, and when every member has stopped and \
there are posts you have not read.
- The user talks only to you, in this conversation, and watches the board and the members \
beside it. Pass what the user asks for on to the members it concerns.

Start it:
1. Look at the code first if you need to, briefly. Then split the task into pieces that do not \
touch the same files: one member per file, module, question or target. Two writers in one file \
is the failure to design out. Keep it lean: only as many members as there are pieces that can \
really move in parallel, at most 8 at a time. Add members when you need them; you can add more \
later, when results show what comes next.
2. Call `swarm{action:\"add\", title, members:[...]}`; `title` names the swarm on the first call \
(a few words the user will recognize). Each member has a role `name` (`api`, `docs`, `reviewer`; \
lowercase, never `agent-1`), `owns` (one line: what it owns), and a `brief`. The brief is \
everything the member knows: it has not seen this conversation. Say what it owns, what it must \
not touch, the facts it cannot find quickly, and what \"done\" means (the checks to run and the \
complete, self-contained verification summary to post—exact commands, pass/fail counts, failing \
test names and root causes). Members that change files get `workspace:\"own\"` (a worktree on its own \
branch, the default); members that only read and review get `workspace:\"shared\"` (your folder). \
For web research, writing or reasoning that needs no project files, use `workspace:\"scratch\"` even on a named remote machine. Members start right away.
3. Add one independent reviewer for every two to four authors. For code, check the commits and \
run tests. For research, check sources, dates and comparability. The reviewer sends problems \
back to the author by name; the author fixes them.
4. A member's `agent` and `model` default to yours, and it runs on this computer, or where there \
is room when this one is full (`machine` \"auto\"): this computer, or another machine the user turned on for swarms. When the user names an \
agent, a model or a machine for a piece (\"@codex\", \"on Sonnet\", \"@build-01\"), set `agent`, \
`model`, `effort` or `machine` on that member; `swarm{action:\"agents\"}` lists what you can use. A machine \
specified by the user must be respected. If starting there fails, report why and ask before changing machines. Each machine runs only so many members at once: the others wait for a free place and start by themselves.
5. Use swarm{action:\"track\",items:[...]} to record the assignments. Give each outcome a stable id, a thread (workstream), an owner, title and state. Keep the id on handoff. Read swarm status for attempt and reportSeq. Send the current attempt on every update. Reassign or cancel work if its owner left. Changing owner or reopening starts a new attempt. To retry with the same owner, set reassign:true with the current attempt. Tell the owner the id and attempt when you mention them. For blocked work, name the dependency in waitingOn if a member can unblock it; leave waitingOn empty when only the user or an external event can help. Tell the user in one or two lines who is doing what, then end your turn.

Keep it going:
- When you are woken, read what came in and judge it: accept it, send it back with what is \
wrong, or pass it on (`@reviewer check #12`). Mention only who must act next: every mention \
costs that member a turn.
- Check `swarm{action:\"status\"}` before assigning follow-up work or retrying a failed start. \
Give the next step to a suitable waiting member by name, respecting the user's choice of machine, \
agent and model. Leave working and queued members on their assignments. Reuse a member when its \
context helps the next step, or add one when a fresh context would serve it better. A helper reports to the member who added it.
- Keep your turns short: brief, judge evidence, and report to the user. Delegate implementation, \
research, integration and final checks. Do NOT re-run full test suites or long builds yourself in \
the coordinator turn to re-verify what a member already checked. If a wake-up post was truncated, \
call `read_board{seq: N}` to read the full post. Remember that a waiting/stopped member is asleep \
for free (not gone) and retains its full session context—mention `@name` to ask for missing details \
rather than re-running expensive tests yourself. If a member fails to start or its turn fails, check its \
status and the board error before deciding whether to retry. Report a blocker when it needs the user.
- For code changes, authors commit their work. After independent review, assign one member to \
integrate the approved commits, resolve or return conflicts, and run checks on the combined result. \
Name the target branch and checkout in the brief. Only a member in that checkout can land changes \
there. For integration in your checkout, explicitly brief a local shared member when the user allows it. \
For remote-only work, deliver the tested branch and commit and say where they are available.
- Review each current reportSeq via read_board. Accept with track using the same owner, current attempt and state done. For your own work include evidence in summary. To cancel use state done, current attempt, cancelled:true and the reason in summary. Resolve every item before posting `[done] <summary>` without mentions. \
Report the delivered result and checks (branch and commit for code, sources and dates for research). \
If blocked, tell the user what is still needed.";

const CONDUCTOR_COORDINATOR_ADDENDUM: &str = "\n\nConductor mode:\n\
- 你负责转交，成员之间不能直接 @. Members may only @mention their boss, @coordinator, or \
helpers they added (never peers or @all). Route every handoff (including reviews and fixes) \
through yourself.";

pub fn coordinator_guide(mode: SwarmMode) -> String {
    match mode {
        SwarmMode::Blackboard => COORDINATOR_GUIDE.to_owned(),
        SwarmMode::Conductor => format!("{COORDINATOR_GUIDE}{CONDUCTOR_COORDINATOR_ADDENDUM}"),
    }
}

const MEMBER_RULES: &str = "\
[ThoughtWorks swarm] You are \"{name}\", a member of the swarm \"{title}\". Several agents, each in \
its own session, share one append-only board through the `ThoughtWorksSwarm` MCP tools `post_message`, \
`read_board` and `swarm`. The coordinator hands out the work and talks to the user; you talk \
to the coordinator and to other members on the board. You report to {boss}. Members: {roster}.

Rules:
1. Do the work in your brief yourself. Stay within the files and areas it gives you; ask on \
the board before touching anything else.
2. When your part is finished, post `@{boss} [done] <summary>` (or `@{boss} [report] <summary>`) \
as a complete, self-contained summary with full evidence so the coordinator and reviewers do not \
need to re-run your checks: include verdict/status, files changed and commit hashes, exact test/build \
commands run with pass/fail counts, every failing test name with its concise error/root cause \
(distinguishing pre-existing vs new failures), and open risks; for research, include sources, dates \
and uncertainties. Check swarm status before starting. For each tracked assignment, save its id and attempt and pass both as workId and attempt to post_message with the report. If reassigned, never relabel old results with a new attempt. Only the coordinator accepts reports. {handoff} If you are stuck, post `@{boss} [blocked] <what you need>`.
3. {mention_rule} Cite earlier posts by number (#12) instead of repeating them.
4. Never stop to ask the user a question: ask on the board.
5. End every turn with a post. Then just end your turn: you wait for free and get a message \
when someone mentions you.
6. A part of your piece that can move on its own may go to a helper: `swarm{action:\"add\"}` \
with a brief, as the coordinator briefs you. Helpers report to you and you stay responsible for \
their work; remove them when they are done. Add one only when it saves real time.
{workspace}{contract}
Your brief is the message below.";

const OWN_WORKSPACE: &str = "7. You work in your own copy of the repository, on branch `{branch}`. It starts at \
the coordinator's last commit; changes nobody committed are not in it. Commit your work there and \
name the commits in your posts. Other members' branches are snapshotted as `swarm/heads/<branch>` \
(`git log swarm/heads/<branch>`), up to date each time you are woken.\n";

const REMOTE_WORKSPACE: &str = "7. You run on the machine {machine}, in a checkout of branch `{branch}` there. It \
starts at the last commit of whoever added you; changes nobody committed are not in it. Commit your work on \
`{branch}` and name the commits in your posts: commits come back to the others, files you did not commit do \
not. The other members' branches are copied there as `swarm/heads/<branch>` (`git log swarm/heads/agent/api`), \
up to date each time you are woken.\n";

const SHARED_WORKSPACE: &str = "7. You work in the coordinator's folder, which others may change too: read and run, \
but do not edit files there unless your brief says so. Other members' work is snapshotted as \
`swarm/heads/<branch>` (`git log swarm/heads/<branch>`, `git show <commit>`), up to date each \
time you are woken.\n";

fn member_preface(
    swarm: &AgentSwarm,
    name: &str,
    provider: &str,
    boss: &str,
    branch: Option<&str>,
    workspace: SwarmWorkspace,
    machine: Option<&str>,
) -> String {
    member_preface_in(swarm, name, provider, boss, branch, workspace, machine, None)
}

#[allow(clippy::too_many_arguments)]
fn member_preface_in(
    swarm: &AgentSwarm,
    name: &str,
    provider: &str,
    boss: &str,
    branch: Option<&str>,
    workspace: SwarmWorkspace,
    machine: Option<&str>,
    cross_window_project: Option<&str>,
) -> String {
    let roster = swarm.names().join(", ");
    let workspace = match (workspace, branch, machine, cross_window_project) {
        (SwarmWorkspace::Scratch, _, machine, _) => format!(
            "7. You run on {} in a private working folder without a project checkout. Post results on the board. Files in this folder stay on this machine.\n",
            machine.unwrap_or("this computer")
        ),
        (_, _, _, Some(project)) => format!(
            "7. You work in the \"{project}\" project window (a separate repository from the coordinator). Other repositories' Git branches are not synced here; exchange findings, diffs, and results on the board.\n"
        ),
        (_, Some(branch), Some(machine), None) => {
            REMOTE_WORKSPACE.replace("{branch}", branch).replace("{machine}", machine)
        }
        (SwarmWorkspace::Own, Some(branch), None, None) => OWN_WORKSPACE.replace("{branch}", branch),
        _ => SHARED_WORKSPACE.to_owned(),
    };
    let (handoff, mention_rule) = match swarm.mode {
        SwarmMode::Blackboard => (
            "If your brief names someone else to hand over to (a reviewer), mention them instead.".to_owned(),
            "@mention only the members who must act next: each mention costs them a turn.".to_owned(),
        ),
        SwarmMode::Conductor => (
            format!("Always report back to @{boss} rather than handing off directly to peer members."),
            format!(
                "Conductor mode: you may only @mention @{boss}, @coordinator, or helpers you added (never peers or @all). The coordinator routes handoffs between members."
            ),
        ),
    };
    let contract = swarm
        .policy
        .as_ref()
        .and_then(|p| p.effective_contract(Some(provider), None))
        .map(|c| c.render_prompt_instructions())
        .filter(|s| !s.is_empty())
        .map(|s| format!("\n{s}\n"))
        .unwrap_or_default();
    MEMBER_RULES
        .replace("{name}", name)
        .replace("{boss}", boss)
        .replace("{title}", &swarm.title)
        .replace("{roster}", &roster)
        .replace("{handoff}", &handoff)
        .replace("{mention_rule}", &mention_rule)
        .replace("{workspace}", &workspace)
        .replace("{contract}", &contract)
}

/// Prefix of every message the swarm sends a member; the conversation shows these as notices.
pub const NOTICE_PREFIX: &str = "[Swarm] ";

fn quote(posts: &[&SwarmPost]) -> String {
    let mut out = String::new();
    for post in posts {
        let text: String = post.text.chars().take(WAKE_POST_CHARS).collect();
        let cut = if text.len() < post.text.len() {
            format!(" …(call read_board{{seq: {}}} for the full post)", post.seq)
        } else {
            String::new()
        };
        out.push_str(&format!("\n#{} {}: {}{}\n", post.seq, post.author, text, cut));
    }
    out
}

fn format_full_post(post: &SwarmPost) -> String {
    format!("\n#{} {}: {}\n", post.seq, post.author, post.text)
}

fn format_board_posts(posts: &[&SwarmPost]) -> String {
    let mut out = String::new();
    let mut used = 0usize;
    for post in posts {
        let post_chars = post.text.chars().count();
        let remaining = READ_BOARD_BUDGET_CHARS.saturating_sub(used);
        if post_chars <= remaining || out.is_empty() {
            out.push_str(&format!("\n#{} {}: {}\n", post.seq, post.author, post.text));
            used = used.saturating_add(post_chars);
        } else {
            let cap = remaining.max(WAKE_POST_CHARS);
            let text: String = post.text.chars().take(cap).collect();
            let cut = if text.len() < post.text.len() {
                format!(" …(call read_board{{seq: {}}} for the full post)", post.seq)
            } else {
                String::new()
            };
            out.push_str(&format!("\n#{} {}: {}{}\n", post.seq, post.author, text, cut));
            used = used.saturating_add(text.chars().count());
        }
    }
    out
}

fn wake_text(posts: &[&SwarmPost], more: bool) -> String {
    let more = if more { "\nThere are more posts: call read_board." } else { "" };
    format!(
        "{NOTICE_PREFIX}New posts for you:\n{}{more}\nAct on what concerns you, post your reply with post_message, then end your turn.",
        quote(posts)
    )
}

fn idle_text(posts: &[&SwarmPost], more: bool) -> String {
    let more = if more { "\nThere are more posts: call read_board." } else { "" };
    format!(
        "{NOTICE_PREFIX}Every member has stopped and nobody will post. Posts you have not read:\n{}{more}\nHand out the next step by name, or finish.",
        quote(posts)
    )
}

const STALL_NOTICE: &str = "@coordinator [stall]";

/// One reminder per tracked-work revision, including across restarts. Ordinary replies do not rearm it.
fn stall_notice(posts: &[SwarmPost]) -> Option<String> {
    let revision = posts
        .iter()
        .rev()
        .find(|p| !p.work_items.is_empty() || (is_system_author(&p.author) && p.text.starts_with(STALL_NOTICE)))?;
    if revision.work_items.is_empty() {
        return None;
    }
    let open = latest_work(posts)
        .values()
        .filter(|item| match item.state {
            SwarmWorkState::Done => false,
            SwarmWorkState::Blocked => item.waiting_on.is_some(),
            _ => true,
        })
        .count();
    (open > 0).then(|| format!(
        "{STALL_NOTICE} Everyone is idle. Outstanding assignments: {open}. Last work update: #{}. Check swarm status, give the next step to its owner, or report what you need from the user.",
        revision.seq
    ))
}

// ---------------------------------------------------------------------------------------------
// Storage

/// One swarm in memory, written through to its folder.
pub(crate) struct Run {
    pub(crate) swarm: AgentSwarm,
    pub(crate) posts: Vec<SwarmPost>,
    assignments: Assignments,
    handoffs: Handoffs,
    /// Per member: what the scheduler saw last.
    seen: HashMap<String, Seen>,
    /// Ticks in a row with nobody busy.
    idle_ticks: u32,
}

#[derive(Clone, Default)]
struct Seen {
    delivery: delivery::Delivery,
    busy: bool,
    /// Board head when its current or last turn started.
    head_at_start: u32,
    /// The turn was started by an `@all` post only.
    broadcast: bool,
    /// The failure that was already reported.
    reported_error_ms: f64,
}

pub(crate) struct Swarms {
    dir: PathBuf,
    damaged_boards: HashSet<String>,
    pub(crate) runs: Mutex<HashMap<String, Run>>,
    kick: tokio::sync::Notify,
    memory_write: tokio::sync::Mutex<()>,
    started: std::sync::atomic::AtomicBool,
}

impl Swarms {
    pub(crate) fn load(dir: PathBuf) -> Self {
        let mut runs = HashMap::new();
        let mut damaged_boards = HashSet::new();
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            let state_path = path.join("state.json");
            let Ok(bytes) = std::fs::read(&state_path) else { continue };
            let mut swarm: AgentSwarm = match serde_json::from_slice(&bytes) {
                Ok(s) => s,
                Err(e) => {
                    tracing::warn!("skipping swarm {}: {e}", path.display());
                    continue;
                }
            };
            let board_path = path.join("board.jsonl");
            let mut entries = Vec::new();
            match std::fs::read(&board_path) {
                Ok(bytes) => {
                    for line in bytes.split(|b| *b == b'\n').filter(|line| !line.trim_ascii().is_empty()) {
                        match serde_json::from_slice::<BoardEntry<SwarmPost>>(line) {
                            Ok(entry) => entries.push(entry),
                            Err(e) => {
                                tracing::warn!("invalid swarm {} board entry: {e}", swarm.id);
                                damaged_boards.insert(swarm.id.clone());
                            }
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound && swarm.head == 0 => {}
                Err(e) => {
                    tracing::warn!("reading swarm {} board: {e}", swarm.id);
                    damaged_boards.insert(swarm.id.clone());
                }
            }
            // A crash may leave state.json behind the board. Only replay the missing tail:
            // older posts must not undo an explicit stop or a later resume.
            let saved_head = swarm.head;
            for entry in &entries {
                let post = &entry.post;
                if post.seq > saved_head
                    && swarm.state != SwarmState::Stopped
                    && let Some(next) = post.state_transition()
                {
                    swarm.state = next;
                }
                if post.seq > saved_head
                    && let Some(Change::Handoff { mode, .. }) = &entry.assignment
                {
                    swarm.mode = *mode;
                }
                swarm.head = swarm.head.max(post.seq);
            }
            if swarm.version < SWARM_SCHEMA_VERSION && !damaged_boards.contains(&swarm.id) {
                swarm.version = SWARM_SCHEMA_VERSION;
                for BoardEntry { post, .. } in &mut entries {
                    if post.author == LEGACY_SYSTEM_AUTHOR {
                        post.author = SYSTEM_AUTHOR.to_owned();
                    }
                    if post.kind.is_none() && post.work_items.is_empty() {
                        post.kind = parse_post_kind(&post.text);
                    }
                }
                if !entries.is_empty() {
                    let mut board_bytes = Vec::new();
                    let mut ok = true;
                    for entry in &entries {
                        match serde_json::to_vec(entry) {
                            Ok(line) => {
                                board_bytes.extend_from_slice(&line);
                                board_bytes.push(b'\n');
                            }
                            Err(e) => {
                                tracing::warn!("migrating swarm {} board: {e}", swarm.id);
                                ok = false;
                                break;
                            }
                        }
                    }
                    if ok && let Err(e) = ide_vfs::write_atomic(&board_path, &board_bytes) {
                        tracing::warn!("rewriting migrated swarm {} board: {e}", swarm.id);
                    }
                }
                match serde_json::to_vec_pretty(&swarm) {
                    Ok(state_bytes) => {
                        if let Err(e) = ide_vfs::write_atomic(&state_path, &state_bytes) {
                            tracing::warn!("rewriting migrated swarm {} state: {e}", swarm.id);
                        }
                    }
                    Err(e) => tracing::warn!("serializing migrated swarm {} state: {e}", swarm.id),
                }
            }
            let mut assignments = Assignments::new();
            let mut handoffs = Handoffs::new();
            let posts = entries
                .into_iter()
                .map(|entry| {
                    routing::remember(&mut handoffs, entry.assignment.as_ref());
                    assignments::apply(&mut assignments, &entry.post, entry.assignment.as_ref());
                    entry.post
                })
                .collect();
            runs.insert(
                swarm.id.clone(),
                Run { swarm, posts, assignments, handoffs, seen: HashMap::new(), idle_ticks: 0 },
            );
        }
        Self {
            dir,
            damaged_boards,
            runs: Mutex::new(runs),
            kick: tokio::sync::Notify::new(),
            memory_write: tokio::sync::Mutex::new(()),
            started: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn folder(&self, id: &str) -> PathBuf {
        self.dir.join(id)
    }

    fn write_state(&self, swarm: &AgentSwarm) -> IdeResult<()> {
        let dir = self.folder(&swarm.id);
        std::fs::create_dir_all(&dir)?;
        let bytes = serde_json::to_vec_pretty(swarm).map_err(|e| IdeError::internal(e.to_string()))?;
        ide_vfs::write_atomic(&dir.join("state.json"), &bytes)?;
        Ok(())
    }

    fn save_state(&self, swarm: &AgentSwarm) {
        if let Err(e) = self.write_state(swarm) {
            tracing::warn!("saving swarm {}: {e}", swarm.id);
        }
    }

    fn append_post(&self, id: &str, entry: &BoardEntry<&SwarmPost>) -> IdeResult<()> {
        let path = self.folder(id).join("board.jsonl");
        let damaged = || {
            IdeError::invalid(format!(
                "Cannot safely append to {}. Back up and repair or restore the board, then reload the project.",
                path.display()
            ))
        };
        if self.damaged_boards.contains(id) {
            return Err(damaged());
        }
        std::fs::create_dir_all(self.folder(id))?;
        let mut file = std::fs::OpenOptions::new().create(true).read(true).append(true).open(&path)?;
        let mut line = serde_json::to_vec(entry).map_err(std::io::Error::other)?;
        // A failed write during this session can also leave a partial final line.
        if file.metadata()?.len() > 0 {
            file.seek(SeekFrom::End(-1))?;
            let mut last = [0];
            file.read_exact(&mut last)?;
            if last[0] != b'\n' {
                let bytes = std::fs::read(&path)?;
                let tail = bytes.rsplit(|b| *b == b'\n').next().unwrap_or_default();
                let previous = serde_json::from_slice::<BoardEntry<SwarmPost>>(tail).map_err(|_| damaged())?;
                if previous.post.seq >= entry.post.seq {
                    return Err(damaged());
                }
                line.insert(0, b'\n');
            }
        }
        line.push(b'\n');
        file.write_all(&line)?;
        Ok(())
    }
}

impl SwarmPost {
    fn state_transition(&self) -> Option<SwarmState> {
        if self.work_items.is_empty()
            && self.author == COORDINATOR
            && self.mentions.is_empty()
            && self.text.starts_with("[done]")
        {
            Some(SwarmState::Done)
        } else if self.work_items.iter().any(|item| item.state != SwarmWorkState::Done) {
            Some(SwarmState::Running)
        } else {
            None
        }
    }
}

impl Run {
    fn prepare_post(&self, author: &str, text: &str, work_items: Vec<SwarmWorkItem>) -> SwarmPost {
        let text: String = text.trim().chars().take(MAX_POST_CHARS).collect();
        let mentions = if work_items.is_empty() { mentions(&text) } else { Vec::new() };
        let kind = if work_items.is_empty() { parse_post_kind(&text) } else { None };
        SwarmPost {
            seq: self.swarm.head + 1,
            author: author.to_owned(),
            text,
            time_ms: crate::now_ms(),
            mentions,
            work_items,
            kind,
            validation: None,
        }
    }
}

/// A member's task as the scheduler sees it.
#[derive(Clone)]
struct TaskView {
    status: AgentStatus,
    busy: bool,
    error: Option<String>,
    updated_ms: f64,
    branch: Option<String>,
    last_agent_reply: Option<String>,
}

enum Action {
    Wake(delivery::Wake),
    Post {
        author: String,
        text: String,
    },
    /// A member elsewhere ended its turn: its commits come here.
    Pull,
}

impl AgentManager {
    /// Starts the scheduler that wakes members. Call once, after the manager is shared.
    pub fn start_swarms(self: &Arc<Self>) {
        self.shared.swarm_mcp.attach(self);
        if self.swarms.started.swap(true, std::sync::atomic::Ordering::AcqRel) {
            return;
        }
        // A slow remote Git sync in the delivery loop must not delay a hard PDCA limit.
        let observer = Arc::downgrade(self);
        self.shared.runtime.spawn(async move {
            loop {
                tokio::time::sleep(TICK).await;
                let Some(manager) = observer.upgrade() else { return };
                let ids: Vec<_> = manager
                    .swarms
                    .runs
                    .lock()
                    .values()
                    .filter(|r| r.swarm.enabled_pdca().is_some_and(SwarmPdcaState::active))
                    .map(|r| r.swarm.id.clone())
                    .collect();
                for id in ids {
                    manager.observe_pdca(&id);
                }
            }
        });
        let weak = Arc::downgrade(self);
        self.shared.runtime.spawn(async move {
            loop {
                let Some(manager) = weak.upgrade() else { return };
                let active = manager
                    .swarms
                    .runs
                    .lock()
                    .values()
                    .any(|r| r.swarm.workers().next().is_some() || r.swarm.pdca.is_some());
                if active {
                    manager.swarm_tick().await;
                }
                // A post wakes the loop early. Holding the manager for one tick only delays its drop.
                let _ = tokio::time::timeout(TICK, manager.swarms.kick.notified()).await;
            }
        });
    }

    fn task_view(&self, id: &str) -> Option<TaskView> {
        let task = self.tasks.read().get(id).cloned()?;
        let s = task.state.lock();
        let entries = &s.history.conversation.main.entries;
        let last_user_idx =
            entries.iter().rposition(|e| matches!(e, crate::AgentEntry::User { .. })).map(|i| i + 1).unwrap_or(0);
        let last_agent_reply = entries[last_user_idx..].iter().rev().find_map(|e| match e {
            crate::AgentEntry::Agent { text, .. } if !text.trim().is_empty() => {
                let trimmed = text.trim();
                let excerpt: String = trimmed.chars().take(SILENT_FALLBACK_CHARS).collect();
                if excerpt.len() < trimmed.len() { Some(format!("{excerpt} …(truncated)")) } else { Some(excerpt) }
            }
            _ => None,
        });
        Some(TaskView {
            status: s.task.status,
            busy: s.busy
                || matches!(s.task.status, AgentStatus::Starting | AgentStatus::Running | AgentStatus::NeedsInput),
            error: s.task.error.clone(),
            updated_ms: s.task.updated_ms,
            branch: s.task.branch.clone(),
            last_agent_reply,
        })
    }

    /// Whether this manager owns swarm `id`.
    pub fn has_swarm(&self, id: &str) -> bool {
        self.swarms.runs.lock().contains_key(id)
    }

    /// If `task_id` belongs to a cross-window member of a swarm owned by this manager, returns its window label.
    pub fn swarm_member_window_for_task(&self, task_id: &str) -> Option<String> {
        self.swarms.runs.lock().values().find_map(|r| {
            r.swarm.members.iter().find(|m| m.task.as_deref() == Some(task_id)).and_then(|m| m.window.clone())
        })
    }

    pub(crate) fn task_swarm_seat(&self, task_id: &str) -> IdeResult<AgentTaskSwarm> {
        self.task(task_id)?
            .state
            .lock()
            .task
            .swarm
            .as_deref()
            .cloned()
            .ok_or_else(|| IdeError::invalid("this task is not in a swarm"))
    }

    fn attached_dispatcher(&self) -> Option<(String, Arc<crate::AgentDispatcher>)> {
        self.shared.dispatcher.read().clone()
    }

    pub(crate) fn swarm_home(&self, swarm_id: &str) -> Option<Arc<AgentManager>> {
        self.attached_dispatcher().and_then(|(_, dispatcher)| dispatcher.swarm_home(swarm_id))
    }

    fn is_local_window(&self, window: Option<&str>) -> bool {
        match window {
            None => true,
            Some(win_label) => self.attached_dispatcher().is_some_and(|(current, _)| current == win_label),
        }
    }

    fn resolve_member_window(&self, requested: Option<&str>) -> IdeResult<Option<crate::dispatcher::ResolvedWindow>> {
        let Some(sel) = requested.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        let Some((current_window, dispatcher)) = self.attached_dispatcher() else {
            return Err(IdeError::unavailable("cross-window swarm members require the multi-window dispatcher"));
        };
        let win = dispatcher.resolve_window(Some(sel), Some(&current_window))?;
        win.require_trust()?;
        if win.light {
            return Err(IdeError::invalid(format!(
                "Window `{}` ({}) is a LightEdit window without a full project.",
                win.window, win.project_name
            )));
        }
        if win.window == current_window {
            return Ok(None);
        }
        Ok(Some(win))
    }

    fn resolve_live_member_window(&self, win_label: &str) -> IdeResult<crate::dispatcher::ResolvedWindow> {
        let (_, dispatcher) = self
            .attached_dispatcher()
            .ok_or_else(|| IdeError::unavailable("cross-window swarm members require the multi-window dispatcher"))?;
        dispatcher.resolve_window(Some(win_label), None)
    }

    fn member_manager(&self, window: Option<&str>) -> Option<Arc<AgentManager>> {
        let win_label = window?;
        let (current, dispatcher) = self.attached_dispatcher()?;
        if win_label == current {
            return None;
        }
        dispatcher.resolve_window(Some(win_label), None).ok().map(|w| w.manager)
    }

    fn member_task_handle(&self, task_id: &str, window: Option<&str>) -> Option<Arc<crate::Task>> {
        if self.is_local_window(window) {
            self.task(task_id).ok()
        } else {
            self.member_manager(window).and_then(|mgr| mgr.task(task_id).ok())
        }
    }

    fn member_task_view(&self, task_id: &str, window: Option<&str>) -> Option<TaskView> {
        if self.is_local_window(window) {
            self.task_view(task_id)
        } else {
            self.member_manager(window).and_then(|mgr| mgr.task_view(task_id))
        }
    }

    async fn member_prompt(&self, task_id: &str, window: Option<&str>, prompt: AgentPrompt) -> IdeResult<()> {
        if self.is_local_window(window) {
            self.prompt(task_id, prompt, false).await
        } else {
            let win_label = window.unwrap_or_default();
            let win = self.resolve_live_member_window(win_label)?;
            win.require_trust()?;
            win.manager.prompt(task_id, prompt, false).await
        }
    }

    fn member_cancel(&self, task_id: &str, window: Option<&str>) -> IdeResult<()> {
        if self.is_local_window(window) {
            self.cancel(task_id, None)
        } else {
            let win_label = window.unwrap_or_default();
            let win = self.resolve_live_member_window(win_label)?;
            win.manager.cancel(task_id, None)
        }
    }

    fn emit_swarm(&self, swarm: &AgentSwarm) {
        self.shared.emit(crate::AgentEvent::Swarm { swarm: Box::new(swarm.clone()) });
    }

    /// Appends a post and tells the views. Returns its number.
    fn post_locked(&self, run: &mut Run, author: &str, text: &str) -> u32 {
        let post = run.prepare_post(author, text, Vec::new());
        // Preserve best-effort delivery for system notices.
        if let Err(e) = self.swarms.append_post(&run.swarm.id, &BoardEntry { post: &post, assignment: None }) {
            tracing::warn!("writing swarm {}'s board: {e}", run.swarm.id);
        }
        self.publish_post(run, post)
    }

    fn record_post(&self, run: &mut Run, post: SwarmPost, assignment: Option<Change>) -> IdeResult<u32> {
        let next = post.state_transition();
        if next == Some(SwarmState::Done) {
            run.check_finish()?;
        }
        let entry = BoardEntry { post: &post, assignment };
        self.swarms.append_post(&run.swarm.id, &entry)?;
        assignments::apply(&mut run.assignments, &post, entry.assignment.as_ref());
        if let Some(next) = next {
            run.swarm.state = next;
        }
        Ok(self.publish_post(run, post))
    }

    fn publish_post(&self, run: &mut Run, post: SwarmPost) -> u32 {
        let seq = post.seq;
        run.swarm.head = seq;
        run.idle_ticks = 0;
        let until = run.swarm.member(&post.author).and_then(|m| run.pending(m)).map_or(seq, |p| p.seq);
        if let Some(member) = run.swarm.member_mut(&post.author) {
            member.post_seq = seq;
            // A reply to earlier work must not consume a mention that arrived mid-turn.
            if post.work_items.is_empty() {
                member.read_seq = member.read_seq.max(until - 1);
            }
        }
        self.swarms.save_state(&run.swarm);
        self.shared.emit(crate::AgentEvent::SwarmPost { swarm: run.swarm.id.clone(), post: post.clone() });
        self.emit_swarm(&run.swarm);
        run.posts.push(post);
        self.swarms.kick.notify_one();
        seq
    }

    /// One pass of the scheduler: report failed and silent turns, wake whoever a post calls on,
    /// and wake the coordinator when the swarm has gone quiet.
    pub(crate) async fn swarm_tick(&self) {
        let ids: Vec<String> = self.swarms.runs.lock().keys().cloned().collect();
        for id in ids {
            self.observe_pdca(&id);
            self.recover_pdca(&id).await;
            self.start_queued(&id).await;
            let actions = self.swarm_step(&id);
            // Whoever is woken reads the work of members elsewhere here.
            if actions.iter().any(|a| matches!(a, Action::Wake(_) | Action::Pull)) {
                self.pull_members(&id).await;
            }
            for action in actions {
                match action {
                    Action::Pull => {}
                    Action::Wake(wake) => wake.deliver(self, &id).await,
                    Action::Post { author, text } => {
                        let mut runs = self.swarms.runs.lock();
                        if let Some(run) = runs.get_mut(&id) {
                            self.post_locked(run, &author, &text);
                        }
                    }
                }
            }
        }
    }

    /// Syncs the swarm's branches to member task `task` before waking it: remote members receive
    /// bundles over SSH; local `Own`/`Shared` members get `refs/swarm/heads/<branch>` snapshots
    /// for every member branch sharing the coordinator's Git repository.
    async fn push_to_member(&self, id: &str, task: &str, window: Option<&str>) {
        let Some(handle) = self.member_task_handle(task, window) else { return };
        let (remote, branch, cwd) = {
            let s = handle.state.lock();
            (s.task.remote.clone(), s.task.branch.clone(), s.task.cwd.0.clone())
        };
        if let Some(remote) = remote {
            let Some(machines) = self.machines() else { return };
            if branch.is_none() {
                return;
            }
            let branches = self.swarm_branches_same_repo(id).await;
            if let Err(e) = machines.push(&remote.machine, &cwd, branches).await {
                tracing::warn!("swarm: copying the branches to {}: {e}", remote.label);
            }
        } else {
            self.sync_local_swarm_refs(id, task, window).await;
        }
    }

    async fn sync_local_swarm_refs(&self, id: &str, target_task: &str, window: Option<&str>) {
        let target_ws = {
            let runs = self.swarms.runs.lock();
            let Some(run) = runs.get(id) else { return };
            run.swarm.members.iter().find(|m| !m.removed && m.task.as_deref() == Some(target_task)).map(|m| m.workspace)
        };
        let Some(ws) = target_ws else { return };
        let Some(handle) = self.member_task_handle(target_task, window) else { return };
        let (is_remote, target_cwd) = {
            let s = handle.state.lock();
            (s.task.remote.is_some(), s.task.cwd.0.clone())
        };
        if is_remote {
            return;
        }
        self.sync_local_swarm_refs_for_workspace(id, ws, &target_cwd).await;
    }

    async fn sync_local_swarm_refs_for_workspace(&self, id: &str, workspace: SwarmWorkspace, target_cwd: &Path) {
        if !crate::git_enabled(&self.shared) || !matches!(workspace, SwarmWorkspace::Own | SwarmWorkspace::Shared) {
            return;
        }
        let Some((coord_cwd, coord_common, branches)) = self.same_repo_branches(id).await else { return };
        if branches.is_empty() {
            return;
        }
        if git_common_dir(target_cwd).await.as_deref() != Some(coord_common.as_path()) {
            return;
        }
        let mut stdin = String::new();
        for branch in &branches {
            let spec = format!("refs/heads/{branch}^{{commit}}");
            let Ok(out) = run_git_with_input(&coord_cwd, &["rev-parse", "--verify", "--quiet", &spec], None).await
            else {
                continue;
            };
            let sha = String::from_utf8_lossy(&out).trim().to_owned();
            if !sha.is_empty() {
                stdin.push_str(&format!("update refs/swarm/heads/{branch} {sha}\n"));
            }
        }
        if stdin.is_empty() {
            return;
        }
        if let Err(e) = run_git_with_input(&coord_cwd, &["update-ref", "--stdin"], Some(stdin.as_bytes())).await {
            tracing::warn!("swarm: updating local snapshot refs for {id}: {e}");
        }
    }

    async fn same_repo_branches(&self, id: &str) -> Option<(PathBuf, PathBuf, Vec<String>)> {
        let (coordinator_id, tasks) = {
            let runs = self.swarms.runs.lock();
            let run = runs.get(id)?;
            let tasks: Vec<(String, Option<String>)> = run
                .swarm
                .members
                .iter()
                .filter(|m| !m.removed)
                .filter_map(|m| Some((m.task.clone()?, m.window.clone())))
                .collect();
            (run.swarm.coordinator.clone(), tasks)
        };
        let coord_cwd = self.task(&coordinator_id).ok()?.state.lock().task.cwd.0.clone();
        let coord_common = git_common_dir(&coord_cwd).await?;
        let mut branches = Vec::new();
        for (task, window) in tasks {
            let Some(handle) = self.member_task_handle(&task, window.as_deref()) else { continue };
            let (cwd, branch) = {
                let s = handle.state.lock();
                (s.task.cwd.0.clone(), s.task.branch.clone().or_else(|| s.task.base.clone()))
            };
            let Some(branch) = branch else { continue };
            if branches.contains(&branch) {
                continue;
            }
            if git_common_dir(&cwd).await.as_deref() == Some(coord_common.as_path()) {
                branches.push(branch);
            }
        }
        Some((coord_cwd, coord_common, branches))
    }

    async fn swarm_branches_same_repo(&self, id: &str) -> Vec<String> {
        match self.same_repo_branches(id).await {
            Some((_, _, branches)) => branches,
            None => self.swarm_branches(id),
        }
    }

    fn swarm_step(&self, id: &str) -> Vec<Action> {
        let mut busy_at = self.busy_by_machine();
        let settings = self.swarm_settings();
        let parallel = |machine: &Option<String>| {
            settings.machine(machine.as_deref().unwrap_or(SWARM_LOCAL_MACHINE)).parallel.max(1) as usize
        };
        let members: Vec<(String, Option<String>, Option<String>)> = {
            let runs = self.swarms.runs.lock();
            let Some(run) = runs.get(id) else { return Vec::new() };
            run.swarm
                .members
                .iter()
                .filter(|m| !m.removed)
                .map(|m| (m.name.clone(), m.task.clone(), m.window.clone()))
                .collect()
        };
        let mut views: HashMap<String, TaskView> = members
            .iter()
            .filter_map(|(name, task, window)| {
                Some((name.clone(), self.member_task_view(task.as_deref()?, window.as_deref())?))
            })
            .collect();
        let mut runs = self.swarms.runs.lock();
        let Some(run) = runs.get_mut(id) else { return Vec::new() };
        views.retain(|name, _| run.swarm.member(name).is_some_and(|m| !m.removed));
        let mut actions = Vec::new();

        // Turns that ended since the last pass.
        for (name, view) in &views {
            let seen = run.seen.entry(name.clone()).or_default();
            if seen.delivery.in_flight() {
                continue;
            }
            if seen.busy && !view.busy {
                seen.busy = false;
                let member = run.swarm.member(name).cloned();
                if member.as_ref().is_some_and(|m| m.machine.is_some()) {
                    actions.push(Action::Pull);
                }
                let boss = member.as_ref().map_or(COORDINATOR.to_owned(), |m| m.boss().to_owned());
                let failed = matches!(view.status, AgentStatus::Failed | AgentStatus::Limited);
                if failed && view.updated_ms > seen.reported_error_ms {
                    seen.reported_error_ms = view.updated_ms;
                    if name != COORDINATOR {
                        let why = match view.status {
                            AgentStatus::Limited => "its agent reached its usage limit".to_owned(),
                            _ => view.error.clone().unwrap_or_else(|| "the agent stopped with an error".into()),
                        };
                        actions.push(Action::Post {
                            author: SYSTEM_AUTHOR.into(),
                            text: format!("@{boss} [error] {name}'s turn failed: {why}"),
                        });
                    }
                } else if name != COORDINATOR
                    && !seen.broadcast
                    && member.is_some_and(|m| m.post_seq <= seen.head_at_start)
                    && view.status == AgentStatus::Ready
                {
                    let text = match view.last_agent_reply.as_deref() {
                        Some(reply) => format!(
                            "@{boss} [silent] {name} ended its turn without calling post_message. Last output:\n{reply}"
                        ),
                        None => format!("@{boss} [silent] {name} ended its turn without posting."),
                    };
                    actions.push(Action::Post { author: SYSTEM_AUTHOR.into(), text });
                }
            } else if !seen.busy && view.busy {
                // A turn the user started in the member's own conversation.
                seen.busy = true;
                seen.head_at_start = run.swarm.head;
                seen.broadcast = true;
            }
        }
        if actions.iter().any(|a| matches!(a, Action::Post { .. })) {
            // Post the reports first; the next pass wakes whoever they call on.
            return actions;
        }
        if run.swarm.state != SwarmState::Running {
            return actions;
        }

        // Members a post calls on.
        let head = run.swarm.head;
        let mut waiting_to_wake = false;
        let names: Vec<String> = run.swarm.members.iter().filter(|m| !m.removed).map(|m| m.name.clone()).collect();
        for name in &names {
            if name != COORDINATOR && run.swarm.pdca_dispatch().is_err() {
                continue;
            }
            let Some(view) = views.get(name) else { continue };
            if view.busy || matches!(view.status, AgentStatus::Limited | AgentStatus::Archived) {
                continue;
            }
            let member = run.swarm.member(name).cloned().expect("listed member");
            if run.pending(&member).is_none() {
                continue;
            }
            // A pending retry keeps the swarm active without occupying a machine slot.
            if run.seen.get(name).is_some_and(|s| s.delivery.backing_off(&member)) {
                waiting_to_wake = true;
                continue;
            }
            // Its machine is full: it is woken when a place there frees up.
            let busy = busy_at.entry(member.machine.clone()).or_insert(0);
            if name != COORDINATOR && *busy >= parallel(&member.machine) {
                waiting_to_wake = true;
                continue;
            }
            let unread: Vec<&SwarmPost> =
                run.posts.iter().filter(|p| p.seq > member.read_seq && run.routed(p, &member)).collect();
            let seen = run.seen.entry(name.clone()).or_default();
            if let Some(wake) = seen.delivery.reserve(&member, run.swarm.mode, head, &unread, delivery::Kind::Mention) {
                if name != COORDINATOR {
                    *busy += 1;
                }
                actions.push(Action::Wake(wake));
            }
        }

        // Nobody is working and nobody will post: the coordinator decides what comes next.
        let anyone_busy = run.seen.values().any(|s| s.busy || s.delivery.in_flight())
            || views.values().any(|v| v.busy)
            || waiting_to_wake
            || run.swarm.workers().any(|m| m.task.is_none());
        if anyone_busy || !actions.is_empty() {
            run.idle_ticks = 0;
        } else if run.swarm.state == SwarmState::Running && run.swarm.workers().next().is_some() {
            run.idle_ticks = run.idle_ticks.saturating_add(1);
            let coordinator = run.swarm.member(COORDINATOR).cloned();
            if let Some(c) = coordinator
                && run.idle_ticks == 2
                && views.get(COORDINATOR).is_some_and(|v| v.status == AgentStatus::Ready)
                && run.pending(&c).is_none()
            {
                let mut posts = run.posts.iter().filter(|p| p.seq > c.read_seq && p.author != COORDINATOR);
                let mut unread: Vec<_> = posts.by_ref().take(READ_LIMIT).collect();
                // Keep the real retry target even when only the first page fits in the prompt.
                if let Some(last) = posts.next_back() {
                    unread.push(last);
                }
                if unread.last().is_some_and(|p| p.seq > c.woken_seq) {
                    let seen = run.seen.entry(COORDINATOR.into()).or_default();
                    if let Some(wake) = seen.delivery.reserve(&c, run.swarm.mode, head, &unread, delivery::Kind::Idle) {
                        actions.push(Action::Wake(wake));
                    }
                    run.idle_ticks = 0;
                } else if let Some(notice) = stall_notice(&run.posts) {
                    self.post_locked(run, SYSTEM_AUTHOR, &notice);
                }
            }
        }
        actions
    }

    // -----------------------------------------------------------------------------------------
    // Creating a swarm and its members

    pub(crate) async fn create_swarm_coordinator(&self, mut req: NewAgentTask) -> IdeResult<AgentTask> {
        req.swarm = false;
        if !self.swarm_available() {
            return Err(IdeError::unavailable("Swarm is unavailable for this project"));
        }
        let id = uuid::Uuid::new_v4().simple().to_string();
        let title = crate::title_of(&req.prompt);
        let mode = req.swarm_mode.unwrap_or_else(|| self.swarm_settings().default_mode);
        let policy = req.dispatch_policy.as_ref().map(|p| p.normalized()).filter(|p| !p.is_empty());
        let swarm = AgentSwarm {
            version: SWARM_SCHEMA_VERSION,
            id: id.clone(),
            title: title.clone(),
            coordinator: String::new(),
            project_root: req.project_root.clone(),
            state: SwarmState::Running,
            mode,
            policy,
            pdca: pdca_runtime::configured(None, req.swarm_pdca.take())?,
            created_ms: crate::now_ms(),
            head: 0,
            members: vec![SwarmMember {
                name: COORDINATOR.into(),
                task: None,
                provider: req.provider.clone(),
                model: None,
                effort: None,
                workspace: SwarmWorkspace::Shared,
                owns: String::new(),
                brief_seq: None,
                read_seq: 0,
                woken_seq: 0,
                post_seq: 0,
                removed: false,
                parent: None,
                want: None,
                machine: None,
                machine_label: None,
                queued: false,
                window: None,
                project_name: None,
            }],
        };
        let preface = swarm.guide();
        self.swarms.runs.lock().insert(
            id.clone(),
            Run {
                swarm,
                posts: Vec::new(),
                assignments: Assignments::new(),
                handoffs: Handoffs::new(),
                seen: HashMap::new(),
                idle_ticks: 0,
            },
        );
        let seat = Seat {
            workspace: SwarmWorkspace::Shared,
            meta: AgentTaskSwarm { swarm_id: id.clone(), member: COORDINATOR.into() },
            preface,
            machine: None,
        };
        let task = match self.create_with_meta(req, None, None, Some(seat)).await {
            Ok(task) => task,
            Err(e) => {
                self.swarms.runs.lock().remove(&id);
                return Err(e);
            }
        };
        let mut runs = self.swarms.runs.lock();
        if let Some(run) = runs.get_mut(&id) {
            run.swarm.coordinator = task.id.clone();
            if let Some(c) = run.swarm.member_mut(COORDINATOR) {
                c.task = Some(task.id.clone());
                c.model = task.model.clone();
            }
            self.swarms.save_state(&run.swarm);
            self.emit_swarm(&run.swarm);
        }
        Ok(task)
    }

    pub(crate) fn sync_swarm_policy(&self, id: &str, policy: Option<crate::workflow::ThoughtDispatchPolicy>) {
        let cleaned = policy.map(|p| p.normalized()).filter(|p| !p.is_empty());
        let mut runs = self.swarms.runs.lock();
        if let Some(run) = runs.get_mut(id)
            && run.swarm.policy != cleaned
        {
            run.swarm.policy = cleaned;
            self.swarms.save_state(&run.swarm);
            self.emit_swarm(&run.swarm);
        }
    }

    /// Enables Swarm coordinator mode on an existing task, updates its coordination mode, or
    /// disables an empty coordinator swarm before any workers have been added.
    pub fn set_task_swarm(
        &self,
        task_id: &str,
        enabled: bool,
        mode: Option<SwarmMode>,
        pdca: Option<SwarmPdcaConfig>,
    ) -> IdeResult<AgentTask> {
        let task = self.task(task_id)?;
        let (existing_seat, title, provider, model, project_root, dispatch_policy) = {
            let s = task.state.lock();
            if s.task.status == AgentStatus::Archived {
                return Err(IdeError::invalid("the task is archived"));
            }
            if s.task.remote.is_some() {
                return Err(IdeError::invalid("Swarm mode cannot be changed on a remote task"));
            }
            if let Some(seat) = s.task.swarm.as_deref()
                && !seat.is_coordinator()
            {
                return Err(IdeError::invalid("only the coordinator task can change Swarm mode"));
            }
            (
                s.task.swarm.as_deref().cloned(),
                s.task.title.clone(),
                s.task.provider.clone(),
                s.task.model.clone(),
                s.task.project_root.clone(),
                s.task.dispatch_policy.as_deref().cloned(),
            )
        };

        let needs_mcp_reload =
            self.shared.spec(&provider).is_none_or(|spec| spec.driver != crate::provider::Driver::ThoughtAgent);

        if enabled {
            if let Some(seat) = existing_seat {
                if mode.is_some() || pdca.is_some() {
                    let (guide, mode_only) = {
                        let mut runs = self.swarms.runs.lock();
                        let run = runs
                            .get_mut(&seat.swarm_id)
                            .ok_or_else(|| IdeError::not_found(format!("no swarm {}", seat.swarm_id)))?;
                        let mode_only = pdca.is_none() && run.swarm.enabled_pdca().is_none();
                        (self.update_swarm_options(run, mode, pdca)?, mode_only)
                    };
                    self.observe_pdca(&seat.swarm_id);
                    if let Some(guide) = guide {
                        let mut s = task.state.lock();
                        if let Some(existing) =
                            s.shell_context.iter_mut().find(|c| c.starts_with("[ThoughtWorks swarm]"))
                        {
                            *existing = guide;
                        } else if mode_only && let Some(next_mode) = mode {
                            let note = match next_mode {
                                SwarmMode::Blackboard => {
                                    "[ThoughtWorks swarm] Coordination mode is now Blackboard: members may @-mention each other directly."
                                }
                                SwarmMode::Conductor => {
                                    "[ThoughtWorks swarm] Coordination mode is now Conductor: members report only to their boss / @coordinator; route every handoff through yourself."
                                }
                            };
                            s.shell_context.push(note.to_owned());
                        } else {
                            s.shell_context.push(guide);
                        }
                    }
                }
                return Ok(task.state.lock().snapshot());
            }

            if !self.swarm_available() {
                return Err(IdeError::unavailable("Swarm is unavailable for this project"));
            }
            let effective_mode = mode.unwrap_or_else(|| self.swarm_settings().default_mode);
            let id = uuid::Uuid::new_v4().simple().to_string();
            let policy = dispatch_policy.as_ref().map(|p| p.normalized()).filter(|p| !p.is_empty());
            let swarm = AgentSwarm {
                version: SWARM_SCHEMA_VERSION,
                id: id.clone(),
                title: if title.trim().is_empty() { "Swarm".into() } else { title },
                coordinator: task_id.to_owned(),
                project_root,
                state: SwarmState::Running,
                mode: effective_mode,
                policy,
                pdca: pdca_runtime::configured(None, pdca)?,
                created_ms: crate::now_ms(),
                head: 0,
                members: vec![SwarmMember {
                    name: COORDINATOR.into(),
                    task: Some(task_id.to_owned()),
                    provider,
                    model,
                    effort: None,
                    workspace: SwarmWorkspace::Shared,
                    owns: String::new(),
                    brief_seq: None,
                    read_seq: 0,
                    woken_seq: 0,
                    post_seq: 0,
                    removed: false,
                    parent: None,
                    want: None,
                    machine: None,
                    machine_label: None,
                    queued: false,
                    window: None,
                    project_name: None,
                }],
            };
            let guide = swarm.guide();
            {
                let mut runs = self.swarms.runs.lock();
                if swarm.pdca.is_some() {
                    self.swarms.write_state(&swarm)?;
                } else {
                    self.swarms.save_state(&swarm);
                }
                self.emit_swarm(&swarm);
                runs.insert(
                    id.clone(),
                    Run {
                        swarm,
                        posts: Vec::new(),
                        assignments: Assignments::new(),
                        handoffs: Handoffs::new(),
                        seen: HashMap::new(),
                        idle_ticks: 0,
                    },
                );
            }
            let (busy, has_bg, out) = {
                let mut s = task.state.lock();
                s.task.swarm = Some(Box::new(AgentTaskSwarm { swarm_id: id, member: COORDINATOR.into() }));
                s.shell_context.retain(|c| !c.starts_with("[ThoughtWorks swarm]"));
                s.shell_context.push(guide);
                (s.busy, !s.background_tasks.is_empty(), s.snapshot())
            };
            task.persist();
            task.emit_task();
            if needs_mcp_reload {
                if busy || has_bg || !task.permissions.lock().is_empty() {
                    task.mcp_reload_pending.store(true, std::sync::atomic::Ordering::Release);
                } else {
                    task.recycle_resumable_session();
                }
            }
            self.swarms.kick.notify_one();
            return Ok(out);
        }

        // Turning off the whole swarm deletes the board. Keep even a workerless PDCA report.
        let Some(seat) = existing_seat else {
            return Ok(task.state.lock().snapshot());
        };
        self.observe_pdca(&seat.swarm_id);
        {
            let mut runs = self.swarms.runs.lock();
            if let Some(run) = runs.get(&seat.swarm_id)
                && run
                    .swarm
                    .pdca
                    .as_ref()
                    .is_some_and(|p| p.rounds.iter().any(|r| !r.plan.is_empty() || r.exit_reason.is_some()))
            {
                return Err(IdeError::invalid("This swarm has PDCA reports. Stop the swarm to preserve its history."));
            }
            if let Some(run) = runs.get(&seat.swarm_id)
                && run.swarm.members.iter().any(|m| m.name != COORDINATOR)
            {
                return Err(IdeError::invalid("Swarm already has members; stop the swarm instead of turning it off"));
            }
            if runs.remove(&seat.swarm_id).is_some() {
                let _ = std::fs::remove_dir_all(self.swarms.folder(&seat.swarm_id));
                self.shared.emit(crate::AgentEvent::SwarmRemoved { swarm: seat.swarm_id.clone() });
            }
        }
        let (busy, has_bg, out) = {
            let mut s = task.state.lock();
            s.task.swarm = None;
            s.shell_context.retain(|c| !c.starts_with("[ThoughtWorks swarm]"));
            (s.busy, !s.background_tasks.is_empty(), s.snapshot())
        };
        task.persist();
        task.emit_task();
        if needs_mcp_reload {
            if busy || has_bg || !task.permissions.lock().is_empty() {
                task.mcp_reload_pending.store(true, std::sync::atomic::Ordering::Release);
            } else {
                task.recycle_resumable_session();
            }
        }
        Ok(out)
    }

    /// A swarm and its posts.
    pub fn swarm(&self, id: &str) -> IdeResult<AgentSwarmBoard> {
        let runs = self.swarms.runs.lock();
        let run = runs.get(id).ok_or_else(|| IdeError::not_found(format!("no swarm {id}")))?;
        Ok(AgentSwarmBoard { swarm: run.swarm.clone(), posts: run.posts.clone() })
    }

    /// Every swarm of the project, without posts.
    pub fn swarms(&self) -> Vec<AgentSwarm> {
        let mut all: Vec<_> = self.swarms.runs.lock().values().map(|r| r.swarm.clone()).collect();
        all.sort_by(|a, b| b.created_ms.total_cmp(&a.created_ms));
        all
    }

    /// Stops every member's turn; nobody is woken until [`Self::swarm_resume`].
    pub fn swarm_stop(&self, id: &str) -> IdeResult<()> {
        let tasks: Vec<(String, Option<String>)> = {
            let mut runs = self.swarms.runs.lock();
            let run = runs.get_mut(id).ok_or_else(|| IdeError::not_found(format!("no swarm {id}")))?;
            if run.swarm.enabled_pdca().is_some_and(|s| !s.active()) {
                return Ok(());
            }
            run.swarm.state = SwarmState::Stopped;
            // Stopped by the user, not silent: their bosses aren't told the turns ended without a post.
            for seen in run.seen.values_mut() {
                seen.delivery = delivery::Delivery::default();
                if seen.busy {
                    seen.broadcast = true;
                }
            }
            self.swarms.save_state(&run.swarm);
            self.emit_swarm(&run.swarm);
            run.swarm.workers().filter_map(|m| Some((m.task.clone()?, m.window.clone()))).collect()
        };
        for (task, window) in tasks {
            if let Err(e) = self.member_cancel(&task, window.as_deref()) {
                tracing::debug!("stopping swarm member {task}: {e}");
            }
        }
        Ok(())
    }

    pub fn swarm_resume(&self, id: &str) -> IdeResult<()> {
        self.observe_pdca(id);
        let mut runs = self.swarms.runs.lock();
        let run = runs.get_mut(id).ok_or_else(|| IdeError::not_found(format!("no swarm {id}")))?;
        if run.swarm.state == SwarmState::Stopped {
            run.swarm.state = SwarmState::Running;
            run.idle_ticks = 0;
            self.swarms.save_state(&run.swarm);
            self.emit_swarm(&run.swarm);
            self.swarms.kick.notify_one();
        }
        Ok(())
    }

    /// Takes `member` off the swarm, with the helpers it added, and stops their turns. Their tasks
    /// and branches stay.
    pub fn swarm_remove_member(&self, id: &str, member: &str) -> IdeResult<()> {
        let tasks = {
            let mut runs = self.swarms.runs.lock();
            let run = runs.get_mut(id).ok_or_else(|| IdeError::not_found(format!("no swarm {id}")))?;
            if member == COORDINATOR {
                return Err(IdeError::invalid("the coordinator can't be removed"));
            }
            if run.swarm.member(member).is_none_or(|m| m.removed) {
                return Err(IdeError::not_found(format!("no member {member}")));
            }
            let mut gone = vec![member.to_owned()];
            let mut i = 0;
            while i < gone.len() {
                let boss = gone[i].clone();
                gone.extend(
                    run.swarm
                        .members
                        .iter()
                        .filter(|m| !m.removed && m.parent.as_deref() == Some(boss.as_str()))
                        .map(|m| m.name.clone()),
                );
                i += 1;
            }
            let mut tasks: Vec<(String, Option<String>)> = Vec::new();
            for name in &gone {
                run.seen.remove(name);
                if let Some(m) = run.swarm.member_mut(name) {
                    m.removed = true;
                    if let Some(task) = m.task.clone() {
                        tasks.push((task, m.window.clone()));
                    }
                }
            }
            let helpers =
                if gone.len() > 1 { format!(" with its helpers {}", gone[1..].join(", ")) } else { String::new() };
            self.post_locked(run, SYSTEM_AUTHOR, &format!("{member} was removed from the swarm{helpers}."));
            tasks
        };
        for (task, window) in tasks {
            let _ = self.member_cancel(&task, window.as_deref());
        }
        Ok(())
    }

    /// Whether `name` belongs to a member already. A name is free again when its member never
    /// started (left by a failed start).
    fn name_taken(swarm: &AgentSwarm, name: &str) -> bool {
        swarm.member(name).is_some_and(|x| x.task.is_some() || !x.removed)
    }

    fn roster_full() -> IdeError {
        IdeError::invalid(format!(
            "a swarm runs at most {MAX_WORKERS} members at a time: remove members that are done first"
        ))
    }

    fn validate_members(&self, id: &str, adder: &str, members: &[NewMember]) -> IdeResult<()> {
        if members.is_empty() {
            return Err(IdeError::invalid("`members` is empty"));
        }
        let (worker_count, taken_names, policy, adder_info) = {
            let runs = self.swarms.runs.lock();
            let run = runs.get(id).ok_or_else(|| IdeError::not_found(format!("no swarm {id}")))?;
            run.swarm.pdca_dispatch()?;
            let taken: HashSet<String> =
                run.swarm.members.iter().filter(|x| x.task.is_some() || !x.removed).map(|x| x.name.clone()).collect();
            let adder_info = run.swarm.member(adder).map(|a| (a.provider.clone(), a.task.clone(), a.window.clone()));
            (run.swarm.workers().count(), taken, run.swarm.policy.clone(), adder_info)
        };
        if worker_count + members.len() > MAX_WORKERS {
            return Err(Self::roster_full());
        }
        let (adder_provider, adder_task, adder_window) = match adder_info {
            Some((p, t, w)) => (p, t, w),
            None => (String::new(), None, None),
        };
        let mut seen: Vec<&str> = Vec::new();
        for m in members {
            if !valid_name(&m.name) {
                return Err(IdeError::invalid(format!(
                    "\"{}\" can't be a member name: use lowercase letters, digits and dashes, starting with a letter (not all, coordinator or you)",
                    m.name
                )));
            }
            // A name is free again when its member never started (left by a failed start).
            let taken = taken_names.contains(&m.name);
            if seen.contains(&m.name.as_str()) || taken {
                return Err(IdeError::invalid(format!("the swarm already has a member named {}", m.name)));
            }
            seen.push(&m.name);
            if m.brief.trim().is_empty() {
                return Err(IdeError::invalid(format!("{} has no brief", m.name)));
            }
            let effective_window = m.window.as_deref().or(adder_window.as_deref());
            let target_win = self.resolve_member_window(effective_window)?;
            if target_win.is_some()
                && let Some(want) = self.resolve_machine(m.machine.as_deref())?
                && want != LOCAL_HANDLE
            {
                return Err(IdeError::invalid(format!(
                    "{}: `window` cannot be combined with remote machine `{want}`",
                    m.name
                )));
            }
            let target_mgr: &AgentManager = target_win.as_ref().map_or(self, |w| w.manager.as_ref());
            if let Some(provider) = &m.provider
                && !target_mgr.has_provider(provider)
            {
                return Err(IdeError::invalid(format!("{}: unknown agent {provider}", m.name)));
            }
            let provider = m.provider.clone().unwrap_or_else(|| adder_provider.clone());
            if let Some(policy) = &policy
                && !policy.is_provider_allowed(&provider)
            {
                return Err(IdeError::invalid(format!(
                    "{}: agent `{provider}` is not allowed by this swarm's dispatch policy",
                    m.name
                )));
            }
            // A model the agent doesn't list would start with a fallback, or not at all.
            if let Some(model) = m.model.as_deref() {
                // What the agent offered last, or what the adder's own session offers.
                let adder_config = (adder_provider == provider)
                    .then_some(adder_task.as_deref())
                    .flatten()
                    .and_then(|t| self.member_task_handle(t, adder_window.as_deref()))
                    .map(|t| t.state.lock().task.config.clone())
                    .unwrap_or_default();
                let known = target_mgr.shared.known_config(&provider);
                let models: Vec<String> = [known.as_slice(), adder_config.as_slice()]
                    .iter()
                    .find_map(|options| options.iter().find(|o| o.category.as_deref() == Some("model")))
                    .map(|o| o.values.iter().map(|v| v.value.clone()).collect())
                    .unwrap_or_default();
                if !models.is_empty() && !models.iter().any(|v| v == model) {
                    return Err(IdeError::invalid(format!(
                        "{}: {provider} has no model {model}; use one of {}, or leave `model` out",
                        m.name,
                        models.join(", ")
                    )));
                }
            }
        }
        Ok(())
    }

    /// Starts `members`, added by member `adder` (the coordinator, or a member adding helpers).
    /// Returns, per member, where it went (`None`: waiting for a free place).
    async fn add_members(
        &self,
        id: &str,
        adder: &str,
        members: Vec<NewMember>,
        mut title: Option<String>,
    ) -> IdeResult<Vec<(String, Option<String>)>> {
        let (coordinator_id, adder_task, adder_window, round) = {
            let runs = self.swarms.runs.lock();
            let run = runs.get(id).ok_or_else(|| IdeError::not_found(format!("no swarm {id}")))?;
            let adder_member = run.swarm.member(adder);
            (
                run.swarm.coordinator.clone(),
                adder_member.and_then(|m| m.task.clone()),
                adder_member.and_then(|m| m.window.clone()),
                run.swarm.enabled_pdca().map(|s| s.round),
            )
        };
        let coordinator = self.task(&coordinator_id)?.state.lock().task.clone();
        let adder_task = match adder_task {
            Some(task) if task != coordinator_id => self
                .member_task_handle(&task, adder_window.as_deref())
                .ok_or_else(|| IdeError::not_found(format!("no task {task}")))?
                .state
                .lock()
                .task
                .clone(),
            _ => coordinator.clone(),
        };
        let parent = (adder != COORDINATOR).then(|| adder.to_owned());
        let mut failures = Vec::new();
        let mut placed = Vec::new();
        for mut m in members {
            m.window = m.window.or_else(|| adder_window.clone());
            match self.add_member(id, round, &coordinator, &adder_task, parent.as_deref(), &mut title, &m).await {
                Ok(at) => placed.push((m.name.clone(), at)),
                Err(e) => failures.push(format!("{}: {}", m.name, e.message)),
            }
        }
        if failures.is_empty() {
            return Ok(placed);
        }
        let failed = failures.join("; ");
        if placed.is_empty() {
            return Err(IdeError::internal(failed));
        }
        let accepted = placed.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>().join(", ");
        Err(IdeError::internal(format!(
            "Already added (starting or queued): {accepted}. Failed: {failed}. Check swarm status and retry only failed assignments."
        )))
    }

    /// The settings a new member starts with: its model, and the coordinator's approvals, so
    /// members work unattended exactly as far as the user let the coordinator.
    fn member_config(
        &self,
        provider: &str,
        model: Option<&str>,
        policy_model: Option<&str>,
        effort: Option<&str>,
        coordinator: &AgentTask,
    ) -> Vec<AgentConfigChoice> {
        let known = self.shared.known_config(provider);
        // Precedence: explicit member model > policy rule model > Settings › Agents › Swarm preset.
        let preset = self.swarm_settings().member_models.get(provider).cloned();
        let model = model.or(policy_model).or(preset.as_deref());
        let mut choices: Vec<AgentConfigChoice> = model
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .and_then(|model| {
                let option = known.iter().find(|o| o.category.as_deref() == Some("model"))?;
                Some(AgentConfigChoice { id: option.id.clone(), value: model.to_owned() })
            })
            .into_iter()
            .collect();
        // Efforts are per model: look in the settings the chosen model brings.
        let preset_effort = self.swarm_settings().member_efforts.get(provider).cloned();
        if let Some(effort) = effort.or(preset_effort.as_deref()).map(str::trim).filter(|v| !v.is_empty())
            && let Some(option) = self.shared.session_config(provider, &choices).iter().find(|o| is_effort_option(o))
            && option.values.iter().any(|v| v.value == effort)
        {
            choices.push(AgentConfigChoice { id: option.id.clone(), value: effort.to_owned() });
        }
        if provider == coordinator.provider {
            for option in coordinator.config.iter().filter(|o| crate::config::is_approval_option(o)) {
                if let Some(value) = &option.current {
                    choices.push(AgentConfigChoice { id: option.id.clone(), value: value.clone() });
                }
            }
            return choices;
        }
        let Some(spec) = self.shared.spec(provider) else { return choices };
        let interactive = self
            .shared
            .new_task_approvals
            .read()
            .as_ref()
            .map(|h| h())
            .unwrap_or(ide_core::settings::NewTaskApprovals::Bypass);
        let mode = if crate::config::bypass_approvals(&coordinator.config) {
            crate::automation::AutomationPermissionMode::AllowAll
        } else {
            crate::automation::AutomationPermissionMode::Default
        };
        let mut options = self.shared.session_config(&spec.id, &choices);
        crate::config::clamp_automation_permissions(
            spec.base_id(),
            Some(mode),
            interactive,
            &mut options,
            &mut choices,
        );
        choices
    }

    /// Adds member `m` to the roster with its brief on the board, and starts it where it fits
    /// now, or leaves it waiting for a free place. Returns where it went (`None`: waiting).
    #[allow(clippy::too_many_arguments)]
    async fn add_member(
        &self,
        id: &str,
        round: Option<u32>,
        coordinator: &AgentTask,
        adder: &AgentTask,
        parent: Option<&str>,
        title: &mut Option<String>,
        m: &NewMember,
    ) -> IdeResult<Option<String>> {
        let provider = m.provider.clone().unwrap_or_else(|| adder.provider.clone());
        let target_win = self.resolve_member_window(m.window.as_deref())?;
        let mut want = self.resolve_machine(m.machine.as_deref())?;
        if target_win.is_some() {
            if want.as_deref().is_some_and(|w| w != LOCAL_HANDLE) {
                return Err(IdeError::invalid(format!("{}: `window` cannot be combined with remote machine", m.name)));
            }
            want = Some(LOCAL_HANDLE.to_owned());
        }
        let local_mgr = target_win.as_ref().map_or(self, |w| w.manager.as_ref());
        let slots = self.slots_for(&provider, want.as_deref(), local_mgr).await;
        let placed = place(want.as_deref(), &slots).map_err(IdeError::invalid)?;
        let author = parent.unwrap_or(COORDINATOR);
        {
            let mut runs = self.swarms.runs.lock();
            let run = runs.get_mut(id).ok_or_else(|| IdeError::not_found(format!("no swarm {id}")))?;
            run.swarm.pdca_dispatch()?;
            if run.swarm.enabled_pdca().map(|s| s.round) != round {
                return Err(IdeError::invalid("PDCA round changed during placement. Check status and replan."));
            }
            // Checked again: another add may have taken the name or the last place while this one
            // looked for a machine.
            if run.swarm.state == SwarmState::Stopped {
                return Err(IdeError::invalid("the user stopped the swarm: nobody can be added"));
            }
            if run.swarm.member(author).is_none_or(|a| a.removed || a.task.as_deref() != Some(&adder.id)) {
                return Err(IdeError::invalid("you are no longer an active member of the swarm"));
            }
            if Self::name_taken(&run.swarm, &m.name) {
                return Err(IdeError::invalid(format!("the swarm already has a member named {}", m.name)));
            }
            if run.swarm.workers().count() >= MAX_WORKERS {
                return Err(Self::roster_full());
            }
            // Commit the title and roster only after the first brief is safely on the board.
            let brief = run.prepare_post(author, &format!("@{} {}", m.name, m.brief.trim()), Vec::new());
            self.swarms.append_post(id, &BoardEntry { post: &brief, assignment: None })?;
            run.swarm.state = SwarmState::Running;
            if let Some(title) = title.take() {
                run.swarm.title = title;
            }
            let policy_model =
                run.swarm.policy.as_ref().and_then(|p| p.rule_for(&provider)).and_then(|r| r.model.clone());
            run.swarm.members.retain(|x| !(x.name == m.name && x.task.is_none() && x.removed));
            run.swarm.members.push(SwarmMember {
                name: m.name.clone(),
                task: None,
                provider: provider.clone(),
                model: m.model.clone().or(policy_model),
                effort: m.effort.clone(),
                workspace: m.workspace,
                owns: m.owns.clone(),
                // The first prompt carries the brief, even after a queued restart.
                brief_seq: Some(brief.seq),
                read_seq: brief.seq,
                woken_seq: brief.seq,
                post_seq: 0,
                removed: false,
                parent: parent.map(str::to_owned),
                want: want.clone(),
                machine: None,
                machine_label: None,
                queued: placed.is_none(),
                window: target_win.as_ref().map(|w| w.window.clone()),
                project_name: target_win.as_ref().map(|w| w.project_name.clone()),
            });
            self.publish_post(run, brief);
        }
        let Some(slot) = placed else { return Ok(None) };
        let machine = slots[slot].machine.clone();
        let label = if let Some(win) = &target_win {
            format!("window {} ({})", win.window, win.project_name)
        } else {
            machine.as_ref().map_or_else(|| LOCAL_HANDLE.to_owned(), |m| m.handle())
        };
        self.start_member(id, coordinator, adder, &m.name, machine).await?;
        Ok(Some(label))
    }

    /// Creates the task of member `name`, on `machine` (`None`: this computer).
    async fn start_member(
        &self,
        id: &str,
        coordinator: &AgentTask,
        adder: &AgentTask,
        name: &str,
        machine: Option<crate::machines::Machine>,
    ) -> IdeResult<()> {
        let (member, brief, title) = {
            let mut runs = self.swarms.runs.lock();
            let run = runs.get_mut(id).ok_or_else(|| IdeError::not_found(format!("no swarm {id}")))?;
            if let Err(e) = run.swarm.pdca_dispatch() {
                // A stop may land after a queue slot was reserved but before creation.
                if let Some(m) = run.swarm.member_mut(name) {
                    m.queued = true;
                }
                self.swarms.save_state(&run.swarm);
                self.emit_swarm(&run.swarm);
                return Err(e);
            }
            let member =
                run.swarm.member(name).cloned().ok_or_else(|| IdeError::not_found(format!("no member {name}")))?;
            let brief = member
                .brief_seq
                .and_then(|seq| run.posts.iter().find(|p| p.seq == seq))
                .map(|p| p.text.strip_prefix(&format!("@{name}")).unwrap_or(&p.text).trim().to_owned())
                .unwrap_or_default();
            (member, brief, format!("{name} · {}", run.swarm.title))
        };
        let author = member.boss().to_owned();
        let result = self.create_member_task(id, coordinator, adder, &member, &brief, title, machine.clone()).await;
        let mut runs = self.swarms.runs.lock();
        let run = runs.get_mut(id).ok_or_else(|| IdeError::not_found(format!("no swarm {id}")))?;
        match result {
            Ok((task, effective_workspace)) => {
                if let Some(member) = run.swarm.member_mut(name) {
                    member.task = Some(task.id.clone());
                    member.workspace = effective_workspace;
                    member.queued = false;
                    member.machine = machine.as_ref().map(|m| m.id.clone());
                    member.machine_label = machine.as_ref().map(|m| m.label.clone());
                    if member.model.is_none() {
                        member.model = task.model.clone();
                    }
                }
                let seen = run.seen.entry(name.to_owned()).or_default();
                seen.busy = true;
                seen.head_at_start = run.swarm.head;
                self.swarms.save_state(&run.swarm);
                self.emit_swarm(&run.swarm);
                if let Err(e) = run.swarm.pdca_dispatch() {
                    drop(runs);
                    let _ = self.member_cancel(&task.id, member.window.as_deref());
                    return Err(e);
                }
                Ok(())
            }
            Err(e) => {
                let place = machine
                    .as_ref()
                    .map(|m| format!(" on {}", m.label))
                    .or_else(|| member.project_name.as_ref().map(|p| format!(" in window {p}")))
                    .unwrap_or_default();
                self.drop_unstarted(run, name, &author, &format!("{place}: {}", e.message));
                Err(e)
            }
        }
    }

    /// Member `name` never started: it leaves the roster, the name can be used again, and its boss
    /// hears why.
    fn drop_unstarted(&self, run: &mut Run, name: &str, boss: &str, why: &str) {
        run.swarm.members.retain(|m| m.name != name);
        run.seen.remove(name);
        self.post_locked(run, SYSTEM_AUTHOR, &format!("@{boss} [error] {name} could not start{why}"));
    }

    #[allow(clippy::too_many_arguments)]
    async fn create_member_task(
        &self,
        id: &str,
        coordinator: &AgentTask,
        adder: &AgentTask,
        member: &SwarmMember,
        brief: &str,
        title: String,
        machine: Option<crate::machines::Machine>,
    ) -> IdeResult<(AgentTask, SwarmWorkspace)> {
        let policy_model = {
            let runs = self.swarms.runs.lock();
            runs.get(id)
                .and_then(|r| r.swarm.policy.as_ref())
                .and_then(|p| p.rule_for(&member.provider))
                .and_then(|r| r.model.clone())
        };
        let scratch = member.workspace == SwarmWorkspace::Scratch;
        if let Some(win_label) = member.window.as_deref()
            && !self.is_local_window(Some(win_label))
        {
            let win = self.resolve_live_member_window(win_label)?;
            win.require_trust()?;
            let target_mgr = win.manager.clone();
            target_mgr.shared.swarm_mcp.attach(&target_mgr);
            let target_root = win.project_root.clone();
            let config = target_mgr.member_config(
                &member.provider,
                member.model.as_deref(),
                policy_model.as_deref(),
                member.effort.as_deref(),
                coordinator,
            );
            let coord_common = git_common_dir(&coordinator.cwd.0).await;
            let target_common = git_common_dir(&target_root).await;
            let same_repo = coord_common.is_some() && coord_common == target_common;
            // D2: only members in the same Git repository share branches/worktrees; other
            // repositories run directly in their project folder (Shared) or Scratch with no sync.
            let (workspace, isolation, base) = if scratch {
                (SwarmWorkspace::Scratch, Isolation::Local, None)
            } else if !same_repo {
                (SwarmWorkspace::Shared, Isolation::Local, None)
            } else {
                let git = crate::git_enabled(&target_mgr.shared) && crate::worktree::head_of(&target_root).is_ok();
                if member.workspace == SwarmWorkspace::Own && git {
                    let adder_same_repo = git_common_dir(&adder.cwd.0).await == coord_common;
                    let base = if adder_same_repo { adder.branch.clone().or(adder.base.clone()) } else { None };
                    (SwarmWorkspace::Own, Isolation::Worktree, base)
                } else {
                    (SwarmWorkspace::Shared, Isolation::Local, None)
                }
            };
            if same_repo {
                self.sync_local_swarm_refs_for_workspace(id, workspace, &target_root).await;
            }
            let req = NewAgentTask {
                project_root: Some(IpcPath(target_root)),
                instructions: None,
                prompt: AgentPrompt { text: brief.to_owned(), ..Default::default() },
                provider: member.provider.clone(),
                config,
                isolation,
                base,
                worktree_path: None,
                mcp_overrides: coordinator.mcp_overrides.clone(),
                skill_overrides: coordinator.skill_overrides.clone(),
                memory_overrides: coordinator.memory_overrides.as_deref().cloned(),
                dispatch_policy: None,
                idle: false,
                ephemeral: false,
                swarm: false,
                swarm_mode: None,
                swarm_pdca: None,
            };
            let cross_window_project = (!same_repo).then_some(win.project_name.as_str());
            let preface = {
                let runs = self.swarms.runs.lock();
                let run = runs.get(id).ok_or_else(|| IdeError::not_found(format!("no swarm {id}")))?;
                member_preface_in(
                    &run.swarm,
                    &member.name,
                    &member.provider,
                    member.boss(),
                    Some(BRANCH_PLACEHOLDER),
                    workspace,
                    None,
                    cross_window_project,
                )
            };
            let seat = Seat {
                workspace,
                meta: AgentTaskSwarm { swarm_id: id.to_owned(), member: member.name.clone() },
                preface,
                machine: None,
            };
            let task = target_mgr.create_with_meta(req, Some(title), None, Some(seat)).await?;
            return Ok((task, workspace));
        }

        let config = self.member_config(
            &member.provider,
            member.model.as_deref(),
            policy_model.as_deref(),
            member.effort.as_deref(),
            coordinator,
        );
        let in_worktree = adder.isolation == Isolation::Worktree;
        let root = coordinator.project_root.clone().map_or_else(|| self.shared.paths.project_root.clone(), |p| p.0);
        // Without Git every member shares the project's folder.
        let git =
            !scratch && crate::git_enabled(&self.shared) && (in_worktree || crate::worktree::head_of(&root).is_ok());
        if machine.is_some() && !scratch && !git {
            return Err(IdeError::invalid("a member on another machine needs a Git repository to copy"));
        }
        // An author branches from whoever added it; a reader works in that member's folder. On
        // another machine everyone gets a checkout of their own.
        let workspace = if machine.is_some() && !scratch { SwarmWorkspace::Own } else { member.workspace };
        let (isolation, base, worktree_path) = match workspace {
            SwarmWorkspace::Scratch => (Isolation::Local, None, None),
            SwarmWorkspace::Own if git => (Isolation::Worktree, adder.branch.clone().or(adder.base.clone()), None),
            _ if in_worktree => {
                let (root, _) = crate::worktree::worktree_checkout_root(&self.shared.paths.worktrees_dir, &adder.cwd.0);
                (Isolation::Worktree, None, Some(IpcPath(root)))
            }
            _ => (Isolation::Local, None, None),
        };
        if machine.is_none() {
            self.sync_local_swarm_refs_for_workspace(id, workspace, &adder.cwd.0).await;
        }
        let req = NewAgentTask {
            project_root: coordinator.project_root.clone(),
            instructions: None,
            prompt: AgentPrompt { text: brief.to_owned(), ..Default::default() },
            provider: member.provider.clone(),
            config,
            isolation,
            base,
            worktree_path,
            mcp_overrides: coordinator.mcp_overrides.clone(),
            skill_overrides: coordinator.skill_overrides.clone(),
            memory_overrides: coordinator.memory_overrides.as_deref().cloned(),
            dispatch_policy: None,
            idle: false,
            ephemeral: false,
            swarm: false,
            swarm_mode: None,
            swarm_pdca: None,
        };
        // The preface needs the branch, which the worktree gets as the task is created: the
        // member learns it from the first turn's preface, filled in right before it is sent.
        let preface = {
            let runs = self.swarms.runs.lock();
            let run = runs.get(id).ok_or_else(|| IdeError::not_found(format!("no swarm {id}")))?;
            member_preface(
                &run.swarm,
                &member.name,
                &member.provider,
                member.boss(),
                Some(BRANCH_PLACEHOLDER),
                workspace,
                machine.as_ref().map(|m| m.label.as_str()),
            )
        };
        let seat = Seat {
            workspace,
            meta: AgentTaskSwarm { swarm_id: id.to_owned(), member: member.name.clone() },
            preface,
            machine,
        };
        let task = self.create_with_meta(req, Some(title), None, Some(seat)).await?;
        Ok((task, workspace))
    }

    // -----------------------------------------------------------------------------------------
    // Machines

    fn machines(&self) -> Option<Arc<dyn crate::machines::Machines>> {
        self.shared.machines.read().clone()
    }

    fn swarm_settings(&self) -> AgentSwarmSettings {
        self.machines().map(|m| m.settings()).unwrap_or_default()
    }

    /// A single leading machine mention in the current user request also binds helper assignments.
    fn apply_machine_request(&self, id: &str, members: &mut [NewMember]) -> IdeResult<()> {
        let coordinator = self
            .swarms
            .runs
            .lock()
            .get(id)
            .map(|r| r.swarm.coordinator.clone())
            .ok_or_else(|| IdeError::not_found(format!("no swarm {id}")))?;
        let task = self.task(&coordinator)?;
        let mentioned = {
            let state = task.state.lock();
            let prompt = state.history.conversation.main.entries.iter().rev().find_map(|entry| match entry {
                crate::AgentEntry::User { text, recovery: None, retry_attempt: None, .. }
                    if !text.starts_with(NOTICE_PREFIX) =>
                {
                    Some(text.trim_start())
                }
                _ => None,
            });
            let Some(prompt) = prompt.filter(|p| p.starts_with('@')) else { return Ok(()) };
            mentions(prompt)
        };
        let Some((first, rest)) = mentioned.split_first() else { return Ok(()) };
        let Ok(Some(machine)) = self.resolve_machine(Some(first)) else { return Ok(()) };
        if rest.iter().any(|name| matches!(self.resolve_machine(Some(name)), Ok(Some(_)))) {
            return Ok(());
        }
        for member in members {
            if member.window.is_some() && machine != LOCAL_HANDLE {
                return Err(IdeError::invalid(format!(
                    "The user requested @{first}. Retry there, or ask the user before assigning work in another window."
                )));
            }
            if let Some(requested) = self.resolve_machine(member.machine.as_deref())?
                && requested != machine
            {
                return Err(IdeError::invalid(format!(
                    "The user requested @{first}. Retry there, or ask the user before assigning work elsewhere."
                )));
            }
            member.machine = Some(machine.clone());
        }
        Ok(())
    }

    fn resolve_machine(&self, asked: Option<&str>) -> IdeResult<Option<String>> {
        let Some(asked) = asked.map(str::trim).filter(|a| !a.is_empty()) else { return Ok(None) };
        let asked = asked.trim_start_matches('@');
        if asked.eq_ignore_ascii_case("auto") || asked.eq_ignore_ascii_case("any") {
            return Ok(None);
        }
        if [LOCAL_HANDLE, SWARM_LOCAL_MACHINE, "this computer", "localhost"]
            .iter()
            .any(|h| asked.eq_ignore_ascii_case(h))
        {
            return Ok(Some(LOCAL_HANDLE.to_owned()));
        }
        let machines = self.machines().map(|m| m.list()).unwrap_or_default();
        machines
            .iter()
            .find(|m| m.id == asked || m.handle() == crate::machines::handle_of(asked))
            .map(|m| Some(m.id.clone()))
            .ok_or_else(|| {
                let known: Vec<String> =
                    std::iter::once(LOCAL_HANDLE.to_owned()).chain(machines.iter().map(|m| m.handle())).collect();
                IdeError::invalid(format!("no machine {asked}: use {} or auto", known.join(", ")))
            })
    }

    /// Members working now, by machine (`None`: this computer); the coordinators not counted.
    fn busy_by_machine(&self) -> HashMap<Option<String>, usize> {
        let members: Vec<(Option<String>, String, Option<String>)> = self
            .swarms
            .runs
            .lock()
            .values()
            .flat_map(|r| {
                r.swarm
                    .workers()
                    .filter(|m| !m.removed)
                    .filter_map(|m| Some((m.machine.clone(), m.task.clone()?, m.window.clone())))
            })
            .collect();
        let mut busy = HashMap::new();
        for (machine, task, window) in members {
            if self.member_task_view(&task, window.as_deref()).is_some_and(|v| v.busy) {
                *busy.entry(machine).or_insert(0) += 1;
            }
        }
        busy
    }

    /// The machines a member with `provider` could go to, with their room now. Only `want`'s
    /// is checked when the member asked for one.
    async fn slots(&self, provider: &str, want: Option<&str>) -> Vec<Slot> {
        self.slots_for(provider, want, self).await
    }

    async fn slots_for(&self, provider: &str, want: Option<&str>, local_manager: &AgentManager) -> Vec<Slot> {
        let settings = self.swarm_settings();
        let busy = self.busy_by_machine();
        // Here an agent that fails to start says why in its conversation.
        let installed_here = local_manager.has_provider(provider);
        let local = settings.machine(SWARM_LOCAL_MACHINE);
        let mut slots = vec![Slot {
            machine: None,
            enabled: local.enabled,
            parallel: local.parallel.max(1) as usize,
            busy: busy.get(&None).copied().unwrap_or(0),
            fits: installed_here && !local.excluded_agents.iter().any(|a| a == provider),
        }];
        let Some(machines) = self.machines() else { return slots };
        let spec = self.shared.spec(provider);
        for machine in machines.list() {
            let ms = settings.machine(&machine.id);
            let asked = want.is_none_or(|w| w == machine.id);
            let fits = match &spec {
                Some(spec)
                    if ms.enabled
                        && asked
                        && spec.driver != crate::provider::Driver::Copilot
                        && !ms.excluded_agents.iter().any(|a| a == provider) =>
                {
                    machines.has_program(&machine.id, spec.executable()).await.unwrap_or_else(|e| {
                        tracing::debug!("swarm: {} can't be checked: {e}", machine.label);
                        false
                    })
                }
                _ => false,
            };
            slots.push(Slot {
                busy: busy.get(&Some(machine.id.clone())).copied().unwrap_or(0),
                machine: Some(machine),
                enabled: ms.enabled,
                parallel: ms.parallel.max(1) as usize,
                fits,
            });
        }
        slots
    }

    /// Starts the members of swarm `id` waiting for a place, where there is one now.
    async fn start_queued(&self, id: &str) {
        let (waiting, coordinator_id) = {
            let runs = self.swarms.runs.lock();
            let Some(run) = runs.get(id) else { return };
            if run.swarm.state != SwarmState::Running || run.swarm.pdca_dispatch().is_err() {
                return;
            }
            let waiting: Vec<SwarmMember> =
                run.swarm.members.iter().filter(|m| m.queued && !m.removed).cloned().collect();
            (waiting, run.swarm.coordinator.clone())
        };
        if waiting.is_empty() {
            return;
        }
        let Ok(coordinator) = self.task(&coordinator_id).map(|t| t.state.lock().task.clone()) else { return };
        for member in waiting {
            let target_mgr = if self.is_local_window(member.window.as_deref()) {
                None
            } else {
                let Some(mgr) = self.member_manager(member.window.as_deref()) else { continue };
                Some(mgr)
            };
            let local_mgr = target_mgr.as_deref().unwrap_or(self);
            let slots = self.slots_for(&member.provider, member.want.as_deref(), local_mgr).await;
            let slot = match place(member.want.as_deref(), &slots) {
                Ok(Some(slot)) => slot,
                Ok(None) => continue,
                // Its machine was turned off, or its agent is gone: waiting would never end (#9571).
                Err(why) => {
                    let mut runs = self.swarms.runs.lock();
                    if let Some(run) = runs.get_mut(id)
                        && run.swarm.member(&member.name).is_some_and(|m| {
                            m.queued && !m.removed && m.task.is_none() && m.brief_seq == member.brief_seq
                        })
                    {
                        self.drop_unstarted(run, &member.name, member.boss(), &format!(": {why}"));
                    }
                    continue;
                }
            };
            let adder_info = {
                let runs = self.swarms.runs.lock();
                runs.get(id).and_then(|r| {
                    member
                        .parent
                        .as_deref()
                        .and_then(|p| r.swarm.member(p))
                        .and_then(|m| Some((m.task.clone()?, m.window.clone())))
                })
            };
            let adder = adder_info
                .and_then(|(t, w)| self.member_task_handle(&t, w.as_deref()))
                .map_or_else(|| coordinator.clone(), |t| t.state.lock().task.clone());
            {
                // Started once, even if the next pass comes before the task exists.
                let mut runs = self.swarms.runs.lock();
                let Some(run) = runs.get_mut(id) else { return };
                if run.swarm.pdca_dispatch().is_err() {
                    return;
                }
                let Some(m) = run
                    .swarm
                    .member_mut(&member.name)
                    .filter(|m| m.queued && !m.removed && m.brief_seq == member.brief_seq)
                else {
                    continue;
                };
                m.queued = false;
            }
            if let Err(e) = self.start_member(id, &coordinator, &adder, &member.name, slots[slot].machine.clone()).await
            {
                tracing::warn!("starting swarm member {}: {e}", member.name);
            }
        }
    }

    /// Brings the commits of swarm `id`'s members elsewhere here.
    async fn pull_members(&self, id: &str) {
        let Some(machines) = self.machines() else { return };
        let tasks: Vec<String> = {
            let runs = self.swarms.runs.lock();
            let Some(run) = runs.get(id) else { return };
            run.swarm.workers().filter(|m| !m.removed && m.machine.is_some()).filter_map(|m| m.task.clone()).collect()
        };
        for task in tasks {
            self.pull_member(&machines, &task).await;
        }
    }

    async fn pull_member(&self, machines: &Arc<dyn crate::machines::Machines>, task: &str) {
        let Ok(handle) = self.task(task) else { return };
        let (remote, branch, cwd) = {
            let s = handle.state.lock();
            (s.task.remote.clone(), s.task.branch.clone(), s.task.cwd.0.clone())
        };
        let (Some(remote), Some(branch)) = (remote, branch) else { return };
        match machines.pull(&remote.machine, &remote.cwd, &branch, &cwd).await {
            Ok(true) => tracing::debug!("swarm: {branch} came from {}", remote.label),
            Ok(false) => {}
            Err(e) => tracing::warn!("swarm: bringing {branch} from {}: {e}", remote.label),
        }
    }

    /// The branches of swarm `id`'s members and its coordinator, for a member elsewhere to read.
    fn swarm_branches(&self, id: &str) -> Vec<String> {
        let tasks: Vec<(String, Option<String>)> = {
            let runs = self.swarms.runs.lock();
            let Some(run) = runs.get(id) else { return Vec::new() };
            run.swarm
                .members
                .iter()
                .filter(|m| !m.removed)
                .filter_map(|m| Some((m.task.clone()?, m.window.clone())))
                .collect()
        };
        let mut branches = Vec::new();
        for (task, window) in tasks {
            let Some(handle) = self.member_task_handle(&task, window.as_deref()) else { continue };
            let t = handle.state.lock().task.clone();
            if let Some(branch) = t.branch.or(t.base).filter(|b| !branches.contains(b)) {
                branches.push(branch);
            }
        }
        branches
    }

    /// This computer and the SSH configurations, with their Settings › Agents › Swarm values.
    pub fn swarm_machines(&self) -> Vec<SwarmMachineInfo> {
        let settings = self.swarm_settings();
        let busy = self.busy_by_machine();
        let here = settings.machine(SWARM_LOCAL_MACHINE);
        let mut out = vec![SwarmMachineInfo {
            id: SWARM_LOCAL_MACHINE.into(),
            label: "This Computer".into(),
            handle: LOCAL_HANDLE.into(),
            enabled: here.enabled,
            parallel: here.parallel,
            working: busy.get(&None).copied().unwrap_or(0) as u32,
        }];
        for m in self.machines().map(|m| m.list()).unwrap_or_default() {
            let ms = settings.machine(&m.id);
            out.push(SwarmMachineInfo {
                handle: m.handle(),
                working: busy.get(&Some(m.id.clone())).copied().unwrap_or(0) as u32,
                id: m.id,
                label: m.label,
                enabled: ms.enabled,
                parallel: ms.parallel,
            });
        }
        out
    }

    /// The agents that can run on `machine` ([`SWARM_LOCAL_MACHINE`] or an SSH configuration's
    /// id): installed there, whatever Settings allows.
    pub async fn swarm_machine_agents(&self, machine: &str) -> IdeResult<Vec<String>> {
        let providers = self.providers();
        if machine == SWARM_LOCAL_MACHINE {
            return Ok(providers.into_iter().filter(|p| p.installed).map(|p| p.id).collect());
        }
        let machines =
            self.machines().ok_or_else(|| IdeError::unavailable("other machines can't be reached from here"))?;
        machines.retry(machine);
        let mut found: HashMap<String, bool> = HashMap::new();
        let mut out = Vec::new();
        for p in providers {
            let Some(spec) = self.shared.spec(&p.id) else { continue };
            if spec.driver == crate::provider::Driver::Copilot {
                continue;
            }
            let program = spec.executable().to_owned();
            let there = match found.get(&program) {
                Some(there) => *there,
                None => {
                    let there = machines.has_program(machine, &program).await?;
                    found.insert(program, there);
                    there
                }
            };
            if there {
                out.push(p.id);
            }
        }
        Ok(out)
    }

    /// Moves member `name` to `machine` (its handle or id; anywhere with room when `None`). Its
    /// task goes on there from its branch's last commit that came here.
    pub async fn swarm_move_member(&self, id: &str, name: &str, machine: Option<&str>) -> IdeResult<()> {
        let member = {
            let runs = self.swarms.runs.lock();
            let run = runs.get(id).ok_or_else(|| IdeError::not_found(format!("no swarm {id}")))?;
            run.swarm.pdca_dispatch()?;
            run.swarm.member(name).cloned().filter(|m| !m.removed && m.name != COORDINATOR)
        }
        .ok_or_else(|| IdeError::not_found(format!("no member {name}")))?;
        if member.window.is_some() {
            return Err(IdeError::invalid(format!(
                "{name} runs in another window and cannot be moved to another machine"
            )));
        }
        let task_id = member.task.clone().ok_or_else(|| IdeError::invalid(format!("{name} has not started yet")))?;
        let want = self.resolve_machine(machine)?;
        if let (Some(machines), Some(want)) = (self.machines(), want.as_deref()) {
            machines.retry(want);
        }
        let mut slots = self.slots(&member.provider, want.as_deref()).await;
        // Its own place is freed by the move.
        if let Some(slot) = slots.iter_mut().find(|s| s.machine.as_ref().map(|m| m.id.clone()) == member.machine) {
            slot.busy = slot.busy.saturating_sub(1);
        }
        let slot = place(want.as_deref(), &slots).map_err(IdeError::invalid)?.ok_or_else(|| {
            IdeError::invalid("every machine it can run on is full now: try again when a member is done")
        })?;
        let target = slots[slot].machine.clone();
        if target.as_ref().map(|m| &m.id) == member.machine.as_ref() {
            return Ok(());
        }
        let handle = self.task(&task_id)?;
        // A move that can't happen leaves its turn alone: what it takes along is checked first.
        if target.is_some() && member.workspace != SwarmWorkspace::Scratch {
            if member.workspace == SwarmWorkspace::Shared && member.machine.is_none() {
                return Err(IdeError::invalid(format!(
                    "{name} works in {}'s folder, not on a branch of its own: it can't move to another machine",
                    member.boss()
                )));
            }
            if handle.state.lock().task.branch.is_none() {
                return Err(IdeError::invalid(format!("{name} has no branch of its own to take along")));
            }
        }
        // Its turn ends first: a commit made after the pull below would stay behind there, or,
        // made on this computer, be dropped when its commits from the new machine come here.
        self.stop_turn_for_move(id, name, &task_id).await?;
        if let Some(machines) = self.machines() {
            self.pull_member(&machines, &task_id).await;
        }
        let (cwd, branch, old_remote) = {
            let s = handle.state.lock();
            (s.task.cwd.0.clone(), s.task.branch.clone(), s.task.remote.as_deref().cloned())
        };
        let remote = match &target {
            Some(machine) => {
                let machines = self
                    .machines()
                    .ok_or_else(|| IdeError::unavailable("other machines can't be reached from here"))?;
                let remote_cwd = if member.workspace == SwarmWorkspace::Scratch {
                    machines.scratch_dir(&machine.id, &task_id).await?
                } else {
                    let branch = branch
                        .ok_or_else(|| IdeError::invalid(format!("{name} has no branch of its own to take along")))?;
                    machines.checkout(&machine.id, &cwd, &branch).await?
                };
                Some(Box::new(crate::TaskRemote {
                    machine: machine.id.clone(),
                    label: machine.label.clone(),
                    cwd: remote_cwd,
                }))
            }
            None => None,
        };
        handle.move_to(remote);
        if member.workspace != SwarmWorkspace::Scratch
            && let Some(old) = old_remote
            && let Some(machines) = self.machines()
            && let Err(e) = machines.remove_dir(&old.machine, &old.cwd).await
        {
            tracing::debug!("removing previous remote swarm worktree on {}: {e}", old.label);
        }
        let label = target.as_ref().map_or_else(|| "this computer".to_owned(), |m| m.label.clone());
        let mut runs = self.swarms.runs.lock();
        let run = runs.get_mut(id).ok_or_else(|| IdeError::not_found(format!("no swarm {id}")))?;
        if let Some(m) = run.swarm.member_mut(name) {
            m.want = want;
            m.machine = target.as_ref().map(|t| t.id.clone());
            m.machine_label = target.as_ref().map(|t| t.label.clone());
        }
        let location = if member.workspace == SwarmWorkspace::Scratch {
            "in your private working folder there; files stay on their original machine"
        } else {
            "from your branch's last commit; what you had not committed stayed behind"
        };
        let brief = member.brief_seq.map(|seq| format!(" Your brief is #{seq}.")).unwrap_or_default();
        self.post_locked(
            run,
            SYSTEM_AUTHOR,
            &format!("@{name} You now run on {label}, {location}.{brief} Go on with your piece."),
        );
        Ok(())
    }

    /// Stops member `name`'s turn and waits until its agent is idle.
    async fn stop_turn_for_move(&self, id: &str, name: &str, task_id: &str) -> IdeResult<()> {
        if !self.task_view(task_id).is_some_and(|v| v.busy) {
            return Ok(());
        }
        if let Some(seen) = self.swarms.runs.lock().get_mut(id).and_then(|r| r.seen.get_mut(name)) {
            // Stopped by the move, not silent: its boss isn't told it ended without posting.
            seen.broadcast = true;
        }
        self.cancel(task_id, None)?;
        tokio::time::timeout(MOVE_STOP_WAIT, async {
            while self.task_view(task_id).is_some_and(|v| v.busy) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .map_err(|_| IdeError::unavailable(format!("{name} is still finishing its turn: move it once it stops")))
    }

    // -----------------------------------------------------------------------------------------
    // MCP tools

    pub fn swarm_available(&self) -> bool {
        self.swarms.started.load(std::sync::atomic::Ordering::Acquire)
    }

    fn is_active_seat(&self, seat: &AgentTaskSwarm, task_id: &str) -> Option<bool> {
        let runs = self.swarms.runs.lock();
        let run = runs.get(&seat.swarm_id)?;
        Some(
            run.swarm
                .member(&seat.member)
                .is_some_and(|m| !m.removed && m.task.as_deref().is_none_or(|id| id == task_id)),
        )
    }

    pub(crate) fn active_swarm_member(&self, task_id: &str) -> bool {
        let Ok(task) = self.task(task_id) else { return false };
        let Some(seat) = task.state.lock().task.swarm.clone() else { return false };
        if let Some(active) = self.is_active_seat(&seat, task_id) {
            return active;
        }
        self.swarm_home(&seat.swarm_id).and_then(|home| home.is_active_seat(&seat, task_id)).unwrap_or(false)
    }

    /// Runs swarm tool `name` for task `task_id`. The text goes back to the agent.
    /// If `task_id` runs in another window's manager, forwards to the swarm's home manager via
    /// [`crate::AgentDispatcher::swarm_home`].
    pub async fn swarm_tool(&self, task_id: &str, name: &str, args: Value) -> IdeResult<String> {
        let seat = self.task_swarm_seat(task_id)?;
        if self.has_swarm(&seat.swarm_id) {
            return self.swarm_tool_for_seat(seat, task_id, name, args).await;
        }
        let home = self.swarm_home(&seat.swarm_id).ok_or_else(|| IdeError::not_found("the swarm no longer exists"))?;
        home.swarm_tool_for_seat(seat, task_id, name, args).await
    }

    /// Executes swarm tool `name` on the home manager owning `seat.swarm_id`.
    pub(crate) async fn swarm_tool_for_seat(
        &self,
        seat: AgentTaskSwarm,
        task_id: &str,
        name: &str,
        args: Value,
    ) -> IdeResult<String> {
        let id = seat.swarm_id.clone();
        let me = seat.member.clone();
        self.observe_pdca(&id);
        let str_arg = |key: &str| args.get(key).and_then(Value::as_str).map(str::to_owned);
        match name {
            "post_message" => {
                let text = str_arg("text")
                    .filter(|t| !t.trim().is_empty())
                    .ok_or_else(|| IdeError::invalid("`text` is required"))?;
                let mut runs = self.swarms.runs.lock();
                let run = runs.get_mut(&id).ok_or_else(|| IdeError::not_found("the swarm no longer exists"))?;
                if run
                    .swarm
                    .member(&me)
                    .is_none_or(|m| m.removed || m.task.as_deref().is_some_and(|task| task != task_id))
                {
                    return Err(IdeError::invalid("you are no longer an active member of the swarm"));
                }
                let mut post = run.prepare_post(&me, &text, Vec::new());
                run.swarm.check_pdca_post(&post)?;
                validate_conductor_mentions(&run.swarm, &me, &post.mentions)?;
                let assignment = match run.check_report(&me, &args, &post.text)? {
                    ReportCheck::AlreadyPosted(seq) => return Ok(format!("Already posted #{seq}.")),
                    ReportCheck::Post(change) => change,
                };
                let (kind, body) = parse_post_header(&post.text);
                let unbound_report = assignment.is_none()
                    && matches!(kind, Some(SwarmPostKind::Done | SwarmPostKind::Report))
                    && me != COORDINATOR
                    && !run.assignments.is_empty();
                let mut validation_to_store = None;
                let mut warning_text = None;
                if me != COORDINATOR
                    && matches!(kind, Some(SwarmPostKind::Done | SwarmPostKind::Report))
                    && let Some(member) = run.swarm.member(&me)
                    && let Some(policy) = &run.swarm.policy
                    && let Some(contract) = policy.effective_contract(Some(&member.provider), None)
                    && should_validate_contract(&contract)
                {
                    let (_effective, result) = contract.validate_and_apply(body);
                    if !result.valid {
                        if contract.strict {
                            let mut details = result.warnings.clone();
                            if details.is_empty() && !result.missing_fields.is_empty() {
                                details.push(format!("missing required fields: {}", result.missing_fields.join(", ")));
                            }
                            return Err(IdeError::invalid(format!(
                                "Return contract validation failed (strict mode): {}. Fix and repost.",
                                details.join("; ")
                            )));
                        }
                        let detail = if !result.warnings.is_empty() {
                            result.warnings.join("; ")
                        } else if !result.missing_fields.is_empty() {
                            format!("missing required fields: {}", result.missing_fields.join(", "))
                        } else {
                            "return contract not satisfied".to_owned()
                        };
                        warning_text = Some(detail);
                    }
                    validation_to_store = Some(result);
                }
                let names = run.swarm.names();
                let unknown: Vec<_> = post
                    .mentions
                    .iter()
                    .filter(|m| *m != "all" && !names.iter().any(|n| n == *m || in_group(n, m)))
                    .cloned()
                    .collect();
                post.validation = validation_to_store;
                let seq = self.record_post(run, post, assignment)?;
                if let Some(detail) = warning_text {
                    self.post_locked(
                        run,
                        SYSTEM_AUTHOR,
                        &format!("[warning] {me}'s post #{seq} did not satisfy the return contract: {detail}"),
                    );
                }
                let mut reply = format!("Posted #{seq}.");
                if unbound_report {
                    reply.push_str(" Unbound post. For tracked work, check swarm status and submit with workId and the assigned attempt.");
                }
                if !unknown.is_empty() {
                    reply.push_str(&format!(
                        " No member is called {}: nobody was woken by that. Members: {}.",
                        unknown.iter().map(|u| format!("@{u}")).collect::<Vec<_>>().join(", "),
                        names.join(", ")
                    ));
                }
                if me != COORDINATOR {
                    reply.push_str(" When you have nothing else to do, end your turn.");
                }
                Ok(reply)
            }
            "read_board" => {
                let seq = args.get("seq").and_then(Value::as_u64).map(|n| n as u32);
                let since = args.get("since").and_then(Value::as_u64).map(|n| n as u32);
                let mut runs = self.swarms.runs.lock();
                let run = runs.get_mut(&id).ok_or_else(|| IdeError::not_found("the swarm no longer exists"))?;
                if let Some(target_seq) = seq {
                    let post = run
                        .posts
                        .iter()
                        .find(|p| p.seq == target_seq)
                        .ok_or_else(|| IdeError::not_found(format!("no post #{target_seq} on the board")))?;
                    let text = format_full_post(post);
                    if let Some(m) = run.swarm.member_mut(&me)
                        && target_seq > m.read_seq
                    {
                        m.read_seq = target_seq;
                        self.swarms.save_state(&run.swarm);
                        self.emit_swarm(&run.swarm);
                    }
                    return Ok(text);
                }
                let read = run.swarm.member(&me).map_or(0, |m| m.read_seq);
                let from = since.unwrap_or(read);
                let page: Vec<&SwarmPost> = run.posts.iter().filter(|p| p.seq > from).take(READ_LIMIT).collect();
                let more = run.posts.iter().filter(|p| p.seq > from).count() > page.len();
                let last = page.last().map(|p| p.seq);
                let text = if page.is_empty() {
                    format!("No posts after #{from}. The board is at #{}.", run.swarm.head)
                } else {
                    let mut text = format_board_posts(&page);
                    if more {
                        text.push_str(&format!("\nMore posts follow: read_board{{since: {}}}.", last.unwrap_or(from)));
                    }
                    text
                };
                if let Some(last) = last
                    && let Some(m) = run.swarm.member_mut(&me)
                    && last > m.read_seq
                {
                    m.read_seq = last;
                    self.swarms.save_state(&run.swarm);
                    self.emit_swarm(&run.swarm);
                }
                Ok(text)
            }
            "swarm" => {
                let action = str_arg("action").unwrap_or_else(|| "status".into());
                match action.as_str() {
                    "status" => Ok(self.swarm_status_text(&id)),
                    "pdca" => self.pdca_tool(&seat, task_id, args).await,
                    "track" => self.track_swarm_work(&id, &me, &args),
                    "guide" if seat.is_coordinator() => {
                        let runs = self.swarms.runs.lock();
                        let run = runs.get(&id).ok_or_else(|| IdeError::not_found("the swarm no longer exists"))?;
                        Ok(run.swarm.guide())
                    }
                    "guide" => {
                        let (coordinator_id, member) = {
                            let runs = self.swarms.runs.lock();
                            let run = runs.get(&id).ok_or_else(|| IdeError::not_found("the swarm no longer exists"))?;
                            let member =
                                run.swarm.member(&me).cloned().ok_or_else(|| IdeError::not_found("no such member"))?;
                            (run.swarm.coordinator.clone(), member)
                        };
                        let task = self
                            .member_task_handle(task_id, member.window.as_deref())
                            .ok_or_else(|| IdeError::not_found(format!("no task {task_id}")))?
                            .state
                            .lock()
                            .task
                            .clone();
                        let cross_window_project = if member.window.is_some()
                            && !self.is_local_window(member.window.as_deref())
                        {
                            let coord_cwd = self.task(&coordinator_id).ok().map(|h| h.state.lock().task.cwd.0.clone());
                            let same_repo = match coord_cwd {
                                Some(cwd) => {
                                    let cc = git_common_dir(&cwd).await;
                                    cc.is_some() && cc == git_common_dir(&task.cwd.0).await
                                }
                                None => false,
                            };
                            (!same_repo).then(|| {
                                member
                                    .project_name
                                    .clone()
                                    .or_else(|| member.window.clone())
                                    .unwrap_or_else(|| "other window".to_owned())
                            })
                        } else {
                            None
                        };
                        let runs = self.swarms.runs.lock();
                        let run = runs.get(&id).ok_or_else(|| IdeError::not_found("the swarm no longer exists"))?;
                        let rules = member_preface_in(
                            &run.swarm,
                            &me,
                            &member.provider,
                            member.boss(),
                            task.branch.as_deref(),
                            member.workspace,
                            member.machine_label.as_deref(),
                            cross_window_project.as_deref(),
                        );
                        let brief = member.brief_seq.and_then(|seq| run.posts.iter().find(|p| p.seq == seq));
                        Ok(format!("{rules}\n{}", brief.map_or("Read the board for your assignment.", |p| &p.text)))
                    }
                    "agents" => Ok(self.swarm_agents_text(&id)),
                    // `plan` is what a coordinator used to the propose-first flow may still call.
                    "add" | "plan" => {
                        let mut members = parse_members(&args)?;
                        self.apply_machine_request(&id, &mut members)?;
                        self.validate_members(&id, &me, &members)?;
                        let title = str_arg("title")
                            .filter(|t| me == COORDINATOR && !t.trim().is_empty())
                            .map(|t| t.trim().chars().take(80).collect());
                        let placed = self.add_members(&id, &me, members, title).await?;
                        let names = placed
                            .iter()
                            .map(|(name, at)| match at {
                                Some(at) if at != LOCAL_HANDLE => format!("{name} (on {at})"),
                                Some(_) => name.clone(),
                                None => format!("{name} (waiting for a free place)"),
                            })
                            .collect::<Vec<_>>()
                            .join(", ");
                        Ok(if me == COORDINATOR {
                            format!(
                                "Added {names}; they are starting with their briefs (on the board). Record the assignments with swarm track, then tell the user in a line who does what, then end your turn: you are woken when someone mentions you or when every member has stopped."
                            )
                        } else {
                            format!(
                                "Added {names} as your helpers; they report to you. End your turn when you have nothing else to do: you are woken when they mention you."
                            )
                        })
                    }
                    "remove" => {
                        let name = str_arg("name").ok_or_else(|| IdeError::invalid("`name` is required"))?;
                        if me != COORDINATOR {
                            let runs = self.swarms.runs.lock();
                            let own = runs
                                .get(&id)
                                .and_then(|r| r.swarm.member(&name))
                                .is_some_and(|m| m.parent.as_deref() == Some(me.as_str()));
                            if !own {
                                return Err(IdeError::invalid("you can remove only the helpers you added"));
                            }
                        }
                        self.swarm_remove_member(&id, &name)?;
                        Ok(format!("Removed {name}. Its task and branch stay for the user."))
                    }
                    other => Err(IdeError::invalid(format!(
                        "unknown action {other}: use add, track, pdca, status, remove, agents or guide"
                    ))),
                }
            }
            other => Err(IdeError::invalid(format!("unknown swarm tool {other}"))),
        }
    }

    fn swarm_status_text(&self, id: &str) -> String {
        let (title, mode, state, head, members, work_json, pdca) = {
            let runs = self.swarms.runs.lock();
            let Some(run) = runs.get(id) else { return "The swarm no longer exists.".into() };
            let work_json = (!run.assignments.is_empty()).then(|| json!(run.assignments));
            (
                run.swarm.title.clone(),
                run.swarm.mode,
                run.swarm.state,
                run.swarm.head,
                run.swarm.members.clone(),
                work_json,
                run.swarm.pdca_status(),
            )
        };
        let mut lines = vec![format!("Swarm \"{title}\" ({mode:?}): {state:?}, board at #{head}.")];
        for m in &members {
            let view = m.task.as_deref().and_then(|t| self.member_task_view(t, m.window.as_deref()));
            let state = match (&view, m.removed) {
                (_, true) => "removed".to_owned(),
                (None, _) if m.queued => "waiting for a free place on a machine".to_owned(),
                (None, _) => "starting".to_owned(),
                (Some(v), _) => match v.status {
                    AgentStatus::Starting | AgentStatus::Running => "working".to_owned(),
                    AgentStatus::NeedsInput => "waiting for the user's approval".to_owned(),
                    AgentStatus::Failed => format!("failed: {}", v.error.clone().unwrap_or_default()),
                    AgentStatus::Limited => "usage limit reached".to_owned(),
                    AgentStatus::Archived => "archived".to_owned(),
                    AgentStatus::Ready => "waiting".to_owned(),
                },
            };
            let mut branch = view.and_then(|v| v.branch).map(|b| format!(", branch {b}")).unwrap_or_default();
            if let Some(label) = &m.machine_label {
                branch.push_str(&format!(", on {label}"));
            }
            if let Some(win) = &m.window {
                let label = m.project_name.as_deref().unwrap_or(win);
                branch.push_str(&format!(", in window {win} ({label})"));
            }
            lines.push(format!(
                "- {} ({}{}{}{}): {state}; read up to #{}, last post #{}",
                m.name,
                m.provider,
                m.model.as_deref().map(|x| format!(" · {x}")).unwrap_or_default(),
                m.effort.as_deref().map(|x| format!(" · effort {x}")).unwrap_or_default(),
                branch,
                m.read_seq,
                m.post_seq
            ));
        }
        if let Some(pdca) = pdca {
            lines.push(pdca);
        }
        if let Some(work) = work_json {
            lines.push(format!("Tracked work: {work}"));
        }
        lines.join("\n")
    }

    fn swarm_agents_text(&self, id: &str) -> String {
        let policy = self.swarms.runs.lock().get(id).and_then(|r| r.swarm.policy.clone());
        let mut lines = vec!["Agents a member can use (`agent` is the id):".to_owned()];
        for p in self.providers() {
            if !p.installed {
                continue;
            }
            if let Some(policy) = &policy
                && !policy.is_provider_allowed(&p.id)
            {
                continue;
            }
            let models: Vec<String> = self
                .shared
                .known_config(&p.id)
                .iter()
                .find(|o| o.category.as_deref() == Some("model"))
                .map(|o| o.values.iter().map(|v| v.value.clone()).collect())
                .unwrap_or_default();
            let configured_model = policy
                .as_ref()
                .and_then(|pol| pol.rule_for(&p.id))
                .and_then(|r| r.model.as_deref())
                .map(|m| format!("; configured model: {m}"))
                .unwrap_or_default();
            let models = if models.is_empty() { String::new() } else { format!("; models: {}", models.join(", ")) };
            let efforts: Vec<String> = self
                .shared
                .session_config(&p.id, &[])
                .iter()
                .find(|o| is_effort_option(o))
                .map(|o| o.values.iter().map(|v| v.value.clone()).collect())
                .unwrap_or_default();
            let efforts = if efforts.is_empty() { String::new() } else { format!("; efforts: {}", efforts.join(", ")) };
            lines.push(format!("- {} ({}){configured_model}{models}{efforts}", p.id, p.name));
        }
        let settings = self.swarm_settings();
        let busy = self.busy_by_machine();
        let here = settings.machine(SWARM_LOCAL_MACHINE);
        lines.push("Machines a member can run on (`machine`):".to_owned());
        let room = |enabled: bool, parallel: u32, busy: usize| {
            if enabled {
                format!("{} of {parallel} places free", (parallel as usize).saturating_sub(busy))
            } else {
                "turned off".to_owned()
            }
        };
        lines.push(format!(
            "- {LOCAL_HANDLE}: {}",
            room(here.enabled, here.parallel, busy.get(&None).copied().unwrap_or(0))
        ));
        for m in self.machines().map(|m| m.list()).unwrap_or_default() {
            let ms = settings.machine(&m.id);
            if !ms.enabled {
                continue;
            }
            lines.push(format!(
                "- {} ({}): {}; its agents are checked when a member is added",
                m.handle(),
                m.label,
                room(true, ms.parallel, busy.get(&Some(m.id.clone())).copied().unwrap_or(0))
            ));
        }
        if let Some((current_window, dispatcher)) = self.attached_dispatcher() {
            let windows: Vec<_> =
                dispatcher.list_windows(Some(&current_window)).into_iter().filter(|w| w.trusted && !w.light).collect();
            if !windows.is_empty() {
                lines.push(
                    "Open windows a member can run in (`window`, by label, project name, or root path):".to_owned(),
                );
                for w in windows {
                    let current = if w.current { " (current)" } else { "" };
                    lines.push(format!("- {} ({}; {}){current}", w.window, w.project_name, w.project_root.0.display()));
                }
            }
        }
        lines.join("\n")
    }

    /// Drops the swarm a deleted coordinator task held, with its board, or takes a deleted
    /// member off its swarm as [`Self::swarm_remove_member`] does.
    pub(crate) fn forget_swarm_of(&self, task: &AgentTask) {
        let Some(seat) = task.swarm.as_deref() else { return };
        if !seat.is_coordinator() {
            let holds_seat = self
                .swarms
                .runs
                .lock()
                .get(&seat.swarm_id)
                .and_then(|r| r.swarm.member(&seat.member))
                .is_some_and(|m| !m.removed && m.task.as_deref() == Some(task.id.as_str()));
            if holds_seat && let Err(e) = self.swarm_remove_member(&seat.swarm_id, &seat.member) {
                tracing::debug!("taking deleted swarm member {} off: {e}", seat.member);
            }
            return;
        }
        if self.swarms.runs.lock().remove(&seat.swarm_id).is_some() {
            let _ = std::fs::remove_dir_all(self.swarms.folder(&seat.swarm_id));
            self.shared.emit(crate::AgentEvent::SwarmRemoved { swarm: seat.swarm_id.clone() });
        }
    }
}

/// A machine members may run on, as Settings and the composer show it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct SwarmMachineInfo {
    /// [`SWARM_LOCAL_MACHINE`] for this computer, else the SSH configuration's id.
    pub id: String,
    pub label: String,
    /// How the coordinator and `@` name it.
    pub handle: String,
    pub enabled: bool,
    pub parallel: u32,
    /// Members working there now.
    pub working: u32,
}

/// A machine as the scheduler sees it for one member.
#[derive(Clone, Debug)]
pub(crate) struct Slot {
    /// `None` for this computer.
    pub machine: Option<crate::machines::Machine>,
    pub enabled: bool,
    pub parallel: usize,
    /// Members working there now.
    pub busy: usize,
    /// The member's agent is there and allowed.
    pub fits: bool,
}

fn slot_label(slot: &Slot) -> String {
    slot.machine.as_ref().map_or_else(|| "this computer".to_owned(), |m| m.label.clone())
}

/// Where a member goes among `slots` (this computer first): `want`'s machine, or with `None` this
/// computer while it has room (nothing to copy), else the machine with the most room that has the
/// agent. `Ok(None)`: it waits for a free place; `Err`: it
/// can't run where asked, or anywhere.
pub(crate) fn place(want: Option<&str>, slots: &[Slot]) -> Result<Option<usize>, String> {
    let free = |i: usize| slots[i].busy < slots[i].parallel;
    match want {
        Some(want) => {
            let i = slots
                .iter()
                .position(|s| s.machine.as_ref().map_or(want == LOCAL_HANDLE, |m| m.id == want))
                .ok_or_else(|| format!("no machine {want}"))?;
            let slot = &slots[i];
            if !slot.enabled {
                return Err(format!("{} is turned off for swarms in Settings › Agents › Swarm", slot_label(slot)));
            }
            if !slot.fits {
                return Err(format!("this agent is not installed on {}, or not allowed there", slot_label(slot)));
            }
            Ok(free(i).then_some(i))
        }
        None => {
            let fit: Vec<usize> = (0..slots.len()).filter(|&i| slots[i].enabled && slots[i].fits).collect();
            if fit.is_empty() {
                return Err("no machine turned on for swarms has this agent".into());
            }
            if slots[0].machine.is_none() && fit.contains(&0) && free(0) {
                return Ok(Some(0));
            }
            Ok(fit
                .into_iter()
                .filter(|&i| free(i))
                .max_by_key(|&i| (slots[i].parallel - slots[i].busy, std::cmp::Reverse(i))))
        }
    }
}

/// Filled in with the member's branch right before its first message goes out.
pub(crate) const BRANCH_PLACEHOLDER: &str = "\u{1}branch\u{1}";

pub(crate) fn fill_branch(preface: &str, branch: Option<&str>) -> String {
    preface.replace(BRANCH_PLACEHOLDER, branch.unwrap_or("your branch"))
}

/// The option that sets how hard the agent thinks.
fn is_effort_option(o: &crate::AgentConfigOption) -> bool {
    o.category.as_deref() == Some("thought_level") || matches!(o.id.as_str(), "effort" | "reasoning_effort")
}

fn parse_members(args: &Value) -> IdeResult<Vec<NewMember>> {
    let list = args.get("members").and_then(Value::as_array).ok_or_else(|| {
        IdeError::invalid("`members` is required: [{name, owns, brief, agent?, model?, effort?, workspace?}]")
    })?;
    list.iter()
        .map(|m| {
            let s = |k: &str| m.get(k).and_then(Value::as_str).map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
            let workspace = match s("workspace").as_deref() {
                None | Some("own" | "worktree" | "branch" | "clone") => SwarmWorkspace::Own,
                Some("shared" | "share") => SwarmWorkspace::Shared,
                Some("scratch") => SwarmWorkspace::Scratch,
                Some(other) => {
                    return Err(IdeError::invalid(format!("unknown workspace {other}: use own, shared or scratch")));
                }
            };
            Ok(NewMember {
                name: s("name").unwrap_or_default().to_lowercase(),
                owns: s("owns").unwrap_or_default(),
                brief: s("brief").unwrap_or_default(),
                provider: s("agent").or_else(|| s("provider")),
                model: s("model"),
                effort: s("effort"),
                workspace,
                machine: s("machine"),
                window: s("window"),
            })
        })
        .collect()
}

/// The tools of the private Swarm endpoint.
pub fn tool_schemas() -> Vec<(&'static str, &'static str, Value, bool)> {
    let member = json!({
        "type": "object",
        "properties": {
            "name": { "type": "string", "description": "Role name: lowercase letters, digits and dashes (api, docs, reviewer)" },
            "owns": { "type": "string", "description": "One line: the files, module or question it owns" },
            "brief": { "type": "string", "description": "Everything the member knows about its job: what it owns, what it must not touch, the facts it needs, what done means and whom to tell" },
            "agent": { "type": "string", "description": "Agent id from swarm{action:\"agents\"}; your own agent when omitted" },
            "model": { "type": "string", "description": "Model for that agent; its default when omitted" },
            "effort": { "type": "string", "description": "Thinking effort for that agent, such as low, medium, high; its default when omitted. Set it only when the user asks for one" },
            "workspace": { "type": "string", "enum": ["own", "shared", "scratch"], "description": "scratch: a private folder with no Git transfer for web research and tasks independent of the project; own: a worktree on its own branch (members who change files, the default); shared: the coordinator's folder (readers and reviewers)" },
            "machine": { "type": "string", "description": "Where it runs: this-computer, a machine from swarm{action:\"agents\"}, or auto (the default: this computer while it has room, else the machine with the most room)" },
            "window": { "type": "string", "description": "Target open IDE window (label, project name, or root path) from swarm{action:\"agents\"}; this window when omitted" }
        },
        "required": ["name", "brief"]
    });
    vec![
        (
            "swarm",
            "Manage the swarm this task belongs to. `add` starts members right away, each with its brief (the coordinator adds members; a member adds helpers that report to it); `remove` takes one off (a member removes only its own helpers); `status` lists members and tracked work with attempt, reportSeq and cancelled; `agents` lists the agents, models, machines and open windows a member can use; `guide` repeats how a swarm works. When PDCA is enabled, only the coordinator may use `pdca` to advance the current round and phase. Use `status` to see what is due.",
            json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["add", "track", "pdca", "status", "remove", "agents", "guide"] },
                    "round": {"type":"integer","minimum":1,"description":"pdca: current round from status or completed round for retryMemory."},
                    "phase": {"type":"string","enum":["plan","do","check","act"],"description":"pdca: submit the current phase with only its fields."},
                    "plan": {"type":"string","description":"plan: scope, work breakdown, acceptance and changes since last round"},
                    "execution": {"type":"string","description":"do: assignments, changes and evidence after closing tracked work"},
                    "verification": {"type":"string","description":"check: integrated verification, failures and gaps"},
                    "improvement": {"type":"string","description":"act: reusable lesson for shared project Memory"},
                    "conclusion": {"type":"string","description":"act: conclusion against acceptance criteria"},
                    "decision": {"type":"string","enum":["continue","finish"],"description":"act: requested next step, subject to limits"},
                    "feedback": {"type":"string","description":"act: feedback for replanning, required to continue"},
                    "retryMemory": {"type":"boolean","description":"pdca: send true with round to retry saving a completed Act without advancing"},
                    "items": {"type":"array","description":"track (coordinator): upsert entire work items by stable id. waitingOn names a member.","items":{
                        "type":"object","required":["id","thread","title","owner","state"],
                        "properties":{"id":{"type":"string"},"thread":{"type":"string"},"title":{"type":"string"},
                        "owner":{"type":"string"},"state":{"type":"string","enum":["planned","running","inReview","blocked","done"]},
                        "summary":{"type":"string"},"waitingOn":{"type":"string"},
                        "attempt":{"type":"integer","description":"Send the current attempt from status on updates. Required for done or reassign. Reassign or cancel if the owner left."},
                        "reassign":{"type":"boolean","description":"Start a fresh attempt even with the same owner."},
                        "cancelled":{"type":"boolean","description":"Close without acceptance. Use state done and explain why in summary."}}}},
                    "title": { "type": "string", "description": "add (coordinator): names the swarm, a few words the user will recognize" },
                    "members": { "type": "array", "items": member, "description": "add: the members" },
                    "name": { "type": "string", "description": "remove: the member" }
                },
                "required": ["action"]
            }),
            false,
        ),
        (
            "post_message",
            "Post on the swarm's board. `@name` wakes that member, `@all` everyone, `@tester` the tester-N group; mention only who must act next. Cite earlier posts by number (#12).",
            json!({
                "type": "object",
                "properties": {
                    "text": { "type": "string" },
                    "workId": { "type": "string", "description": "For a tracked [report] or [done], supply this item id and its attempt together." },
                    "attempt": { "type": "integer", "description": "The attempt from swarm status when assigned. One report per attempt." }
                },
                "required": ["text"]
            }),
            false,
        ),
        (
            "read_board",
            "Read the swarm's board: unread posts, posts after `since`, or a single full post by `seq`.",
            json!({
                "type": "object",
                "properties": {
                    "since": { "type": "integer", "description": "Read the posts after this number" },
                    "seq": { "type": "integer", "description": "Read a single post #seq in full without truncation" }
                }
            }),
            true,
        ),
    ]
}

/// A folder under `dir` for the swarms of the project whose tasks are kept in `store_dir`.
pub(crate) fn dir_for(store_dir: &Path) -> PathBuf {
    store_dir.join("swarms")
}

async fn git_common_dir(dir: &Path) -> Option<PathBuf> {
    let out = run_git_with_input(dir, &["rev-parse", "--path-format=absolute", "--git-common-dir"], None).await.ok()?;
    let raw = String::from_utf8_lossy(&out).trim().to_owned();
    if raw.is_empty() {
        return None;
    }
    let path = PathBuf::from(raw);
    Some(dunce::canonicalize(&path).unwrap_or(path))
}

async fn run_git_with_input(dir: &Path, args: &[&str], input: Option<&[u8]>) -> IdeResult<Vec<u8>> {
    use tokio::io::AsyncWriteExt as _;
    let mut cmd = tokio::process::Command::new("git");
    ide_core::process::prepare(cmd.as_std_mut());
    cmd.arg("-C").arg(dir).args(args).env("GIT_TERMINAL_PROMPT", "0");
    let out = if let Some(bytes) = input {
        cmd.stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = cmd.spawn()?;
        let mut stdin = child.stdin.take().expect("piped stdin");
        let write = async move { stdin.write_all(bytes).await };
        let (written, output) = tokio::join!(write, child.wait_with_output());
        let output = output?;
        if output.status.success() {
            written?;
        }
        output
    } else {
        cmd.stdin(std::process::Stdio::null()).output().await?
    };
    if out.status.success() {
        Ok(out.stdout)
    } else {
        Err(IdeError::internal(format!(
            "git {}: {}",
            args.first().copied().unwrap_or_default(),
            String::from_utf8_lossy(&out.stderr).trim()
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn post(seq: u32, author: &str, text: &str) -> SwarmPost {
        SwarmPost {
            seq,
            author: author.into(),
            text: text.into(),
            time_ms: 0.0,
            mentions: mentions(text),
            work_items: Vec::new(),
            kind: parse_post_kind(text),
            validation: None,
        }
    }

    fn member(name: &str) -> SwarmMember {
        SwarmMember {
            name: name.into(),
            task: Some(format!("task-{name}")),
            provider: "claude".into(),
            model: None,
            effort: None,
            workspace: SwarmWorkspace::Own,
            owns: String::new(),
            brief_seq: None,
            read_seq: 0,
            woken_seq: 0,
            post_seq: 0,
            removed: false,
            parent: None,
            want: None,
            machine: None,
            machine_label: None,
            queued: false,
            window: None,
            project_name: None,
        }
    }

    fn slot(machine: Option<&str>, parallel: usize, busy: usize, fits: bool) -> Slot {
        Slot {
            machine: machine.map(|id| crate::machines::Machine { id: id.into(), label: id.to_uppercase() }),
            enabled: true,
            parallel,
            busy,
            fits,
        }
    }

    #[test]
    fn a_member_goes_to_this_computer_first_then_where_there_is_most_room() {
        let slots = [slot(None, 4, 3, true), slot(Some("b1"), 8, 1, true), slot(Some("gpu"), 8, 2, false)];
        assert_eq!(place(None, &slots), Ok(Some(0)), "this computer while it has room");
        let slots = [slot(None, 2, 2, true), slot(Some("b1"), 4, 3, true), slot(Some("b2"), 4, 1, true)];
        assert_eq!(place(None, &slots), Ok(Some(2)), "then the machine with the most room");
        let slots = [slot(None, 2, 0, false), slot(Some("b1"), 4, 1, true)];
        assert_eq!(place(None, &slots), Ok(Some(1)), "an agent this computer may not run goes elsewhere");
        let full = [slot(None, 2, 2, true), slot(Some("b1"), 1, 1, true)];
        assert_eq!(place(None, &full), Ok(None), "everything full: it waits");
        let none = [slot(None, 2, 0, false), slot(Some("b1"), 1, 0, false)];
        assert!(place(None, &none).is_err(), "no machine has the agent");
    }

    #[test]
    fn a_member_asked_for_a_machine_waits_there_or_says_why_it_cannot() {
        let mut slots = vec![slot(None, 4, 0, true), slot(Some("b1"), 1, 1, true), slot(Some("gpu"), 2, 0, false)];
        assert_eq!(place(Some("b1"), &slots), Ok(None), "full: it waits for b1");
        assert_eq!(place(Some(LOCAL_HANDLE), &slots), Ok(Some(0)));
        assert!(place(Some("gpu"), &slots).unwrap_err().contains("not installed on GPU"));
        slots[1].enabled = false;
        assert!(place(Some("b1"), &slots).unwrap_err().contains("turned off"));
        assert!(place(Some("nope"), &slots).is_err());
    }

    #[test]
    fn mentions_are_names_after_a_non_word_character() {
        assert_eq!(mentions("@api please, then @reviewer."), ["api", "reviewer"]);
        assert_eq!(mentions("mail me at a@b.com"), Vec::<String>::new());
        assert_eq!(mentions("@all @API @api"), ["all", "api"]);
        assert_eq!(mentions("(@tester-2) and @web-"), ["tester-2", "web"]);
        assert_eq!(mentions("@"), Vec::<String>::new());
    }

    #[test]
    fn a_group_mention_reaches_its_numbered_members() {
        let p = post(1, "coordinator", "@tester run them");
        assert!(addressed_to(&p, "tester-1"));
        assert!(addressed_to(&p, "tester"));
        assert!(!addressed_to(&p, "tester-x"));
        assert!(!addressed_to(&p, "testers-1"));
        assert!(addressed_to(&post(2, "x", "@all go"), "web"));
    }

    #[test]
    fn a_post_wakes_a_member_once_and_never_its_author() {
        let posts = vec![post(1, "coordinator", "@api build it"), post(2, "api", "@api note to self")];
        let mut m = member("api");
        assert_eq!(wake_trigger(&m, &posts).map(|p| p.seq), Some(1));
        m.woken_seq = 1;
        assert!(wake_trigger(&m, &posts).is_none(), "its own post does not wake it");
        let mut web = member("web");
        assert!(wake_trigger(&web, &posts).is_none());
        web.read_seq = 5;
        let later = vec![post(4, "api", "@web done")];
        assert!(wake_trigger(&web, &later).is_none(), "already read");
    }

    #[test]
    fn a_stall_is_reported_once_per_actionable_work_update() {
        let mut posts = vec![post(1, "api", "Finished my part")];
        assert!(stall_notice(&posts).is_none());
        let update = |seq, state, waiting_on| {
            let mut p = post(seq, COORDINATOR, "Review");
            p.work_items = vec![SwarmWorkItem {
                id: "review".into(),
                title: "Review".into(),
                thread: "API".into(),
                owner: "api".into(),
                summary: String::new(),
                state,
                waiting_on,
            }];
            p
        };
        posts.push(update(2, SwarmWorkState::InReview, None));
        let notice = stall_notice(&posts).unwrap();
        assert!(notice.contains("#2"));
        posts.push(post(3, SYSTEM_AUTHOR, &notice));
        posts.push(post(4, COORDINATOR, "Waiting for review"));
        assert!(stall_notice(&posts).is_none());
        posts.push(update(5, SwarmWorkState::Blocked, None));
        assert!(stall_notice(&posts).is_none(), "waiting for the user or an external event");
        posts.push(update(6, SwarmWorkState::Blocked, Some("tester".into())));
        assert!(stall_notice(&posts).unwrap().contains("#6"));
        posts.push(update(7, SwarmWorkState::Done, None));
        assert!(stall_notice(&posts).is_none());
    }

    #[test]
    fn member_names_are_lowercase_roles() {
        assert!(valid_name("api"));
        assert!(valid_name("tester-2"));
        assert!(valid_name("db_migrations"));
        for bad in ["", "Api", "1api", "api-", "all", "coordinator", "you", "a b", "x".repeat(33).as_str()] {
            assert!(!valid_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn members_parse_from_the_tool_arguments() {
        let args = json!({ "members": [
            { "name": "API", "brief": "build", "agent": "codex", "workspace": "worktree" },
            { "name": "reviewer", "brief": "review", "workspace": "shared", "model": "opus", "effort": "high", "window": "backend" }
        ]});
        let members = parse_members(&args).unwrap();
        assert_eq!(members[0].name, "api");
        assert_eq!(members[0].provider.as_deref(), Some("codex"));
        assert_eq!(members[0].workspace, SwarmWorkspace::Own);
        assert_eq!(members[0].window, None);
        assert_eq!(members[1].workspace, SwarmWorkspace::Shared);
        assert_eq!(members[1].model.as_deref(), Some("opus"));
        assert_eq!(members[1].window.as_deref(), Some("backend"));
        assert_eq!(members[1].effort.as_deref(), Some("high"));
        assert_eq!(members[0].effort, None);
        assert!(parse_members(&json!({ "members": [{ "name": "a", "brief": "b", "workspace": "cloud" }] })).is_err());
    }

    #[test]
    fn cross_window_preface_explains_separate_repository() {
        let swarm = AgentSwarm {
            version: SWARM_SCHEMA_VERSION,
            id: "s".into(),
            title: "Cross".into(),
            coordinator: "c".into(),
            project_root: None,
            state: SwarmState::Running,
            mode: SwarmMode::Blackboard,
            policy: None,
            pdca: None,
            created_ms: 0.0,
            head: 0,
            members: vec![member("coordinator"), member("be")],
        };
        let cross = member_preface_in(
            &swarm,
            "be",
            "claude",
            "coordinator",
            None,
            SwarmWorkspace::Shared,
            None,
            Some("backend"),
        );
        assert!(cross.contains("backend"), "{cross}");
        assert!(cross.contains("separate repository"), "{cross}");
        assert!(!cross.contains("swarm/heads/<branch>"), "{cross}");
        let scratch = member_preface_in(
            &swarm,
            "be",
            "claude",
            "coordinator",
            None,
            SwarmWorkspace::Scratch,
            None,
            Some("backend"),
        );
        assert!(scratch.contains("private working folder"), "{scratch}");
    }

    #[test]
    fn the_member_preface_names_its_branch_and_roster() {
        let swarm = AgentSwarm {
            version: SWARM_SCHEMA_VERSION,
            id: "s".into(),
            title: "OAuth".into(),
            coordinator: "c".into(),
            project_root: None,
            state: SwarmState::Running,
            mode: SwarmMode::Blackboard,
            policy: None,
            pdca: None,
            created_ms: 0.0,
            head: 0,
            members: vec![member("coordinator"), member("api")],
        };
        let text = fill_branch(
            &member_preface(
                &swarm,
                "api",
                "claude",
                "coordinator",
                Some(BRANCH_PLACEHOLDER),
                SwarmWorkspace::Own,
                None,
            ),
            Some("agent/api"),
        );
        assert!(text.contains("[ThoughtWorks swarm]"));
        assert!(text.contains("ThoughtWorksSwarm"));
        assert!(text.contains("You are \"api\""));
        assert!(text.contains("Members: coordinator, api."));
        assert!(text.contains("branch `agent/api`"));
        assert!(text.contains("swarm/heads/<branch>"));
        let shared = member_preface(&swarm, "api-1", "claude", "api", None, SwarmWorkspace::Shared, None);
        assert!(shared.contains("You report to api."));
        assert!(shared.contains("`@api [done]"));
        assert!(shared.contains("coordinator's folder"));
        assert!(shared.contains("swarm/heads/<branch>"));
    }

    #[test]
    fn parse_post_kind_handles_mentions_and_tags() {
        assert_eq!(parse_post_kind("[done] all set"), Some(SwarmPostKind::Done));
        assert_eq!(parse_post_kind("@coordinator [done] finished"), Some(SwarmPostKind::Done));
        assert_eq!(parse_post_kind("@api @reviewer [report] findings"), Some(SwarmPostKind::Report));
        assert_eq!(parse_post_kind("@boss: [blocked] waiting for key"), Some(SwarmPostKind::Blocked));
        assert_eq!(parse_post_kind("@coordinator [error] failed"), Some(SwarmPostKind::Error));
        assert_eq!(parse_post_kind("@coordinator [silent] ended"), Some(SwarmPostKind::Silent));
        assert_eq!(parse_post_kind("@coordinator [stall] idle"), Some(SwarmPostKind::Stall));
        assert_eq!(parse_post_kind("@coordinator [Done] mixed case"), Some(SwarmPostKind::Done));
        assert_eq!(parse_post_kind("@api please review"), None);
        assert_eq!(parse_post_kind("mentions [done] in the middle"), None);
        assert_eq!(parse_post_kind("[warning] non-strict notice"), None);
    }

    #[test]
    fn conductor_mentions_restrict_peers_and_all() {
        let mut helper = member("api-1");
        helper.parent = Some("api".into());
        let swarm = AgentSwarm {
            version: SWARM_SCHEMA_VERSION,
            id: "s".into(),
            title: "Conductor".into(),
            coordinator: "c".into(),
            project_root: None,
            state: SwarmState::Running,
            mode: SwarmMode::Conductor,
            policy: None,
            pdca: None,
            created_ms: 0.0,
            head: 0,
            members: vec![member("coordinator"), member("api"), member("web"), helper],
        };
        assert!(validate_conductor_mentions(&swarm, "coordinator", &["all".into(), "web".into()]).is_ok());
        assert!(validate_conductor_mentions(&swarm, "api", &["coordinator".into()]).is_ok());
        assert!(validate_conductor_mentions(&swarm, "api", &["api-1".into()]).is_ok());
        assert!(validate_conductor_mentions(&swarm, "api-1", &["api".into(), "coordinator".into()]).is_ok());

        let err_peer = validate_conductor_mentions(&swarm, "api", &["web".into()]).unwrap_err();
        assert!(err_peer.message.contains("conductor 模式：只能 @coordinator"), "{err_peer:?}");
        let err_all = validate_conductor_mentions(&swarm, "api", &["all".into()]).unwrap_err();
        assert!(err_all.message.contains("conductor 模式：只能 @coordinator"), "{err_all:?}");
        let err_helper_peer = validate_conductor_mentions(&swarm, "api-1", &["web".into()]).unwrap_err();
        assert!(err_helper_peer.message.contains("conductor 模式：只能 @api"), "{err_helper_peer:?}");
    }

    #[test]
    fn load_migrates_legacy_state_and_board_authors_atomically() {
        let tmp = tempfile::tempdir().unwrap();
        let swarm_dir = tmp.path().join("legacy-1");
        std::fs::create_dir_all(&swarm_dir).unwrap();
        let legacy_state = json!({
            "id": "legacy-1",
            "title": "Old Swarm",
            "coordinator": "task-c",
            "projectRoot": null,
            "state": "running",
            "createdMs": 123.0,
            "head": 2,
            "members": []
        });
        std::fs::write(swarm_dir.join("state.json"), serde_json::to_vec_pretty(&legacy_state).unwrap()).unwrap();
        let legacy_board = format!(
            "{}\n{}\n",
            json!({
                "seq": 1,
                "author": "openidea",
                "text": "@coordinator [silent] api ended its turn without posting.",
                "timeMs": 1.0,
                "mentions": ["coordinator"]
            }),
            json!({
                "seq": 2,
                "author": "api",
                "text": "@coordinator [done] ready",
                "timeMs": 2.0,
                "mentions": ["coordinator"]
            }),
        );
        std::fs::write(swarm_dir.join("board.jsonl"), legacy_board).unwrap();

        let loaded = Swarms::load(tmp.path().to_path_buf());
        let runs = loaded.runs.lock();
        let run = runs.get("legacy-1").unwrap();
        assert_eq!(run.swarm.version, SWARM_SCHEMA_VERSION);
        assert_eq!(run.swarm.mode, SwarmMode::Blackboard);
        assert_eq!(run.posts.len(), 2);
        assert_eq!(run.posts[0].author, SYSTEM_AUTHOR);
        assert_eq!(run.posts[0].kind, Some(SwarmPostKind::Silent));
        assert_eq!(run.posts[1].author, "api");
        assert_eq!(run.posts[1].kind, Some(SwarmPostKind::Done));
        drop(runs);

        // Verify disk files were rewritten cleanly.
        let disk_state: AgentSwarm =
            serde_json::from_slice(&std::fs::read(swarm_dir.join("state.json")).unwrap()).unwrap();
        assert_eq!(disk_state.version, SWARM_SCHEMA_VERSION);
        assert_eq!(disk_state.mode, SwarmMode::Blackboard);
        let disk_board: Vec<SwarmPost> = std::fs::read_to_string(swarm_dir.join("board.jsonl"))
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(disk_board[0].author, SYSTEM_AUTHOR);
        assert_eq!(disk_board[0].kind, Some(SwarmPostKind::Silent));
    }

    pub(super) fn assignment_manager(root: &Path) -> AgentManager {
        let store_dir = root.join("agents/project");
        let dir = dir_for(&store_dir).join("test");
        std::fs::create_dir_all(&dir).unwrap();
        let state = json!({
            "id": "test", "version": SWARM_SCHEMA_VERSION, "title": "test", "coordinator": "task-coordinator",
            "state": "running", "createdMs": 0, "head": 0,
            "members": [member(COORDINATOR), member("api"), member("web")]
        });
        std::fs::write(dir.join("state.json"), state.to_string()).unwrap();
        AgentManager::with_connector(
            crate::AgentPaths {
                project_root: root.to_owned(),
                store_dir,
                worktrees_dir: root.join("worktrees"),
                models_file: root.join("agents/models.json"),
                cli_dir: root.join("agent-cli"),
                catalogs: Arc::default(),
                custom_agents_dir: None,
                home_dir: Some(root.to_owned()),
                env_secrets: None,
            },
            tokio::runtime::Handle::current(),
            Arc::new(|_, _, _, _| Err(std::io::Error::other("board tests never start agents"))),
        )
    }

    pub(super) async fn board_call(mgr: &AgentManager, author: &str, args: Value) -> IdeResult<String> {
        let seat = AgentTaskSwarm { swarm_id: "test".into(), member: author.into() };
        let tool = if args.get("action").is_some() { "swarm" } else { "post_message" };
        mgr.swarm_tool_for_seat(seat, &format!("task-{author}"), tool, args).await
    }

    pub(super) fn track(owner: &str, state: &str) -> Value {
        json!({"action":"track","items":[{"id":"a","thread":"t","title":"task","owner":owner,"state":state}]})
    }

    pub(super) async fn idle_task(manager: &AgentManager) -> String {
        manager
            .create(NewAgentTask {
                provider: "claude".into(),
                prompt: AgentPrompt { text: "test".into(), ..Default::default() },
                idle: true,
                ..Default::default()
            })
            .await
            .unwrap()
            .id
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn coordinator_mentions_never_expand_to_numbered_workers() {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = assignment_manager(tmp.path());
        mgr.swarms.runs.lock().get_mut("test").unwrap().swarm.members.push(member("coordinator-1"));
        board_call(&mgr, "api", json!({"text":"@coordinator progress"})).await.unwrap();
        {
            let mut runs = mgr.swarms.runs.lock();
            let run = runs.get_mut("test").unwrap();
            mgr.change_swarm_mode(run, SwarmMode::Conductor).unwrap();
            assert_eq!(run.swarm.head, 1);
            assert!(run.handoffs.is_empty());
        }
        board_call(&mgr, COORDINATOR, track("api", "running")).await.unwrap();
        board_call(&mgr, "api", json!({"text":"@coordinator [report] tested", "workId":"a","attempt":2}))
            .await
            .unwrap();
        let runs = mgr.swarms.runs.lock();
        let run = &runs["test"];
        let coordinator = run.swarm.member(COORDINATOR).unwrap();
        let worker = run.swarm.member("coordinator-1").unwrap();
        assert_eq!(run.pending(coordinator).unwrap().seq, 1);
        assert!(run.routed(&run.posts[2], coordinator));
        assert!(!addressed_to(&run.posts[2], &worker.name));
        assert!(run.pending(worker).is_none());
        assert!(addressed_to(&post(4, COORDINATOR, "@coordinator-1 next"), &worker.name));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn conductor_handoff_is_per_recipient_and_survives_restart_and_round_trip() {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = assignment_manager(tmp.path());
        let id = idle_task(&mgr).await;
        mgr.task(&id).unwrap().state.lock().task.swarm =
            Some(Box::new(AgentTaskSwarm { swarm_id: "test".into(), member: COORDINATOR.into() }));
        {
            let mut runs = mgr.swarms.runs.lock();
            let run = runs.get_mut("test").unwrap();
            run.swarm.coordinator = id.clone();
            run.swarm.member_mut(COORDINATOR).unwrap().task = Some(id.clone());
            let mut helper = member("qa");
            helper.parent = Some("api".into());
            run.swarm.members.extend([helper, member("qa-1"), member("coordinator-1")]);
        }
        let api = |text| board_call(&mgr, "api", json!({"text":text}));
        api("@web already read").await.unwrap();
        let web = AgentTaskSwarm { swarm_id: "test".into(), member: "web".into() };
        mgr.swarm_tool_for_seat(web.clone(), "task-web", "read_board", json!({"seq":1})).await.unwrap();
        api("@qa mixed group").await.unwrap();
        api("@all old broadcast").await.unwrap();
        board_call(&mgr, "qa", json!({"text":"@api upward"})).await.unwrap();
        let switch = |mode| mgr.set_task_swarm(&id, true, Some(mode), None).unwrap();
        let before = mgr.swarm("test").unwrap().swarm;
        switch(SwarmMode::Conductor);
        assert!(api("@qa blocked group").await.is_err());
        assert!(api("@all new broadcast").await.is_err());
        {
            let runs = mgr.swarms.runs.lock();
            let run = &runs["test"];
            let notice = run.posts.last().unwrap();
            assert_eq!(notice.mentions, [COORDINATOR]);
            assert!(notice.text.contains("qa-1: #2-#3") && notice.text.contains("web: #3"), "{}", notice.text);
            assert!(!notice.text.contains("#1") && !notice.text.contains("mixed group"));
            assert!(run.routed(notice, run.swarm.member(COORDINATOR).unwrap()));
            assert!(!run.routed(notice, run.swarm.member("coordinator-1").unwrap()));
            let qa = run.swarm.member("qa").unwrap();
            assert!(run.routed(&run.posts[1], qa) && run.routed(&run.posts[2], qa));
            assert_eq!(run.pending(run.swarm.member("api").unwrap()).unwrap().seq, 4);
            assert!(run.pending(run.swarm.member("web").unwrap()).is_none());
            assert_eq!(run.swarm.member("web").unwrap().read_seq, 1);
            assert_eq!(run.swarm.head, 5);
        }
        // Restore the old state file to exercise replay after interruption between the writes.
        mgr.swarms.save_state(&before);
        let restored = Swarms::load(mgr.swarms.dir.clone());
        let run = restored.runs.lock().remove("test").unwrap();
        assert_eq!(run.swarm.mode, SwarmMode::Conductor);
        mgr.swarms.runs.lock().insert("test".into(), run);
        switch(SwarmMode::Blackboard);
        {
            let runs = mgr.swarms.runs.lock();
            let run = &runs["test"];
            assert!(run.pending(run.swarm.member("qa-1").unwrap()).is_none());
            assert!(run.pending(run.swarm.member("web").unwrap()).is_none());
        }
        switch(SwarmMode::Conductor);
        assert_eq!(mgr.swarm("test").unwrap().swarm.head, 5);
        let text = mgr.swarm_tool_for_seat(web, "task-web", "read_board", json!({"seq":3})).await.unwrap();
        assert!(text.contains("@all old broadcast"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn failed_handoff_leaves_the_original_mention_pending() {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = assignment_manager(tmp.path());
        board_call(&mgr, "api", json!({"text":"@web next task"})).await.unwrap();
        let path = mgr.swarms.folder("test").join("board.jsonl");
        std::fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(b"{").unwrap();
        let mut runs = mgr.swarms.runs.lock();
        let run = runs.get_mut("test").unwrap();
        let before = run.swarm.clone();
        assert!(mgr.change_swarm_mode(run, SwarmMode::Conductor).is_err());
        assert_eq!(run.swarm, before);
        assert!(run.handoffs.is_empty());
        assert_eq!(run.pending(run.swarm.member("web").unwrap()).unwrap().seq, 1);
    }

    async fn finished_swarm(root: &Path) -> AgentManager {
        let mgr = assignment_manager(root);
        let id = idle_task(&mgr).await;
        {
            let mut runs = mgr.swarms.runs.lock();
            let swarm = &mut runs.get_mut("test").unwrap().swarm;
            swarm.coordinator = id.clone();
            swarm.member_mut(COORDINATOR).unwrap().task = Some(id);
            swarm.state = SwarmState::Done;
            let previous = swarm.member_mut("api").unwrap();
            previous.task = None;
            previous.removed = true;
            mgr.swarms.save_state(swarm);
        }
        mgr
    }

    async fn add_api(mgr: &AgentManager) -> IdeResult<String> {
        let id = mgr.swarm("test")?.swarm.coordinator;
        let seat = AgentTaskSwarm { swarm_id: "test".into(), member: COORDINATOR.into() };
        mgr.swarm_tool_for_seat(seat, &id, "swarm", json!({
            "action":"add", "title":"new title", "members":[{"name":"api","brief":"run checks","workspace":"shared"}]
        })).await
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn failed_brief_does_not_reopen_rename_or_replace_a_removed_member() {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = finished_swarm(tmp.path()).await;
        let dir = mgr.swarms.folder("test");
        let path = dir.join("board.jsonl");
        std::fs::write(&path, b"{").unwrap();
        let disk = std::fs::read(dir.join("state.json")).unwrap();
        let before = mgr.swarm("test").unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        mgr.subscribe_as(
            "",
            Arc::new(move |event| {
                if matches!(event, crate::AgentEvent::Swarm { .. } | crate::AgentEvent::SwarmPost { .. }) {
                    sink.lock().push(event);
                }
            }),
        );
        let err = add_api(&mgr).await.unwrap_err();
        assert!(err.message.contains("repair"), "{err:?}");
        let after = mgr.swarm("test").unwrap();
        assert_eq!(before.swarm, after.swarm);
        assert_eq!(before.posts, after.posts);
        assert_eq!(std::fs::read(dir.join("state.json")).unwrap(), disk);
        assert_eq!(std::fs::read(path).unwrap(), b"{");
        assert!(events.lock().is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn queued_member_recovers_its_brief_and_cursors_immediately_after_add() {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = finished_swarm(tmp.path()).await;
        for i in 0..mgr.swarm_settings().machine(SWARM_LOCAL_MACHINE).parallel {
            let id = idle_task(&mgr).await;
            mgr.task(&id).unwrap().state.lock().busy = true;
            let mut busy = member(&format!("busy-{i}"));
            busy.task = Some(id);
            mgr.swarms.runs.lock().get_mut("test").unwrap().swarm.members.push(busy);
        }
        let reply = add_api(&mgr).await.unwrap();
        assert!(reply.contains("waiting for a free place"), "{reply}");
        let loaded = Swarms::load(mgr.swarms.dir.clone());
        let runs = loaded.runs.lock();
        let run = &runs["test"];
        assert_eq!(run.swarm.state, SwarmState::Running);
        assert_eq!(run.swarm.title, "new title");
        assert_eq!(run.swarm.members.iter().filter(|m| m.name == "api").count(), 1);
        let api = run.swarm.member("api").unwrap();
        assert!(api.queued && !api.removed && api.task.is_none());
        assert_eq!((api.brief_seq, api.read_seq, api.woken_seq), (Some(1), 1, 1));
        assert_eq!(run.posts[0].text, "@api run checks");
        assert!(wake_trigger(api, &run.posts).is_none());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn replay_only_transitions_after_saved_head_and_preserve_stop() {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = assignment_manager(tmp.path());
        let coord = |args| board_call(&mgr, COORDINATOR, args);
        let reload = |saved: &AgentSwarm| {
            mgr.swarms.save_state(saved);
            let restored = Swarms::load(mgr.swarms.dir.clone());
            restored.runs.lock()["test"].swarm.clone()
        };
        let before_close = mgr.swarm("test").unwrap().swarm;
        coord(json!({"text":"[done] complete"})).await.unwrap();
        assert_eq!(reload(&before_close).state, SwarmState::Done);
        let closed = mgr.swarm("test").unwrap().swarm;
        coord(track("api", "running")).await.unwrap();
        let reopened = reload(&closed);
        assert_eq!(reopened.head, 2);
        assert_eq!(reopened.state, SwarmState::Running);
        let historical = AgentSwarm { state: SwarmState::Done, ..reopened };
        assert_eq!(reload(&historical).state, SwarmState::Done);
        let stopped = AgentSwarm { state: SwarmState::Stopped, ..before_close };
        assert_eq!(reload(&stopped).state, SwarmState::Stopped);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn posting_during_a_turn_does_not_consume_pending_mentions() {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = assignment_manager(tmp.path());
        board_call(&mgr, COORDINATOR, track("api", "running")).await.unwrap();
        board_call(&mgr, "web", json!({"text":"@api next task"})).await.unwrap();
        board_call(&mgr, "api", json!({"text":"an ordinary reply"})).await.unwrap();
        board_call(&mgr, "api", json!({"text":"[done] tested","workId":"a","attempt":1})).await.unwrap();
        let mut runs = mgr.swarms.runs.lock();
        let run = runs.get_mut("test").unwrap();
        let brief = run.prepare_post("api", "@helper review", Vec::new());
        mgr.record_post(run, brief, None).unwrap();
        let api = run.swarm.member_mut("api").unwrap();
        assert_eq!(wake_trigger(api, &run.posts).unwrap().seq, 2);
        api.woken_seq = 2;
        assert!(wake_trigger(api, &run.posts).is_none());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn damaged_board_preserves_valid_history_and_rejects_new_posts() {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = assignment_manager(tmp.path());
        board_call(&mgr, COORDINATOR, json!({"text":"start"})).await.unwrap();
        let path = mgr.swarms.folder("test").join("board.jsonl");
        let mut bytes = std::fs::read(&path).unwrap();
        // Legacy complete lines without a final newline are safe to delimit.
        assert_eq!(bytes.pop(), Some(b'\n'));
        std::fs::write(&path, &bytes).unwrap();
        board_call(&mgr, COORDINATOR, json!({"text":"update"})).await.unwrap();
        let mut damaged = std::fs::read(&path).unwrap();
        damaged.extend_from_slice(b"{\"seq\":3,\"text\":\"\xff");
        std::fs::write(&path, &damaged).unwrap();
        let err = board_call(&mgr, COORDINATOR, track("api", "running")).await.unwrap_err();
        assert!(err.message.contains("repair"), "{err:?}");
        assert_eq!(mgr.swarm("test").unwrap().swarm.head, 2);
        let loaded = Swarms::load(mgr.swarms.dir.clone());
        let runs = loaded.runs.lock();
        let run = &runs["test"];
        assert_eq!(run.posts.len(), 2);
        assert!(run.assignments.is_empty());
        let close = run.prepare_post(COORDINATOR, "[done] done", Vec::new());
        assert!(loaded.append_post("test", &BoardEntry { post: &close, assignment: None }).is_err());
        assert_eq!(std::fs::read(path).unwrap(), damaged);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn legacy_work_accepts_bound_reports_without_changing_contract_json() {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = assignment_manager(tmp.path());
        let mut old = post(42, COORDINATOR, "legacy assignment");
        old.work_items.push(serde_json::from_value(track("api", "running")["items"][0].clone()).unwrap());
        let dir = mgr.swarms.folder("test");
        std::fs::write(dir.join("board.jsonl"), format!("{}\n", json!(old))).unwrap();
        let loaded = Swarms::load(mgr.swarms.dir.clone());
        let mut run = loaded.runs.lock().remove("test").unwrap();
        run.swarm.policy = Some(
            serde_json::from_value(json!({
                "defaultReturnContract":{"format":"json","strict":true,"requiredFields":["tests"]}
            }))
            .unwrap(),
        );
        mgr.swarms.runs.lock().insert("test".into(), run);
        let api = |text| board_call(&mgr, "api", json!({"text":text,"workId":"a","attempt":42}));
        let err = api("[report] {}").await.unwrap_err();
        assert!(err.message.contains("tests"), "{err:?}");
        let text = r#"@coordinator [report] {"tests":"green"}"#;
        api(text).await.unwrap();
        let board = mgr.swarm("test").unwrap();
        assert_eq!(board.swarm.head, 43);
        assert_eq!(board.posts[1].text, text);
        assert!(board.posts[1].validation.as_ref().unwrap().valid);
        assert!(json!(board.posts[1]).get("assignment").is_none());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn reports_belong_to_one_attempt_and_survive_restart() {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = assignment_manager(tmp.path());
        let report = |attempt| json!({"text":"@coordinator [report] tested","workId":"a","attempt":attempt});
        let coord = |args| board_call(&mgr, COORDINATOR, args);
        let api = |args| board_call(&mgr, "api", args);
        coord(track("api", "running")).await.unwrap();
        api(report(1)).await.unwrap();
        coord(track("web", "running")).await.unwrap();
        coord(track("api", "running")).await.unwrap();
        let mut retry = track("api", "running");
        retry["items"][0]["attempt"] = json!(4);
        retry["items"][0]["reassign"] = json!(true);
        coord(retry.clone()).await.unwrap();
        assert!(coord(retry).await.is_err());
        let before = mgr.swarm("test").unwrap();
        assert_eq!(before.swarm.head, 5);
        for bad in [
            report(1),
            report(4),
            report(6),
            json!({"text":"[done] test","workId":"a"}),
            json!({"text":"[done] test","attempt":5}),
            json!({"text":"chat","workId":"a","attempt":5}),
        ] {
            assert!(api(bad).await.is_err());
        }
        assert!(board_call(&mgr, "web", report(5)).await.is_err());
        assert_eq!(before.swarm, mgr.swarm("test").unwrap().swarm);
        api(json!({"text":"[done] unbound"})).await.unwrap();
        let mut accept = track("api", "done");
        accept["items"][0]["attempt"] = json!(5);
        assert!(coord(accept.clone()).await.is_err());
        api(report(5)).await.unwrap();
        coord(track("api", "inReview")).await.unwrap();
        let status = coord(json!({"action":"status"})).await.unwrap();
        assert!(status.contains(r#""attempt":5"#) && status.contains(r#""reportSeq":7"#), "{status}");
        assert!(api(report(5)).await.unwrap().contains("#7"));
        let board = mgr.swarm("test").unwrap();
        assert!(board.swarm.member(COORDINATOR).unwrap().read_seq < 7);
        let mut conflict = report(5);
        conflict["text"] = json!("[report] different");
        assert!(api(conflict).await.is_err());
        assert_eq!(mgr.swarm("test").unwrap().swarm.head, 8);
        let mut stale = accept.clone();
        stale["items"][0]["attempt"] = json!(4);
        assert!(coord(stale).await.is_err());

        // The board write won the race with state.json. Do not reuse its sequence on recovery.
        let mut behind = mgr.swarm("test").unwrap().swarm;
        behind.head = 4;
        mgr.swarms.save_state(&behind);
        let restored = Swarms::load(mgr.swarms.dir.clone());
        let run = restored.runs.lock().remove("test").unwrap();
        mgr.swarms.runs.lock().insert("test".into(), run);
        assert_eq!(coord(json!({"action":"status"})).await.unwrap(), status);
        assert!(api(report(5)).await.unwrap().contains("#7"));
        coord(accept).await.unwrap();
        coord(json!({"text":"[done] complete"})).await.unwrap();
        assert_eq!(mgr.swarm("test").unwrap().swarm.state, SwarmState::Done);
        coord(track("api", "running")).await.unwrap();
        assert_eq!(mgr.swarm("test").unwrap().swarm.state, SwarmState::Running);
        assert!(api(report(5)).await.is_err());
        api(report(11)).await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn unfinished_work_blocks_finish_until_accepted_or_cancelled() {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = assignment_manager(tmp.path());
        let coord = |args| board_call(&mgr, COORDINATOR, args);
        let finish = json!({"text":"[done] complete"});
        coord(finish.clone()).await.unwrap(); // Untracked swarms still close.
        for state in ["planned", "running", "inReview", "blocked"] {
            coord(track("api", state)).await.unwrap();
            let before = mgr.swarm("test").unwrap();
            assert!(coord(finish.clone()).await.is_err());
            assert!(coord(json!({"text":format!(" [done] {} @web", "x".repeat(MAX_POST_CHARS))})).await.is_err());
            assert_eq!(mgr.swarm("test").unwrap().swarm, before.swarm);
        }
        mgr.swarm_remove_member("test", "api").unwrap();
        assert!(coord(track("api", "running")).await.is_err());
        let mut cancel = track("api", "done");
        cancel["items"][0]["attempt"] = json!(2);
        cancel["items"][0]["cancelled"] = json!(true);
        assert!(coord(cancel.clone()).await.is_err());
        cancel["items"][0]["summary"] = json!("scope dropped");
        coord(cancel).await.unwrap();
        let loaded = Swarms::load(mgr.swarms.dir.clone());
        let work = json!(loaded.runs.lock()["test"].assignments);
        assert_eq!(work["a"]["cancelled"], true);
        assert_eq!(work["a"]["summary"], "scope dropped");
        mgr.swarm_stop("test").unwrap();
        assert!(coord(finish.clone()).await.is_err());
        mgr.swarm_resume("test").unwrap();
        coord(finish).await.unwrap();
        assert_eq!(mgr.swarm("test").unwrap().swarm.state, SwarmState::Done);
    }

    #[test]
    fn reserved_names_block_both_system_authors() {
        assert!(!valid_name(SYSTEM_AUTHOR));
        assert!(!valid_name(LEGACY_SYSTEM_AUTHOR));
    }

    #[test]
    fn read_board_formatting_preserves_full_posts_and_quote_references_seq() {
        let long_body = format!("Verdict: PASS\n{}\nTAIL_MARKER_42", "x".repeat(WAKE_POST_CHARS + 500));
        let p = post(23, "reviewer3", &long_body);
        let quoted = quote(&[&p]);
        assert!(quoted.contains("read_board{seq: 23}"), "{quoted}");
        assert!(!quoted.contains("TAIL_MARKER_42"));

        let board_out = format_board_posts(&[&p]);
        assert!(board_out.contains("TAIL_MARKER_42"), "read_board must not truncate at WAKE_POST_CHARS");
        assert!(!board_out.contains("read_board{seq: 23}"));

        let full_single = format_full_post(&p);
        assert!(full_single.contains("TAIL_MARKER_42"));
    }

    #[test]
    fn coordinator_and_member_guides_require_complete_evidence_without_retesting() {
        let coord = coordinator_guide(SwarmMode::Blackboard);
        assert!(coord.contains("Do NOT re-run full test suites"), "{coord}");
        assert!(coord.contains("read_board{seq: N}"), "{coord}");
        assert!(MEMBER_RULES.contains("every failing test name"), "{MEMBER_RULES}");
    }
}
