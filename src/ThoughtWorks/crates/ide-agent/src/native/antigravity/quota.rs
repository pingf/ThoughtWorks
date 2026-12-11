//! Quota / usage-limit fetching and parsing for the native Antigravity CLI (`agy`).
//!
//! `agy --print "/usage" --output-format json --print-timeout 15s` runs locally with zero LLM
//! turns and returns the user's current model-group quota buckets (5-hour and weekly limits)
//! together with ISO-8601 reset timestamps.

use crate::model::AgentLimit;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

const QUOTA_TIMEOUT: Duration = Duration::from_secs(25);
/// Successful quota responses are reused by automatic refreshes for 3 minutes.
pub(crate) const QUOTA_CACHE_TTL: Duration = Duration::from_secs(180);
/// Exponential backoff for transient failures (network/timeout): 2m -> 5m -> 10m.
pub(crate) const QUOTA_BACKOFF_STEPS: [Duration; 3] = [
    Duration::from_secs(120),
    Duration::from_secs(300),
    Duration::from_secs(600),
];
/// Immediate circuit-breaker cooldown when `/usage` is blocked by region eligibility or auth.
pub(crate) const QUOTA_BLOCKED_COOLDOWN: Duration = Duration::from_secs(600);

static TRACKER: LazyLock<Mutex<QuotaTracker>> = LazyLock::new(|| Mutex::new(QuotaTracker::default()));

#[derive(Debug, PartialEq)]
pub(crate) enum AutoFetchPlan {
    /// Fresh cached limits are still within [`QUOTA_CACHE_TTL`].
    UseCached(Vec<AgentLimit>),
    /// Circuit breaker is open after a previous failure; skip spawning `agy`.
    SkipCooldown { remaining: Duration, last_error: Option<String> },
    /// Another quota fetch for the same key is already running.
    SkipInFlight,
    /// Caller holds the in-flight slot for `generation` and should execute the CLI fetch.
    Fetch(u64),
}

#[derive(Debug)]
pub(crate) enum AutoQuotaOutcome {
    /// Quota buckets obtained from cache or a fresh CLI fetch.
    Limits(Vec<AgentLimit>),
    /// Automatic fetch was suppressed by the circuit breaker or an in-flight fetch.
    Skipped,
    /// Fresh fetch ran and failed (circuit breaker has been updated).
    Failed(String),
}

#[derive(Debug, Default)]
pub(crate) struct QuotaTracker {
    key: Option<(String, String)>,
    generation: u64,
    in_flight_gen: Option<u64>,
    cached: Option<(Instant, Vec<AgentLimit>)>,
    consecutive_failures: u32,
    cooldown_until: Option<Instant>,
    last_error: Option<String>,
}

impl QuotaTracker {
    fn ensure_key(&mut self, key: (String, String)) {
        if self.key.as_ref() != Some(&key) {
            self.key = Some(key);
            self.generation = self.generation.wrapping_add(1);
            self.in_flight_gen = None;
            self.cached = None;
            self.consecutive_failures = 0;
            self.cooldown_until = None;
            self.last_error = None;
        }
    }

    pub(crate) fn cached_limits(&self, key: &(String, String)) -> Vec<AgentLimit> {
        if self.key.as_ref() == Some(key)
            && let Some((_, limits)) = &self.cached
        {
            return limits.clone();
        }
        Vec::new()
    }

    pub(crate) fn reset(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.in_flight_gen = None;
        self.cached = None;
        self.consecutive_failures = 0;
        self.cooldown_until = None;
        self.last_error = None;
    }

    pub(crate) fn plan_auto_fetch(&mut self, key: (String, String), now: Instant) -> AutoFetchPlan {
        self.ensure_key(key);
        if let Some((fetched_at, limits)) = &self.cached
            && now.saturating_duration_since(*fetched_at) < QUOTA_CACHE_TTL
        {
            return AutoFetchPlan::UseCached(limits.clone());
        }
        if self.in_flight_gen == Some(self.generation) {
            return AutoFetchPlan::SkipInFlight;
        }
        if let Some(until) = self.cooldown_until
            && now < until
        {
            return AutoFetchPlan::SkipCooldown {
                remaining: until.saturating_duration_since(now),
                last_error: self.last_error.clone(),
            };
        }
        self.in_flight_gen = Some(self.generation);
        AutoFetchPlan::Fetch(self.generation)
    }

