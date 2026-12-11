//! Agents driven over their own protocol rather than ACP: `codex app-server` and Claude
//! Code's stream-json mode. Each runs behind an in-process ACP endpoint (a shim), so a
//! task drives every agent the same way and reads what it can do from `initialize`.
//!
//! A shim speaks ACP v1 as the agent side, plus:
//! - `agentCapabilities.sessionCapabilities.fork` and `session/fork`
//!   (`{ sessionId, cwd, mcpServers }` → a `session/new` result for the copy). With
//!   `_meta.openidea.forkTurns` (or `_meta.thoughtworks.forkTurns`), the copy keeps only
//!   the source's first that many turns; the result repeats it in its `_meta` when the
//!   shim cut the copy;
//! - `agentCapabilities._meta.thoughtworks.rollback` and `_thoughtworks/rollback`
//!   (`{ sessionId, turns }`: drops the last `turns` user turns from the session);
//! - `agentCapabilities._meta.thoughtworks.steer` and `_thoughtworks/steer`
//!   (`{ sessionId, prompt }`: adds ACP content blocks to the running turn; fails when
//!   no turn runs);
//! - `agentCapabilities.sessionCapabilities.systemPrompt = {}`: `session/new`,
//!   `session/load` and `session/resume` accept `systemPrompt` with `mode: "append"`
//!   and nonempty text `content`. Claude appends this to its default system prompt with
//!   `--append-system-prompt` on every process launch; Codex sends it as
//!   `developerInstructions` on thread start/resume/fork, preserving `baseInstructions`.
//!   Override and non-text content are rejected before a session is opened. Forks inherit
//!   the source instructions. Claude pending forks and rollbacks retain the instructions
//!   until the CLI saves their transcript. Clients persist task instructions and resend
//!   the same `systemPrompt` when loading a saved session on a new connection.

pub(crate) mod antigravity;
pub(crate) mod claude;
pub(crate) mod codex;
pub(crate) mod copilot;
pub(crate) mod cursor;
pub(crate) mod nova;
pub(crate) mod thought_agent;

use ide_jsonrpc::{Framing, Handler, Peer};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime};

const VERSION_CACHE_TTL: Duration = Duration::from_secs(60);
/// A `--version` that hangs (a wrapper waiting on a lock or a prompt) must not stall agent loading.
/// Generous: Node-based CLIs and a binary's first run after install (macOS assesses it) can take
/// over a second.
const VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct VersionCacheKey {
    path: PathBuf,
    modified: Option<SystemTime>,
    len: Option<u64>,
    #[cfg(unix)]
    ino: Option<u64>,
}

impl VersionCacheKey {
    fn of(real: &Path) -> Self {
        let meta = std::fs::metadata(real).ok();
        #[cfg(unix)]
        let ino = meta.as_ref().map(std::os::unix::fs::MetadataExt::ino);
        Self {
            path: real.to_path_buf(),
            modified: meta.as_ref().and_then(|m| m.modified().ok()),
            len: meta.as_ref().map(std::fs::Metadata::len),
            #[cfg(unix)]
            ino,
        }
    }
}

struct CachedVersion {
    version: Vec<u64>,
    checked_at: Instant,
}

type VersionSlot = Arc<Mutex<Option<CachedVersion>>>;

fn version_cache() -> &'static Mutex<HashMap<VersionCacheKey, VersionSlot>> {
    static CACHE: OnceLock<Mutex<HashMap<VersionCacheKey, VersionSlot>>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// ACP's append mode has system/developer precedence; it is never a user message.
fn instructions(params: &serde_json::Value) -> Result<Option<String>, &'static str> {
    let Some(prompt) = params.get("systemPrompt").filter(|value| !value.is_null()) else { return Ok(None) };
    if prompt.get("mode").and_then(serde_json::Value::as_str) != Some("append") {
        return Err("systemPrompt.mode must be append");
    }
    let blocks = prompt
        .get("content")
        .and_then(serde_json::Value::as_array)
        .filter(|blocks| !blocks.is_empty())
        .ok_or("systemPrompt.content must be a nonempty array of text blocks")?;
    let size = blocks.iter().try_fold(0, |size, block| {
        if block.get("type").and_then(serde_json::Value::as_str) != Some("text") {
            return Err("systemPrompt.content supports only text blocks");
        }
        let text = block.get("text").and_then(serde_json::Value::as_str).ok_or("systemPrompt text must be a string")?;
        Ok(size + text.len())
    })?;
    let mut text = String::with_capacity(size + (blocks.len() - 1) * 2);
    for (index, block) in blocks.iter().enumerate() {
        if index != 0 {
            text.push_str("\n\n");
        }
        text.push_str(block["text"].as_str().expect("validated text block"));
    }
    Ok(Some(text))
}

