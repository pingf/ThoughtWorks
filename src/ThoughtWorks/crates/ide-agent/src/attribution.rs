//! Local-checkout change attribution for coding-agent turns.
//!
//! In `Isolation::Local` mode, multiple agent tasks and the user share the same Git checkout.
//! Taking a pure filesystem diff between turn start and turn end attributes every concurrent edit
//! made during that window to this task. This module narrows a local turn's filesystem changes
//! using the turn's actual tool calls (explicit file-mutation paths and mutating command/tool
//! execution windows) plus explicit file claims from sibling local tasks in the same checkout.

use crate::conversation::Conversation;
use crate::model::AgentEntry;
use crate::worktree::Stamp;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

/// Tolerance around a mutating tool's `[started_ms, ended_ms]` window when matching file mtimes,
/// accommodating coarse filesystem timestamp granularity (e.g. 1-second mtime rounding) and
/// minor clock jitter between `SystemTime` reads.
pub(crate) const WINDOW_SLACK_MS: f64 = 2_000.0;

/// What a single turn's tool calls tell us about the files it could have mutated.
#[derive(Clone, Debug, Default)]
pub(crate) struct TurnEvidence {
    /// Repo-relative paths explicitly named by file-mutation tools (`edit`/`write`/`delete`/`move`
    /// or any tool carrying `diffs`).
    pub(crate) explicit_paths: BTreeSet<String>,
    /// Execution time windows `(started_ms, ended_ms)` of tools that may mutate arbitrary files
    /// without enumerating them (non-read-only `execute` commands, opaque `edit`/`other` tools,
    /// or opaque subagents without streamed child timelines).
    pub(crate) mutating_windows: Vec<(f64, f64)>,
}

/// Resolves `raw` (relative to `cwd` if not absolute) into a `/`-separated path relative to
/// `base_root`, returning `None` when `raw` points outside `base_root`.
pub(crate) fn normalize_tool_path(base_root: &Path, cwd: &Path, raw: &Path) -> Option<String> {
    let joined = if raw.is_absolute() { raw.to_path_buf() } else { cwd.join(raw) };
    let lexical = normalize_lexical(&joined);
    if let Ok(rel) = lexical.strip_prefix(base_root) {
        return format_rel(rel);
    }
    let canon_root = dunce::canonicalize(base_root).ok()?;
    if let Ok(rel) = lexical.strip_prefix(&canon_root) {
        return format_rel(rel);
    }
    // Canonicalize the deepest existing ancestor so deleted or not-yet-created files still match
    // across macOS `/var` -> `/private/var` or symlinked workspace paths.
    let canon_target = canonicalize_with_tail(&lexical)?;
    let rel = canon_target.strip_prefix(&canon_root).ok()?;
    format_rel(rel)
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                } else if !out.is_absolute() {
                    out.push(comp);
                }
            }
            other => out.push(other),
        }
    }
    out
}

fn canonicalize_with_tail(path: &Path) -> Option<PathBuf> {
    if let Ok(c) = dunce::canonicalize(path) {
        return Some(c);
    }
    let mut tail = Vec::new();
    let mut cur = path;
    while let Some(name) = cur.file_name() {
        tail.push(name.to_os_string());
        cur = cur.parent()?;
        if let Ok(mut base) = dunce::canonicalize(cur) {
            for part in tail.into_iter().rev() {
                base.push(part);
            }
            return Some(base);
        }
    }
    None
}