    pub(crate) fn begin_manual_fetch(&mut self, key: (String, String)) -> u64 {
        self.ensure_key(key);
        self.cooldown_until = None;
        self.in_flight_gen = Some(self.generation);
        self.generation
    }

    pub(crate) fn record_result(&mut self, generation: u64, now: Instant, result: &Result<Vec<AgentLimit>, String>) {
        if self.in_flight_gen == Some(generation) {
            self.in_flight_gen = None;
        }
        if self.generation != generation {
            return;
        }
        match result {
            Ok(limits) => {
                self.consecutive_failures = 0;
                self.cooldown_until = None;
                self.last_error = None;
                if !limits.is_empty() {
                    self.cached = Some((now, limits.clone()));
                }
            }
            Err(err) => {
                self.consecutive_failures = self.consecutive_failures.saturating_add(1);
                let cooldown = failure_cooldown(err, self.consecutive_failures);
                self.cooldown_until = Some(now + cooldown);
                self.last_error = Some(err.clone());
            }
        }
    }

    pub(crate) fn clear_in_flight(&mut self, generation: u64) {
        if self.in_flight_gen == Some(generation) {
            self.in_flight_gen = None;
        }
    }
}

/// Ensures `in_flight_gen` is released even if the async fetch future is cancelled/dropped.
struct InFlightGuard<'a> {
    tracker: &'a Mutex<QuotaTracker>,
    generation: u64,
    armed: bool,
}

impl<'a> InFlightGuard<'a> {
    fn new(tracker: &'a Mutex<QuotaTracker>, generation: u64) -> Self {
        Self { tracker, generation, armed: true }
    }

    fn finish(mut self, result: &Result<Vec<AgentLimit>, String>) {
        self.armed = false;
        self.tracker.lock().record_result(self.generation, Instant::now(), result);
    }
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.tracker.lock().clear_in_flight(self.generation);
        }
    }
}

pub(crate) fn is_blocked_error(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    lower.contains("eligibility check failed")
        || lower.contains("not eligible")
        || lower.contains("not currently available in your location")
        || lower.contains("not logged into")
        || lower.contains("not authenticated")
}

pub(crate) fn failure_cooldown(error: &str, consecutive_failures: u32) -> Duration {
    if is_blocked_error(error) {
        return QUOTA_BLOCKED_COOLDOWN;
    }
    let idx = (consecutive_failures.saturating_sub(1) as usize).min(QUOTA_BACKOFF_STEPS.len() - 1);
    QUOTA_BACKOFF_STEPS[idx]
}

fn tracker_key(program: &str, env: &[(String, String)]) -> (String, String) {
    (program.to_owned(), crate::agent_proxy_fingerprint(env))
}

/// Returns any cached quota buckets for `(program, active proxy)` without spawning `agy`.
pub(crate) fn cached_limits(program: &str, env: &[(String, String)]) -> Vec<AgentLimit> {
    let key = tracker_key(program, env);
    TRACKER.lock().cached_limits(&key)
}

/// Clears cached quota buckets and any active failure cooldown (e.g. on sign-in or sign-out).
pub(crate) fn reset_cache() {
    TRACKER.lock().reset();
}