/// The newest install of `command` on the `PATH` a child sees, by its `--version`.
/// Several installs are common (npm, Homebrew, the vendor's own installer), and the first
/// on `PATH` is often an old one that the service no longer serves the current models to.
/// A path, or a name not found on `PATH`, is used as it is; a single match returns its
/// resolved path so Windows `PATHEXT` shims (`claude.cmd`, `codex.cmd`) start.
pub(crate) fn newest_install(command: &str) -> String {
    newest_install_in(command, &ide_core::tool_path::search_path())
}

fn newest_install_in(command: &str, search: &std::ffi::OsStr) -> String {
    if Path::new(command).components().count() > 1 || Path::new(command).is_absolute() {
        return command.to_owned();
    }
    let pathext = ide_core::process::host_var_os("PATHEXT");
    let names =
        ide_core::process::executable_names(command, cfg!(windows), pathext.as_deref().and_then(|p| p.to_str()));
    let mut seen = Vec::new();
    let candidates: Vec<(PathBuf, PathBuf)> = std::env::split_paths(search)
        .filter(|d| !d.as_os_str().is_empty())
        .flat_map(|dir| names.iter().map(move |n| dir.join(n)))
        .filter(|p| p.is_file())
        .filter_map(|p| {
            let real = dunce::canonicalize(&p).unwrap_or_else(|_| p.clone());
            if seen.contains(&real) {
                return None;
            }
            seen.push(real.clone());
            Some((p, real))
        })
        .collect();
    if candidates.len() < 2 {
        return candidates
            .into_iter()
            .next()
            .map_or_else(|| command.to_owned(), |(p, _)| p.to_string_lossy().into_owned());
    }
    // Probe distinct installs in parallel; per-binary cache + single-flight avoids re-spawning
    // `--version` on concurrent or repeated lookups while still noticing upgraded binaries.
    let versions: Vec<Option<Vec<u64>>> = std::thread::scope(|s| {
        let handles: Vec<_> = candidates.iter().map(|(p, real)| s.spawn(|| cached_version_of(p, real))).collect();
        handles.into_iter().map(|h| h.join().ok().flatten()).collect()
    });
    candidates
        .into_iter()
        .zip(versions)
        .filter_map(|((p, _), v)| v.map(|v| (v, p)))
        .max_by(|a, b| a.0.cmp(&b.0))
        .map_or_else(|| command.to_owned(), |(_, p)| p.to_string_lossy().into_owned())
}

fn cached_version_of(program: &Path, real: &Path) -> Option<Vec<u64>> {
    let key = VersionCacheKey::of(real);
    let slot = {
        let mut cache = version_cache().lock();
        if cache.len() > 64 {
            cache.retain(|_, slot| {
                slot.try_lock()
                    .is_none_or(|guard| guard.as_ref().is_some_and(|c| c.checked_at.elapsed() < VERSION_CACHE_TTL))
            });
        }
        cache.entry(key).or_default().clone()
    };
    let mut guard = slot.lock();
    if let Some(cached) = guard.as_ref()
        && cached.checked_at.elapsed() < VERSION_CACHE_TTL
    {
        return Some(cached.version.clone());
    }
    match version_of(program) {
        Some(version) => {
            *guard = Some(CachedVersion { version: version.clone(), checked_at: Instant::now() });
            Some(version)
        }
        None => {
            *guard = None;
            None
        }
    }
}

/// `x.y.z` from `<program> --version` ("codex-cli 0.164.0", "2.1.312 (Claude Code)").
fn version_of(program: &Path) -> Option<Vec<u64>> {
    let mut cmd = std::process::Command::new(program);
    ide_core::process::prepare(&mut cmd);
    let mut child = ide_core::process::own_group(&mut cmd)
        .arg("--version")
        .envs(ide_core::process::shell_env())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + VERSION_PROBE_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                ide_core::process::kill_tree(&mut child);
                return None;
            }
        }
    }
    let out = child.wait_with_output().ok()?;
    parse_version(&ide_core::output_encoding::decode_tool_output(&out.stdout))
}