fn format_rel(rel: &Path) -> Option<String> {
    let mut parts = Vec::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(s) => parts.push(s.to_string_lossy().into_owned()),
            Component::CurDir => {}
            _ => return None,
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

fn is_file_mutation_kind(kind: &str) -> bool {
    matches!(kind, "edit" | "write" | "delete" | "move")
}

fn is_read_only_kind(kind: &str) -> bool {
    matches!(kind, "read" | "search" | "think" | "fetch")
}

fn is_known_non_fs_other_tool(title: &str) -> bool {
    let lower = title.trim().to_ascii_lowercase();
    lower.starts_with("load skill")
        || lower == "compact the conversation"
        || lower == "wait"
        || lower.contains("thoughtworks_browser_pro__")
        || lower.contains("memory_search")
        || lower.contains("memory_list")
        || lower.contains("wiki_search")
        || lower.contains("wiki_read")
        || lower.contains("wiki_index")
        || lower.contains("wiki_backlinks")
        || lower.contains("wiki_neighbors")
        || lower.contains("wiki_lint_report")
        || lower.contains("wiki_log_tail")
        || lower.contains("agent_list_")
        || lower.contains("ask_question")
        || lower.contains("update_steps")
}

fn collect_tool_evidence(
    entry: &AgentEntry,
    base_root: &Path,
    cwd: &Path,
    turn_started_ms: f64,
    turn_ended_ms: f64,
    out: &mut TurnEvidence,
) {
    let AgentEntry::Tool { kind, title, locations, diffs, command, output, started_ms, ended_ms, .. } = entry else {
        return;
    };
    let k = kind.as_str();
    let window = (started_ms.unwrap_or(turn_started_ms), ended_ms.unwrap_or(turn_ended_ms));

    if is_file_mutation_kind(k) || !diffs.is_empty() {
        if locations.is_empty() && diffs.is_empty() {
            // Driver reported an edit/write/delete/move without naming any file path: keep a
            // mutating window so we do not drop files modified during this tool call.
            out.mutating_windows.push(window);
        } else {
            for loc in locations {
                if let Some(rel) = normalize_tool_path(base_root, cwd, &loc.0) {
                    out.explicit_paths.insert(rel);
                }
            }
            for diff in diffs {
                if let Some(rel) = normalize_tool_path(base_root, cwd, &diff.path.0) {
                    out.explicit_paths.insert(rel);
                }
            }
        }
        return;
    }

    if is_read_only_kind(k) {
        return;
    }

    if k == "execute" {
        let effective_cmd = command
            .as_deref()
            .or_else(|| output.as_deref().and_then(|o| o.lines().next()).and_then(|l| l.strip_prefix("$ ")));
        if effective_cmd.is_some_and(is_read_only_shell_command) {
            return;
        }
        out.mutating_windows.push(window);
        return;
    }

    // Unknown / `other` tool (e.g. third-party MCP tools): skip known non-filesystem tools, and
    // otherwise treat as a bounded mutating window so custom file-writing tools still count.
    if !is_known_non_fs_other_tool(title) {
        out.mutating_windows.push(window);
    }
}

fn overlaps_window(started: Option<f64>, ended: Option<f64>, start_ms: f64, end_ms: f64) -> bool {
    match (started, ended) {
        (Some(s), Some(e)) => e >= start_ms - WINDOW_SLACK_MS && s <= end_ms + WINDOW_SLACK_MS,
        (Some(s), None) => s <= end_ms + WINDOW_SLACK_MS,
        (None, Some(e)) => e >= start_ms - WINDOW_SLACK_MS,
        (None, None) => false,
    }
}

/// Extracts [`TurnEvidence`] for the current turn starting at `turn_entry_start` in `conversation`.
pub(crate) fn collect_turn_evidence(
    conversation: &Conversation,
    turn_entry_start: usize,
    base_root: &Path,
    cwd: &Path,
    turn_started_ms: f64,
    turn_ended_ms: f64,
) -> TurnEvidence {
    let mut out = TurnEvidence::default();
    let main_slice = conversation.main.entries.get(turn_entry_start..).unwrap_or(&[]);
    let mut subagents_in_turn = BTreeSet::new();

    for entry in main_slice {
        match entry {
            AgentEntry::Tool { .. } => {
                collect_tool_evidence(entry, base_root, cwd, turn_started_ms, turn_ended_ms, &mut out);
            }
            AgentEntry::Subagent { id, started_ms, ended_ms, .. } => {
                subagents_in_turn.insert(id.clone());
                let has_child_entries =
                    conversation.timeline(&Some(id.clone())).is_some_and(|tl| !tl.entries.is_empty());
                if !has_child_entries {
                    out.mutating_windows.push((*started_ms, ended_ms.unwrap_or(turn_ended_ms)));
                }
            }
            _ => {}
        }
    }

    for (sub_id, tl) in conversation.subagent_timelines() {
        let from_this_turn = subagents_in_turn.contains(sub_id);
        for entry in &tl.entries {
            if let AgentEntry::Tool { started_ms, ended_ms, .. } = entry
                && (from_this_turn || overlaps_window(*started_ms, *ended_ms, turn_started_ms, turn_ended_ms))
            {
                collect_tool_evidence(entry, base_root, cwd, turn_started_ms, turn_ended_ms, &mut out);
            }
        }
    }

    out
}

/// Collects repo-relative paths explicitly mutated by a sibling task during `[start_ms, end_ms]`.
pub(crate) fn collect_explicit_mutations_in_window(
    conversation: &Conversation,
    base_root: &Path,
    cwd: &Path,
    start_ms: f64,
    end_ms: f64,
    out: &mut BTreeSet<String>,
) {
    let scan = |entries: &[AgentEntry], out: &mut BTreeSet<String>| {
        for entry in entries {
            let AgentEntry::Tool { kind, locations, diffs, started_ms, ended_ms, .. } = entry else {
                continue;
            };
            if !(is_file_mutation_kind(kind) || !diffs.is_empty()) {
                continue;
            }
            if !overlaps_window(*started_ms, *ended_ms, start_ms, end_ms) {
                continue;
            }
            for loc in locations {
                if let Some(rel) = normalize_tool_path(base_root, cwd, &loc.0) {
                    out.insert(rel);
                }
            }
            for diff in diffs {
                if let Some(rel) = normalize_tool_path(base_root, cwd, &diff.path.0) {
                    out.insert(rel);
                }
            }
        }
    };
    scan(&conversation.main.entries, out);
    for (_, tl) in conversation.subagent_timelines() {
        scan(&tl.entries, out);
    }
}

/// Filters `in_worktree` and `committed` changes detected during a local turn down to the files
/// attributable to this turn.
pub(crate) fn filter_local_turn_changes(
    in_worktree: Vec<String>,
    committed: BTreeSet<String>,
    end: &BTreeMap<String, Stamp>,
    evidence: &TurnEvidence,
    sibling_explicit: &BTreeSet<String>,
) -> (Vec<String>, BTreeSet<String>) {
    let has_mutating_window = !evidence.mutating_windows.is_empty();
    let matches_window = |mtime_ns: u128| {
        let mtime_ms = (mtime_ns as f64) / 1_000_000.0;
        evidence
            .mutating_windows
            .iter()
            .any(|&(start, end)| mtime_ms >= start - WINDOW_SLACK_MS && mtime_ms <= end + WINDOW_SLACK_MS)
    };

    let filtered_worktree: Vec<String> = in_worktree
        .into_iter()
        .filter(|rel| {
            if evidence.explicit_paths.contains(rel) {
                return true;
            }
            if sibling_explicit.contains(rel) {
                return false;
            }
            if !has_mutating_window {
                return false;
            }
            match end.get(rel).copied().flatten() {
                Some((_, mtime_ns)) => matches_window(mtime_ns),
                // File was deleted or reverted cleanly back to HEAD (no mtime left on disk):
                // attribute it when a mutating command/tool ran and no sibling explicitly claimed it.
                None => true,
            }
        })
        .collect();

    let mut all: BTreeSet<String> = filtered_worktree.iter().cloned().collect();
    for rel in committed {
        if evidence.explicit_paths.contains(&rel) || (has_mutating_window && !sibling_explicit.contains(&rel)) {
            all.insert(rel);
        }
    }
    (filtered_worktree, all)
}

/// Conservative check for shell commands guaranteed not to modify files in the repository.
///
/// Any unknown command, command substitution, script interpreter, or output redirection (except
/// discarding to `/dev/null` or duping fd `2>&1` / `1>&2`) returns `false` so mutating shell
/// commands are never misclassified as read-only.
pub(crate) fn is_read_only_shell_command(command: &str) -> bool {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return true;
    }
    let Some(segments) = split_shell_segments(trimmed) else {
        return false;
    };
    !segments.is_empty() && segments.iter().all(|seg| segment_is_read_only(seg))
}