/// Automatic background quota fetch: reuses fresh cached buckets, deduplicates concurrent fetches,
/// and suppresses retries during circuit-breaker cooldowns after network/eligibility failures.
pub(crate) async fn fetch_quota_auto(program: &str, env: &[(String, String)], cwd: &Path) -> AutoQuotaOutcome {
    let key = tracker_key(program, env);
    let generation = match TRACKER.lock().plan_auto_fetch(key, Instant::now()) {
        AutoFetchPlan::UseCached(limits) => return AutoQuotaOutcome::Limits(limits),
        AutoFetchPlan::SkipInFlight => {
            tracing::debug!(program, "Skipping Antigravity auto quota refresh: fetch already in flight");
            return AutoQuotaOutcome::Skipped;
        }
        AutoFetchPlan::SkipCooldown { remaining, last_error } => {
            tracing::debug!(
                program,
                cooldown_secs = remaining.as_secs(),
                last_error = last_error.as_deref().unwrap_or(""),
                "Skipping Antigravity auto quota refresh during failure cooldown"
            );
            return AutoQuotaOutcome::Skipped;
        }
        AutoFetchPlan::Fetch(generation) => generation,
    };

    let guard = InFlightGuard::new(&TRACKER, generation);
    let result = fetch_quota(program, env, cwd).await;
    guard.finish(&result);
    match result {
        Ok(limits) => AutoQuotaOutcome::Limits(limits),
        Err(err) => AutoQuotaOutcome::Failed(err),
    }
}

/// Explicit user-initiated quota refresh: bypasses both cache TTL and circuit-breaker cooldown,
/// then refreshes cache or backoff state based on the outcome.
pub(crate) async fn fetch_quota_manual(
    program: &str,
    env: &[(String, String)],
    cwd: &Path,
) -> Result<Vec<AgentLimit>, String> {
    let key = tracker_key(program, env);
    let generation = TRACKER.lock().begin_manual_fetch(key);
    let guard = InFlightGuard::new(&TRACKER, generation);
    let result = fetch_quota(program, env, cwd).await;
    guard.finish(&result);
    result
}

const QUOTA_ARGS: [&str; 6] = ["--print", "/usage", "--output-format", "json", "--print-timeout", "15s"];

#[derive(Debug)]
pub(crate) struct QuotaCommand {
    pub command: std::process::Command,
    pub proxy_summary: String,
    pub display_command: String,
}

/// Builds the `agy --print /usage` child command. When a proxy is active, injects
/// `ALL_PROXY=... HTTPS_PROXY=... HTTP_PROXY=... GRPC_PROXY=...` ahead of `agy`
/// (via `env` on Unix and explicit process env variables on all platforms).
pub(crate) fn build_quota_command_with(
    program: &str,
    env: &[(String, String)],
    shell_env: &[(std::ffi::OsString, std::ffi::OsString)],
    include_process_env: bool,
    cwd: &Path,
    global_proxy: &ide_core::proxy_settings::ProxySettings,
) -> Result<QuotaCommand, String> {
    let resolved = crate::resolve_strict_agent_proxy_with(env, shell_env, include_process_env, global_proxy)?;

    let mut cmd = if let Some(ref proxy) = resolved.proxy_url {
        #[cfg(unix)]
        {
            let env_bin = if Path::new("/usr/bin/env").is_file() { "/usr/bin/env" } else { "env" };
            let mut cmd = std::process::Command::new(env_bin);
            cmd.args([
                format!("ALL_PROXY={proxy}"),
                format!("HTTPS_PROXY={proxy}"),
                format!("HTTP_PROXY={proxy}"),
                format!("GRPC_PROXY={proxy}"),
                program.to_owned(),
            ]);
            cmd.args(QUOTA_ARGS);
            cmd
        }
        #[cfg(not(unix))]
        {
            let mut cmd = std::process::Command::new(program);
            cmd.args(QUOTA_ARGS);
            cmd
        }
    } else {
        let mut cmd = std::process::Command::new(program);
        cmd.args(QUOTA_ARGS);
        cmd
    };

    cmd.current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    cmd.envs(shell_env.iter().map(|(k, v)| (k, v)))
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    ide_core::process::prepare(&mut cmd);
    let _ = crate::apply_strict_agent_proxy_command_with(&mut cmd, env, global_proxy, true)?;
    if let Some(ref proxy) = resolved.proxy_url {
        for key in [
            "ALL_PROXY",
            "HTTPS_PROXY",
            "HTTP_PROXY",
            "GRPC_PROXY",
            "all_proxy",
            "https_proxy",
            "http_proxy",
            "grpc_proxy",
        ] {
            cmd.env(key, proxy);
        }
    }

    let display_command = if let Some(ref proxy) = resolved.proxy_url {
        let redacted = crate::redact_proxy_url(proxy);
        format!(
            "ALL_PROXY={redacted} HTTPS_PROXY={redacted} HTTP_PROXY={redacted} GRPC_PROXY={redacted} {program} {}",
            QUOTA_ARGS.join(" ")
        )
    } else {
        format!("{program} {}", QUOTA_ARGS.join(" "))
    };

    Ok(QuotaCommand { command: cmd, proxy_summary: resolved.summary, display_command })
}