fn parse_version(text: &str) -> Option<Vec<u64>> {
    text.split_whitespace().find_map(|word| {
        let base = word.trim_start_matches('v').split(['-', '+']).next().unwrap_or_default();
        let parts: Vec<u64> = base.split('.').map_while(|p| p.parse().ok()).collect();
        (parts.len() >= 2).then_some(parts)
    })
}

/// The agent side of an in-process ACP connection.
pub(crate) trait Shim: Handler {
    /// Called once, before any message arrives: the connection to the client, for
    /// `session/update` notifications and `session/request_permission` requests.
    fn attach(&self, client: Peer);
}

/// Connects `client` to `shim`; returns the client's side. When the client goes away the
/// shim's connection closes (`Peer::closed`); a shim closes the client's by killing its
/// own side (`Peer::kill`) when its process exits.
pub(crate) fn serve<S: Shim>(shim: Arc<S>, client: Arc<dyn Handler>) -> Peer {
    let (ours, theirs) = tokio::io::duplex(1 << 20);
    let (or, ow) = tokio::io::split(ours);
    let (tr, tw) = tokio::io::split(theirs);
    let to_client = Peer::connect_framed(tr, tw, shim.clone(), Framing::Lines);
    shim.attach(to_client);
    Peer::connect_framed(or, ow, client, Framing::Lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_prompt_accepts_only_append_text() {
        use serde_json::json;

        assert_eq!(instructions(&json!({})), Ok(None));
        assert_eq!(instructions(&json!({"systemPrompt": null})), Ok(None));
        assert_eq!(
            instructions(&json!({"systemPrompt": {"mode": "append", "content": [
                {"type": "text", "text": "Keep \"quotes\" and \\paths\nverbatim."},
                {"type": "text", "text": "Second block."}
            ]}})),
            Ok(Some("Keep \"quotes\" and \\paths\nverbatim.\n\nSecond block.".into()))
        );
        assert_eq!(
            instructions(&json!({"systemPrompt": {"mode": "append", "content": [{"type": "text", "text": ""}]}})),
            Ok(Some(String::new()))
        );
        for prompt in [
            json!("instructions"),
            json!({"content": [{"type": "text", "text": "x"}]}),
            json!({"mode": "override", "content": [{"type": "text", "text": "x"}]}),
            json!({"mode": "_unknown", "content": [{"type": "text", "text": "x"}]}),
            json!({"mode": "future", "content": [{"type": "text", "text": "x"}]}),
            json!({"mode": "append"}),
            json!({"mode": "append", "content": []}),
            json!({"mode": "append", "content": "x"}),
            json!({"mode": "append", "content": [{"type": "image", "data": "x"}]}),
            json!({"mode": "append", "content": [{"type": "text", "text": 1}]}),
            json!({"mode": "append", "content": [{"type": "text"}]}),
        ] {
            assert!(instructions(&json!({"systemPrompt": prompt})).is_err(), "{prompt}");
        }
    }

    #[test]
    fn versions_are_read_from_either_side_of_the_name() {
        assert_eq!(parse_version("codex-cli 0.164.0\n"), Some(vec![0, 164, 0]));
        assert_eq!(parse_version("2.1.312 (Claude Code)"), Some(vec![2, 1, 312]));
        assert_eq!(parse_version("v1.2"), Some(vec![1, 2]));
        assert_eq!(parse_version("no version here"), None);
        assert!(parse_version("codex-cli 0.164.0") > parse_version("codex-cli 0.147.0"));
    }

    #[test]
    fn newest_install_resolves_single_candidate_and_keeps_missing_or_paths() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("claude"), "#!/bin/sh\n").unwrap();
        std::fs::write(b.join("claude.cmd"), "@echo off\n").unwrap();
        let search = std::env::join_paths([&a, &b]).unwrap();
        if cfg!(windows) {
            assert_eq!(newest_install_in("claude", &search), b.join("claude.cmd").to_string_lossy());
        } else {
            assert_eq!(newest_install_in("claude", &search), a.join("claude").to_string_lossy());
        }
        assert_eq!(newest_install_in("nope", &search), "nope");
        assert_eq!(newest_install_in("bin/claude", &search), "bin/claude");
    }

    #[cfg(unix)]
    #[test]
    fn newest_install_compares_versions_across_path_entries() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("old");
        let new = dir.path().join("new");
        for (path, version) in [(&old, "2.9.0"), (&new, "2.10.0")] {
            std::fs::create_dir_all(path).unwrap();
            let executable = path.join("agent");
            std::fs::write(&executable, format!("#!/bin/sh\necho {version}\n")).unwrap();
            std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        for paths in [[&old, &new], [&new, &old]] {
            let search = std::env::join_paths(paths).unwrap();
            assert_eq!(newest_install_in("agent", &search), new.join("agent").to_string_lossy());
        }
    }

    #[cfg(unix)]
    #[test]
    fn newest_install_caches_versions_and_invalidates_on_change() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("old");
        let new = dir.path().join("new");
        let old_log = dir.path().join("old.log");
        let new_log = dir.path().join("new.log");
        for (path, log, version) in [(&old, &old_log, "2.9.0"), (&new, &new_log, "2.10.0")] {
            std::fs::create_dir_all(path).unwrap();
            let executable = path.join("agent");
            std::fs::write(&executable, format!("#!/bin/sh\nprintf 'x\\n' >> '{}'\necho {version}\n", log.display()))
                .unwrap();
            std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let search = std::env::join_paths([&old, &new]).unwrap();
        assert_eq!(newest_install_in("agent", &search), new.join("agent").to_string_lossy());
        assert_eq!(newest_install_in("agent", &search), new.join("agent").to_string_lossy());
        assert_eq!(std::fs::read_to_string(&old_log).unwrap().lines().count(), 1);
        assert_eq!(std::fs::read_to_string(&new_log).unwrap().lines().count(), 1);

        // Replacing the older binary with a newer version invalidates only its cache entry.
        let upgraded = old.join("agent");
        std::fs::write(&upgraded, format!("#!/bin/sh\nprintf 'x\\n' >> '{}'\necho 2.11.0\n", old_log.display()))
            .unwrap();
        std::fs::set_permissions(&upgraded, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(newest_install_in("agent", &search), upgraded.to_string_lossy());
        assert_eq!(std::fs::read_to_string(&old_log).unwrap().lines().count(), 2);
        assert_eq!(std::fs::read_to_string(&new_log).unwrap().lines().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn newest_install_deduplicates_concurrent_probes() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("old");
        let new = dir.path().join("new");
        let old_log = dir.path().join("old.log");
        let new_log = dir.path().join("new.log");
        for (path, log, version) in [(&old, &old_log, "2.9.0"), (&new, &new_log, "2.10.0")] {
            std::fs::create_dir_all(path).unwrap();
            let executable = path.join("agent");
            std::fs::write(
                &executable,
                format!("#!/bin/sh\nsleep 0.05\nprintf 'x\\n' >> '{}'\necho {version}\n", log.display()),
            )
            .unwrap();
            std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let search = std::env::join_paths([&old, &new]).unwrap();
        let expected = new.join("agent").to_string_lossy().into_owned();
        let barrier = std::sync::Barrier::new(4);
        std::thread::scope(|s| {
            let handles: Vec<_> = (0..4)
                .map(|_| {
                    s.spawn(|| {
                        barrier.wait();
                        newest_install_in("agent", &search)
                    })
                })
                .collect();
            for handle in handles {
                assert_eq!(handle.join().unwrap(), expected);
            }
        });
        assert_eq!(std::fs::read_to_string(&old_log).unwrap().lines().count(), 1);
        assert_eq!(std::fs::read_to_string(&new_log).unwrap().lines().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn newest_install_ignores_a_version_probe_that_times_out() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let slow = dir.path().join("slow");
        let fast = dir.path().join("fast");
        for path in [&slow, &fast] {
            std::fs::create_dir_all(path).unwrap();
        }
        let slow_agent = slow.join("agent");
        std::fs::write(&slow_agent, "#!/bin/sh\nsleep 30\necho 9.9.9\n").unwrap();
        std::fs::set_permissions(&slow_agent, std::fs::Permissions::from_mode(0o755)).unwrap();
        let fast_agent = fast.join("agent");
        std::fs::write(&fast_agent, "#!/bin/sh\necho 2.10.0\n").unwrap();
        std::fs::set_permissions(&fast_agent, std::fs::Permissions::from_mode(0o755)).unwrap();

        let search = std::env::join_paths([&slow, &fast]).unwrap();
        let start = Instant::now();
        assert_eq!(newest_install_in("agent", &search), fast_agent.to_string_lossy());
        assert!(start.elapsed() < VERSION_PROBE_TIMEOUT + Duration::from_secs(5));
    }
}