/// Splits a shell command by unquoted `&&`, `||`, `;`, `|`, and newlines.
/// Returns `None` if the command contains potentially mutating shell syntax such as command
/// substitution (`$(...)`, `` `...` ``), process substitution (`<(...)`, `>(...)`), subshells, or
/// output redirections other than `/dev/null` and `2>&1`/`1>&2`.
fn split_shell_segments(cmd: &str) -> Option<Vec<Vec<String>>> {
    let bytes = cmd.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut in_single = false;
    let mut in_double = false;
    let mut segments: Vec<Vec<String>> = Vec::new();
    let mut current_seg: Vec<String> = Vec::new();
    let mut current_tok = String::new();
    let mut has_tok = false;

    let flush_tok = |seg: &mut Vec<String>, tok: &mut String, has: &mut bool| {
        if *has {
            seg.push(std::mem::take(tok));
            *has = false;
        }
    };
    let flush_seg = |segs: &mut Vec<Vec<String>>, seg: &mut Vec<String>| {
        if !seg.is_empty() {
            segs.push(std::mem::take(seg));
        }
    };

    while i < len {
        let ch = bytes[i] as char;
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                current_tok.push(ch);
            }
            i += 1;
            continue;
        }
        if in_double {
            match ch {
                '"' => {
                    in_double = false;
                    i += 1;
                }
                '\\' if i + 1 < len => {
                    current_tok.push(bytes[i + 1] as char);
                    i += 2;
                }
                '`' => return None,
                '$' if i + 1 < len && bytes[i + 1] == b'(' => return None,
                _ => {
                    current_tok.push(ch);
                    i += 1;
                }
            }
            continue;
        }

        match ch {
            '\'' => {
                in_single = true;
                has_tok = true;
                i += 1;
            }
            '"' => {
                in_double = true;
                has_tok = true;
                i += 1;
            }
            '\\' if i + 1 < len => {
                current_tok.push(bytes[i + 1] as char);
                has_tok = true;
                i += 2;
            }
            '`' => return None,
            '$' if i + 1 < len && bytes[i + 1] == b'(' => return None,
            '(' | ')' => return None,
            '#' if !has_tok => {
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            ' ' | '\t' | '\r' => {
                flush_tok(&mut current_seg, &mut current_tok, &mut has_tok);
                i += 1;
            }
            ';' | '\n' => {
                flush_tok(&mut current_seg, &mut current_tok, &mut has_tok);
                flush_seg(&mut segments, &mut current_seg);
                i += 1;
            }
            '|' => {
                flush_tok(&mut current_seg, &mut current_tok, &mut has_tok);
                flush_seg(&mut segments, &mut current_seg);
                i += if i + 1 < len && bytes[i + 1] == b'|' { 2 } else { 1 };
            }
            '&' => {
                if i + 1 < len && bytes[i + 1] == b'&' {
                    flush_tok(&mut current_seg, &mut current_tok, &mut has_tok);
                    flush_seg(&mut segments, &mut current_seg);
                    i += 2;
                } else {
                    // Backgrounding `&` or `&>` redirection.
                    return None;
                }
            }
            '<' => {
                if i + 1 < len && bytes[i + 1] == b'(' {
                    return None;
                }
                flush_tok(&mut current_seg, &mut current_tok, &mut has_tok);
                // Input redirection (`< file`, `<<EOF`) does not write files; skip target token
                // unless it is a heredoc (`<<`), which we reject conservatively.
                if i + 1 < len && bytes[i + 1] == b'<' {
                    return None;
                }
                i += 1;
                while i < len && matches!(bytes[i], b' ' | b'\t') {
                    i += 1;
                }
                while i < len && !matches!(bytes[i], b' ' | b'\t' | b';' | b'|' | b'&' | b'\n') {
                    i += 1;
                }
            }
            '>' => {
                // Only allow safe discards like `>/dev/null`, `2>/dev/null`, `2>&1`, `1>&2`.
                let fd_only = !has_tok || matches!(current_tok.as_str(), "1" | "2");
                if !fd_only {
                    return None;
                }
                current_tok.clear();
                has_tok = false;
                i += 1;
                if i < len && bytes[i] == b'>' {
                    i += 1;
                }
                while i < len && matches!(bytes[i], b' ' | b'\t') {
                    i += 1;
                }
                let start = i;
                while i < len && !matches!(bytes[i], b' ' | b'\t' | b';' | b'|' | b'&' | b'\n') {
                    i += 1;
                }
                let target = &cmd[start..i];
                if !matches!(target, "/dev/null" | "&1" | "&2") {
                    return None;
                }
            }
            _ => {
                current_tok.push(ch);
                has_tok = true;
                i += 1;
            }
        }
    }

    if in_single || in_double {
        return None;
    }
    flush_tok(&mut current_seg, &mut current_tok, &mut has_tok);
    flush_seg(&mut segments, &mut current_seg);
    Some(segments)
}