/// Runs `<program> --print /usage --output-format json --print-timeout 15s` and parses its quota buckets.
pub(crate) async fn fetch_quota(
    program: &str,
    env: &[(String, String)],
    cwd: &Path,
) -> Result<Vec<AgentLimit>, String> {
    let shell_env: Vec<_> = ide_core::process::shell_env_in(cwd).collect();
    let global_proxy = ide_core::proxy_settings::proxy();
    let QuotaCommand { command, proxy_summary, display_command } =
        build_quota_command_with(program, env, &shell_env, true, cwd, &global_proxy)?;
    let mut cmd = tokio::process::Command::from(command);
    cmd.kill_on_drop(true);
    tracing::debug!(command = %display_command, proxy = %proxy_summary, "Fetching Antigravity usage quota");

    let output = tokio::time::timeout(QUOTA_TIMEOUT, cmd.output())
        .await
        .map_err(|_| format!("Timed out fetching Antigravity usage quota (proxy: {proxy_summary})"))?
        .map_err(|e| format!("Failed to run `{display_command}`: {e} (proxy: {proxy_summary})"))?;

    let stdout = ide_core::output_encoding::decode_tool_output(&output.stdout);
    if !output.status.success() {
        let stderr = ide_core::output_encoding::decode_tool_output(&output.stderr);
        let detail = if !stderr.trim().is_empty() { stderr.trim() } else { stdout.trim() };
        return Err(if detail.is_empty() {
            format!("Antigravity usage command exited with {} (proxy: {proxy_summary})", output.status)
        } else {
            format!("{detail} (proxy: {proxy_summary})")
        });
    }
    parse_usage_json(&stdout).map_err(|e| format!("{e} (proxy: {proxy_summary})"))
}

/// Parses the JSON object printed by `agy --print "/usage" --output-format json`.
pub(crate) fn parse_usage_json(stdout: &str) -> Result<Vec<AgentLimit>, String> {
    // Some CLI versions emit spinner/status lines before the final JSON line; scan from the end.
    let value: Value = stdout
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| line.starts_with('{') && line.ends_with('}'))
        .and_then(|line| serde_json::from_str(line).ok())
        .or_else(|| serde_json::from_str(stdout.trim()).ok())
        .ok_or_else(|| "Antigravity usage output was not valid JSON".to_owned())?;

    if value.get("status").and_then(Value::as_str).is_some_and(|s| !s.eq_ignore_ascii_case("SUCCESS")) {
        let msg = value
            .get("error")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("Antigravity usage query failed");
        return Err(msg.to_owned());
    }

    let groups = value
        .pointer("/command/data/groups")
        .or_else(|| value.pointer("/data/groups"))
        .or_else(|| value.get("groups"))
        .and_then(Value::as_array);
    let Some(groups) = groups else {
        return Ok(Vec::new());
    };

    let mut out = Vec::new();
    for group in groups {
        let group_name = group.get("name").and_then(Value::as_str).unwrap_or_default();
        let Some(buckets) = group.get("buckets").and_then(Value::as_array) else { continue };
        for bucket in buckets {
            let remaining = bucket
                .get("remaining_fraction")
                .or_else(|| bucket.get("remainingFraction"))
                .and_then(Value::as_f64)
                .or_else(|| {
                    bucket
                        .get("remaining_percent")
                        .or_else(|| bucket.get("remainingPercent"))
                        .and_then(Value::as_f64)
                        .map(|p| p / 100.0)
                });
            let Some(remaining) = remaining else { continue };
            if !remaining.is_finite() {
                continue;
            }
            let used_percent = ((1.0 - remaining) * 100.0).clamp(0.0, 100.0);
            let resets_ms = bucket
                .get("reset_time")
                .or_else(|| bucket.get("resetTime"))
                .and_then(Value::as_str)
                .and_then(parse_rfc3339_ms);
            let window = bucket_window_key(
                bucket.get("id").and_then(Value::as_str),
                group_name,
                bucket.get("window").and_then(Value::as_str),
            );
            out.push(AgentLimit { window, used_percent, resets_ms });
        }
    }
    Ok(out)
}