fn is_env_assignment(tok: &str) -> bool {
    let Some((name, _)) = tok.split_once('=') else {
        return false;
    };
    !name.is_empty()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && !name.as_bytes()[0].is_ascii_digit()
}

fn segment_is_read_only(tokens: &[String]) -> bool {
    let mut idx = 0;
    while idx < tokens.len() && is_env_assignment(&tokens[idx]) {
        idx += 1;
    }
    while idx < tokens.len() {
        match tokens[idx].as_str() {
            "env" => {
                idx += 1;
                while idx < tokens.len() && (tokens[idx].starts_with('-') || is_env_assignment(&tokens[idx])) {
                    if matches!(tokens[idx].as_str(), "-u" | "-C") {
                        idx += 2;
                    } else {
                        idx += 1;
                    }
                }
            }
            "command" | "time" | "nice" | "nohup" => {
                idx += 1;
                while idx < tokens.len() && tokens[idx].starts_with('-') {
                    idx += 1;
                }
            }
            "timeout" => {
                idx += 1;
                while idx < tokens.len() && tokens[idx].starts_with('-') {
                    idx += 1;
                }
                // Skip duration argument.
                if idx < tokens.len() {
                    idx += 1;
                }
            }
            _ => break,
        }
    }
    let Some(program) = tokens.get(idx) else {
        return true;
    };
    let prog = Path::new(program).file_name().and_then(|s| s.to_str()).unwrap_or(program);
    let args = &tokens[idx + 1..];

    match prog {
        "ls" | "ll" | "la" | "dir" | "tree" | "pwd" | "which" | "whereis" | "type" | "file" | "stat" | "readlink"
        | "realpath" | "dirname" | "basename" | "du" | "df" | "wc" | "uname" | "whoami" | "id" | "hostname"
        | "date" | "printenv" | "echo" | "printf" | "true" | "false" | "test" | "[" | "cat" | "head" | "tail"
        | "nl" | "tac" | "rev" | "cut" | "tr" | "uniq" | "comm" | "diff" | "cmp" | "md5" | "md5sum" | "shasum"
        | "sha256sum" | "xxd" | "hexdump" | "od" | "strings" | "grep" | "egrep" | "fgrep" | "rg" | "ag" | "ack"
        | "fd" | "locate" | "jq" | "less" | "more" | "bat" => true,
        "sort" => {
            !args.iter().any(|a| a == "-o" || a.starts_with("-o") || a == "--output" || a.starts_with("--output="))
        }
        "yq" => !args.iter().any(|a| a == "-i" || a == "--inplace" || a == "--in-place"),
        "find" => !args.iter().any(|a| {
            matches!(
                a.as_str(),
                "-delete" | "-exec" | "-execdir" | "-ok" | "-okdir" | "-fls" | "-fprint" | "-fprint0" | "-fprintf"
            )
        }),
        "git" => git_is_read_only(args),
        "gh" => gh_is_read_only(args),
        _ => false,
    }
}