fn bucket_window_key(id: Option<&str>, group_name: &str, window: Option<&str>) -> String {
    match id {
        Some("gemini-5h") => "antigravity_gemini_5h".into(),
        Some("gemini-weekly") => "antigravity_gemini_weekly".into(),
        Some("3p-5h") => "antigravity_3p_5h".into(),
        Some("3p-weekly") => "antigravity_3p_weekly".into(),
        Some(other) if !other.is_empty() => format!("antigravity_{}", other.replace('-', "_")),
        _ => {
            let g: String = group_name
                .to_ascii_lowercase()
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                .collect();
            let w = window.unwrap_or("quota");
            format!("antigravity_{}_{}", g.trim_matches('_'), w)
        }
    }
}

/// Serializes `limits` into a `thoughtworks_limits` ACP `session/update` payload.
pub(crate) fn limits_update_value(limits: &[AgentLimit]) -> Value {
    let entries: Vec<Value> = limits
        .iter()
        .map(|l| {
            json!({
                "window": l.window,
                "usedPercent": l.used_percent,
                "resetsMs": l.resets_ms,
            })
        })
        .collect();
    json!({ "sessionUpdate": crate::LIMITS_UPDATE, "limits": entries })
}

/// Parses an RFC 3339 timestamp (`YYYY-MM-DDTHH:MM:SS(.frac)?(Z|±HH:MM)`) into Unix epoch milliseconds.
pub(crate) fn parse_rfc3339_ms(s: &str) -> Option<f64> {
    let s = s.trim();
    let bytes = s.as_bytes();
    if bytes.len() < 20 || bytes[4] != b'-' || bytes[7] != b'-' || !matches!(bytes[10], b'T' | b't' | b' ') {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: u32 = s.get(5..7)?.parse().ok()?;
    let day: u32 = s.get(8..10)?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    if bytes[13] != b':' || bytes[16] != b':' {
        return None;
    }
    let hour: u32 = s.get(11..13)?.parse().ok()?;
    let min: u32 = s.get(14..16)?.parse().ok()?;
    let sec: u32 = s.get(17..19)?.parse().ok()?;
    if hour > 23 || min > 59 || sec > 60 {
        return None;
    }

    let mut rest = &s[19..];
    let mut millis: i64 = 0;
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digits = after_dot.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        let frac = &after_dot[..digits];
        let scaled = match digits {
            1 => frac.parse::<i64>().ok()? * 100,
            2 => frac.parse::<i64>().ok()? * 10,
            _ => frac[..3].parse::<i64>().ok()?,
        };
        millis = scaled;
        rest = &after_dot[digits..];
    }

    let offset_secs: i64 = if rest.eq_ignore_ascii_case("Z") {
        0
    } else if rest.len() == 6 && matches!(rest.as_bytes()[0], b'+' | b'-') && rest.as_bytes()[3] == b':' {
        let sign: i64 = if rest.as_bytes()[0] == b'+' { 1 } else { -1 };
        let oh: i64 = rest[1..3].parse().ok()?;
        let om: i64 = rest[4..6].parse().ok()?;
        if oh > 23 || om > 59 {
            return None;
        }
        sign * (oh * 3600 + om * 60)
    } else {
        return None;
    };

    let days = days_from_civil(year, month, day)?;
    let secs = days * 86_400 + i64::from(hour) * 3600 + i64::from(min) * 60 + i64::from(sec) - offset_secs;
    Some((secs * 1000 + millis) as f64)
}

/// Howard Hinnant's civil-from-days inverse: days since 1970-01-01.
fn days_from_civil(year: i64, month: u32, day: u32) -> Option<i64> {
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
            if leap { 29 } else { 28 }
        }
        _ => return None,
    };
    if day == 0 || day > max_day {
        return None;
    }
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + u64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe as i64 - 719_468)
}