fn git_is_read_only(args: &[String]) -> bool {
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if !a.starts_with('-') {
            break;
        }
        if matches!(a, "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--config-env") {
            i += 2;
        } else {
            i += 1;
        }
    }
    let Some(sub) = args.get(i).map(String::as_str) else {
        return true;
    };
    let rest = &args[i + 1..];
    match sub {
        "status" | "diff" | "log" | "show" | "grep" | "rev-parse" | "rev-list" | "ls-files" | "ls-tree"
        | "cat-file" | "describe" | "shortlog" | "blame" | "annotate" | "merge-base" | "for-each-ref" | "show-ref"
        | "name-rev" | "check-ignore" | "check-attr" | "count-objects" | "fsck" | "verify-commit" | "verify-tag"
        | "whatchanged" => true,
        "branch" => {
            !rest.iter().any(|a| {
                matches!(
                    a.as_str(),
                    "-d" | "-D"
                        | "-m"
                        | "-M"
                        | "-c"
                        | "-C"
                        | "-f"
                        | "-u"
                        | "--delete"
                        | "--move"
                        | "--copy"
                        | "--force"
                        | "--set-upstream-to"
                        | "--unset-upstream"
                        | "--edit-description"
                ) || a.starts_with("--set-upstream-to=")
            }) && (rest.is_empty()
                || rest.iter().any(|a| {
                    matches!(
                        a.as_str(),
                        "-a" | "-r"
                            | "-v"
                            | "-vv"
                            | "--list"
                            | "--show-current"
                            | "--contains"
                            | "--merged"
                            | "--no-merged"
                    ) || a.starts_with("--format=")
                        || a.starts_with("--sort=")
                }))
        }
        "remote" => rest.is_empty() || matches!(rest[0].as_str(), "-v" | "--verbose" | "show" | "get-url"),
        "config" => {
            rest.iter().any(|a| matches!(a.as_str(), "--get" | "--get-all" | "--list" | "-l" | "--show-origin"))
        }
        "tag" => rest.is_empty() || rest.iter().any(|a| matches!(a.as_str(), "-l" | "--list")),
        "stash" => rest.first().is_some_and(|a| matches!(a.as_str(), "list" | "show")),
        _ => false,
    }
}

fn gh_is_read_only(args: &[String]) -> bool {
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["pr" | "issue" | "repo" | "run" | "release" | "workflow", action, ..] => {
            matches!(*action, "view" | "list" | "status" | "diff" | "checks")
        }
        ["auth", "status", ..] | ["status", ..] => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AgentToolDiff, AgentToolStatus};
    use ide_core::IpcPath;

    #[test]
    fn read_only_shell_classifier_handles_common_commands_safely() {
        assert!(is_read_only_shell_command("git status && rg -n sponsor src/ | head -n 200"));
        assert!(is_read_only_shell_command("ls -la && ls -la src/ 2>/dev/null || true"));
        assert!(is_read_only_shell_command("git grep -n -i sponsor -- src/"));
        assert!(is_read_only_shell_command("find src/ -type f -iname '*.png'"));
        assert!(is_read_only_shell_command("git -C src/ThoughtWorks diff --stat"));
        assert!(is_read_only_shell_command("git branch --show-current"));
        assert!(is_read_only_shell_command("gh pr view 123"));

        // Mutating commands must return false.
        assert!(!is_read_only_shell_command("git rm -f src/ThoughtWorks/.github/FUNDING.yml"));
        assert!(!is_read_only_shell_command("git status && rm -f foo.txt"));
        assert!(!is_read_only_shell_command("echo hi > out.txt"));
        assert!(!is_read_only_shell_command("find src/ -name '*.tmp' -delete"));
        assert!(!is_read_only_shell_command("find src/ -exec rm {} +"));
        assert!(!is_read_only_shell_command("cargo test -p ide-agent"));
        assert!(!is_read_only_shell_command("git branch new-branch"));
        assert!(!is_read_only_shell_command("ls $(touch pwn)"));
        assert!(!is_read_only_shell_command("python3 -c 'open(\"x\",\"w\")'"));
        assert!(!is_read_only_shell_command("sort -o out.txt in.txt"));
    }

    #[test]
    fn filter_local_turn_changes_excludes_unrelated_concurrent_edits() {
        // Turn ran 10_000..=60_000 ms; read-only commands ran throughout; a mutating `git rm` ran
        // at 50_000..=50_200 ms, and `edit_file` explicitly edited `README.md`.
        let mut evidence = TurnEvidence::default();
        evidence.explicit_paths.insert("src/README.md".into());
        evidence.mutating_windows.push((50_000.0, 50_200.0));

        let mut end: BTreeMap<String, Stamp> = BTreeMap::new();
        // Explicit edit (always kept).
        end.insert("src/README.md".into(), Some((100, 55_000 * 1_000_000)));
        // Unrelated concurrent edits at 20_000 ms (outside mutating window).
        end.insert("src/manager.rs".into(), Some((5000, 20_000 * 1_000_000)));
        end.insert("src/task.rs".into(), Some((4000, 20_500 * 1_000_000)));
        // File created by the mutating shell command at 50_100 ms (inside window).
        end.insert("src/generated.txt".into(), Some((42, 50_100 * 1_000_000)));
        // File edited by a sibling task at the exact same time as our mutating command.
        end.insert("src/sibling.rs".into(), Some((300, 50_150 * 1_000_000)));
        // Deleted file has no `Some` stamp in `end`.
        end.insert("src/deleted.png".into(), None);

        let mut sibling = BTreeSet::new();
        sibling.insert("src/sibling.rs".into());

        let in_worktree = vec![
            "src/README.md".into(),
            "src/deleted.png".into(),
            "src/generated.txt".into(),
            "src/manager.rs".into(),
            "src/sibling.rs".into(),
            "src/task.rs".into(),
        ];

        let (kept, all) = filter_local_turn_changes(in_worktree, BTreeSet::new(), &end, &evidence, &sibling);
        assert_eq!(kept, ["src/README.md", "src/deleted.png", "src/generated.txt"]);
        assert_eq!(all, BTreeSet::from(["src/README.md".into(), "src/deleted.png".into(), "src/generated.txt".into()]));
    }

    #[test]
    fn filter_local_turn_changes_keeps_nothing_for_read_only_turn() {
        let evidence = TurnEvidence::default();
        let mut end = BTreeMap::new();
        end.insert("src/manager.rs".into(), Some((5000, 20_000 * 1_000_000)));
        let (kept, all) = filter_local_turn_changes(
            vec!["src/manager.rs".into()],
            BTreeSet::from(["src/committed.rs".into()]),
            &end,
            &evidence,
            &BTreeSet::new(),
        );
        assert!(kept.is_empty());
        assert!(all.is_empty());
    }

    #[test]
    fn collect_turn_evidence_handles_edit_read_and_execute_tools() {
        let tmp = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(tmp.path()).unwrap();
        let mut conv = Conversation::default();
        conv.main.entries.push(AgentEntry::User {
            text: "fix".into(),
            attachments: Vec::new(),
            images: Vec::new(),
            sent_ms: Some(1_000.0),
            done_ms: None,
            steered: false,
            recovery: None,
            retry_attempt: None,
        });
        conv.main.entries.push(AgentEntry::Tool {
            id: "r1".into(),
            title: "Read manager.rs".into(),
            kind: "read".into(),
            status: AgentToolStatus::Completed,
            locations: vec![IpcPath(root.join("src/manager.rs"))],
            images: Vec::new(),
            output: None,
            diffs: Vec::new(),
            started_ms: Some(1_000.0),
            ended_ms: Some(1_100.0),
            command: None,
            description: None,
        });
        conv.main.entries.push(AgentEntry::Tool {
            id: "x1".into(),
            title: "git grep".into(),
            kind: "execute".into(),
            status: AgentToolStatus::Completed,
            locations: Vec::new(),
            images: Vec::new(),
            output: None,
            diffs: Vec::new(),
            started_ms: Some(1_200.0),
            ended_ms: Some(1_300.0),
            command: Some("git grep sponsor src/".into()),
            description: None,
        });
        conv.main.entries.push(AgentEntry::Tool {
            id: "e1".into(),
            title: "Edit README.md".into(),
            kind: "edit".into(),
            status: AgentToolStatus::Completed,
            locations: vec![IpcPath(root.join("README.md"))],
            images: Vec::new(),
            output: None,
            diffs: vec![AgentToolDiff { path: IpcPath(root.join("docs/home.css")), added: 1, removed: 1 }],
            started_ms: Some(2_000.0),
            ended_ms: Some(2_050.0),
            command: None,
            description: None,
        });
        let ev = collect_turn_evidence(&conv, 0, &root, &root, 1_000.0, 2_500.0);
        assert_eq!(ev.explicit_paths, BTreeSet::from(["README.md".into(), "docs/home.css".into()]));
        assert!(ev.mutating_windows.is_empty());
    }
}
