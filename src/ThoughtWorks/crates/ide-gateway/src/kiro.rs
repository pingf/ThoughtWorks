//! Kiro CLI authentication, model discovery, and upstream execution for Model Gateway
//! (unlocked by official plugin `thoughtworks.kiro-provider`).
//!
//! At most one Kiro [`ModelProvider`] (`https://kiro.dev`) may be bound at a time;
//! binding another account requires unbinding the existing Kiro provider first.

use std::{
    collections::BTreeSet,
    path::PathBuf,
    time::{Duration, Instant},
};

use ide_core::{IdeError, IdeResult, error::ErrorKind};
use reqwest::Url;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::time::timeout_at;
use tokio_util::sync::CancellationToken;

use crate::{
    KiroProviderStatus, ModelProvider, ProviderProbe,
    cursor::{CursorCompletion, CursorExecError, ExtractedImage, classify_cursor_error, write_scratch_images},
};

pub const KIRO_BASE_URL: &str = "https://kiro.dev";
const STATUS_TIMEOUT: Duration = Duration::from_secs(20);
const LOGIN_TIMEOUT: Duration = Duration::from_secs(180);
const MODEL_DISCOVER_TIMEOUT: Duration = Duration::from_secs(20);

/// Returns `true` when `provider.base_url` targets Kiro (`kiro.dev` / `*.kiro.dev`).
pub(crate) fn is_kiro_provider(provider: &ModelProvider) -> bool {
    let Ok(url) = Url::parse(&provider.base_url) else {
        return false;
    };
    url.host_str().is_some_and(|h| {
        let lower = h.to_ascii_lowercase();
        lower == "kiro.dev" || lower.ends_with(".kiro.dev")
    })
}

pub(crate) fn default_kiro_models() -> Vec<String> {
    vec![
        "auto".into(),
        "claude-sonnet-4.6".into(),
        "claude-opus-4.6".into(),
        "claude-haiku-4.5".into(),
    ]
}

fn find_kiro_binary() -> IdeResult<PathBuf> {
    let path = ide_core::process::host_var_os("PATH")
        .or_else(|| ide_core::process::shell_env().find(|(k, _)| *k == "PATH").map(|(_, v)| v.to_owned()))
        .unwrap_or_default();
    let search = ide_core::process::with_user_path(&path);
    for name in ["kiro-cli", "kiro"] {
        if let Some(found) = ide_core::process::find_executable(name, &search) {
            return Ok(found);
        }
    }
    Err(IdeError::unavailable(
        "Kiro CLI (`kiro-cli`) was not found on PATH. Install Kiro CLI to bind and route a Kiro provider.",
    ))
}

fn configure_kiro_command(cmd: &mut tokio::process::Command) {
    ide_core::process::prepare(cmd.as_std_mut());
    for (k, v) in ide_core::process::shell_env() {
        cmd.env(k, v);
    }
    ide_core::proxy_settings::apply_scope_env(cmd.as_std_mut(), ide_core::proxy_settings::ProxyScope::Agent);
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ParsedWhoami {
    pub authenticated: bool,
    pub account: Option<String>,
    pub account_type: Option<String>,
    pub start_url: Option<String>,
    pub region: Option<String>,
}

fn normalize_account_type(raw: Option<&str>) -> Option<String> {
    let s = raw?.trim();
    if s.is_empty() {
        return None;
    }
    let label = match s.to_ascii_lowercase().as_str() {
        "iamidentitycenter" | "iam_identity_center" | "idc" => "IAM Identity Center",
        "builderid" | "builder_id" => "Builder ID",
        "social" => "Social",
        _ => return Some(s.to_owned()),
    };
    Some(label.to_owned())
}

/// Parses output from `kiro-cli whoami --format json` (which may append a plain-text `Profile:` footer).
pub(crate) fn parse_whoami_output(stdout: &str) -> ParsedWhoami {
    for line in stdout.lines().map(str::trim) {
        if !(line.starts_with('{') && line.ends_with('}')) {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<Value>(line)
            && v.is_object()
        {
            let account = ["email", "userEmail", "username", "account"]
                .into_iter()
                .find_map(|k| v.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned));
            let account_type = normalize_account_type(
                v.get("accountType").or_else(|| v.get("account_type")).and_then(Value::as_str),
            );
            let start_url = v
                .get("startUrl")
                .or_else(|| v.get("start_url"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let region = v
                .get("region")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let authenticated = account.is_some() || account_type.is_some() || start_url.is_some();
            return ParsedWhoami { authenticated, account, account_type, start_url, region };
        }
    }

    let lower = stdout.to_ascii_lowercase();
    if lower.contains("not logged in") || lower.contains("unauthenticated") {
        return ParsedWhoami::default();
    }
    if lower.contains("logged in") {
        let email = stdout.lines().find_map(|line| {
            line.trim()
                .strip_prefix("Email:")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        });
        return ParsedWhoami { authenticated: true, account: email, ..Default::default() };
    }
    ParsedWhoami::default()
}

/// Parses output from `kiro-cli chat --list-models --format json`.
pub(crate) fn parse_models_json(stdout: &str) -> Vec<String> {
    let trimmed = stdout.trim();
    let parsed = serde_json::from_str::<Value>(trimmed).ok().or_else(|| {
        trimmed
            .lines()
            .rev()
            .map(str::trim)
            .find(|l| l.starts_with('{') && l.ends_with('}'))
            .and_then(|l| serde_json::from_str::<Value>(l).ok())
    });
    let Some(v) = parsed else {
        return Vec::new();
    };
    let mut models = Vec::new();
    let mut seen = BTreeSet::new();
    if let Some(arr) = v.get("models").and_then(Value::as_array) {
        for item in arr {
            let id = item
                .get("model_id")
                .or_else(|| item.get("modelId"))
                .or_else(|| item.get("id"))
                .or_else(|| item.get("model_name"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(id) = id
                && seen.insert(id.to_owned())
            {
                models.push(id.to_owned());
            }
        }
    }
    models
}

fn build_suggested_name(account: Option<&str>, account_type: Option<&str>) -> String {
    match (account, account_type) {
        (Some(email), Some(kind)) => format!("Kiro ({email} · {kind})"),
        (Some(email), None) => format!("Kiro ({email})"),
        (None, Some(kind)) => format!("Kiro ({kind})"),
        (None, None) => "Kiro".to_owned(),
    }
}

/// Checks local `kiro-cli` authentication status and discovers available models when signed in.
pub(crate) async fn status() -> IdeResult<KiroProviderStatus> {
    let binary = find_kiro_binary()?;
    let mut cmd = tokio::process::Command::new(&binary);
    configure_kiro_command(&mut cmd);
    cmd.args(["whoami", "--format", "json"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);

    let output = tokio::time::timeout(STATUS_TIMEOUT, cmd.output())
        .await
        .map_err(|_| IdeError::new(ErrorKind::TimedOut, "Timed out checking Kiro login status"))?
        .map_err(|e| IdeError::unavailable(format!("Failed to run kiro-cli whoami: {e}")))?;

    let stdout = ide_core::output_encoding::decode_tool_output(&output.stdout);
    let parsed = if output.status.success() { parse_whoami_output(&stdout) } else { ParsedWhoami::default() };

    let models = if parsed.authenticated {
        match probe_models(MODEL_DISCOVER_TIMEOUT).await {
            Ok(found) if !found.models.is_empty() => found.models,
            _ => default_kiro_models(),
        }
    } else {
        Vec::new()
    };

    let suggested_name = build_suggested_name(parsed.account.as_deref(), parsed.account_type.as_deref());

    Ok(KiroProviderStatus {
        authenticated: parsed.authenticated,
        account: parsed.account,
        account_type: parsed.account_type,
        start_url: parsed.start_url,
        region: parsed.region,
        suggested_name,
        base_url: KIRO_BASE_URL.to_owned(),
        models,
    })
}

/// Runs `kiro-cli login` with the chosen login method (`free` | `pro` | `google` | `github`),
/// then returns the refreshed [`KiroProviderStatus`].
pub(crate) async fn login(
    method: &str,
    identity_provider: Option<&str>,
    region: Option<&str>,
) -> IdeResult<KiroProviderStatus> {
    let binary = find_kiro_binary()?;
    let mut args: Vec<String> = vec!["login".into()];
    match method.trim().to_ascii_lowercase().as_str() {
        "" | "free" | "builder-id" => {
            args.push("--license".into());
            args.push("free".into());
        }
        "pro" | "idc" | "iam-identity-center" => {
            args.push("--license".into());
            args.push("pro".into());
            if let Some(url) = identity_provider.map(str::trim).filter(|s| !s.is_empty()) {
                args.push("--identity-provider".into());
                args.push(url.to_owned());
            }
            if let Some(reg) = region.map(str::trim).filter(|s| !s.is_empty()) {
                args.push("--region".into());
                args.push(reg.to_owned());
            }
        }
        "google" => {
            args.push("--social".into());
            args.push("google".into());
        }
        "github" => {
            args.push("--social".into());
            args.push("github".into());
        }
        other => {
            return Err(IdeError::invalid(format!("unsupported Kiro login method: {other}")));
        }
    }

    let mut cmd = tokio::process::Command::new(&binary);
    configure_kiro_command(&mut cmd);
    cmd.args(&args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);

    let output = tokio::time::timeout(LOGIN_TIMEOUT, cmd.output())
        .await
        .map_err(|_| IdeError::new(ErrorKind::TimedOut, "Timed out waiting for Kiro sign-in to complete"))?
        .map_err(|e| IdeError::unavailable(format!("Failed to run kiro-cli login: {e}")))?;

    if !output.status.success() {
        let stdout = ide_core::output_encoding::decode_tool_output(&output.stdout);
        let stderr = ide_core::output_encoding::decode_tool_output(&output.stderr);
        let detail = if !stderr.trim().is_empty() { stderr.trim() } else { stdout.trim() };
        return Err(IdeError::internal(if detail.is_empty() {
            format!("kiro-cli login exited with {}", output.status)
        } else {
            detail.to_owned()
        }));
    }

    status().await
}

/// Signs out of the local `kiro-cli` session via `kiro-cli logout`.
pub(crate) async fn logout() -> IdeResult<()> {
    let binary = find_kiro_binary()?;
    let mut cmd = tokio::process::Command::new(&binary);
    configure_kiro_command(&mut cmd);
    cmd.arg("logout")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);

    let output = tokio::time::timeout(STATUS_TIMEOUT, cmd.output())
        .await
        .map_err(|_| IdeError::new(ErrorKind::TimedOut, "Timed out signing out of Kiro"))?
        .map_err(|e| IdeError::unavailable(format!("Failed to run kiro-cli logout: {e}")))?;

    if !output.status.success() {
        let stdout = ide_core::output_encoding::decode_tool_output(&output.stdout);
        let stderr = ide_core::output_encoding::decode_tool_output(&output.stderr);
        let detail = if !stderr.trim().is_empty() { stderr.trim() } else { stdout.trim() };
        return Err(IdeError::internal(if detail.is_empty() {
            format!("kiro-cli logout exited with {}", output.status)
        } else {
            detail.to_owned()
        }));
    }
    Ok(())
}

/// Probes live models available to the active `kiro-cli` account.
pub(crate) async fn probe_models(timeout: Duration) -> IdeResult<ProviderProbe> {
    let started = Instant::now();
    let binary = find_kiro_binary()?;
    let mut cmd = tokio::process::Command::new(&binary);
    configure_kiro_command(&mut cmd);
    cmd.args(["chat", "--list-models", "--format", "json"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);

    let output = tokio::time::timeout(timeout, cmd.output())
        .await
        .map_err(|_| IdeError::new(ErrorKind::TimedOut, "Kiro model discovery timed out"))?
        .map_err(|e| IdeError::unavailable(format!("Failed to run kiro-cli chat --list-models: {e}")))?;

    let stdout = ide_core::output_encoding::decode_tool_output(&output.stdout);
    let stderr = ide_core::output_encoding::decode_tool_output(&output.stderr);
    if !output.status.success() {
        let detail = if !stderr.trim().is_empty() { stderr.trim() } else { stdout.trim() };
        return Err(IdeError::new(
            ErrorKind::Protocol,
            if detail.is_empty() {
                format!("kiro-cli chat --list-models exited with {}", output.status)
            } else {
                detail.to_owned()
            },
        ));
    }

    let models = parse_models_json(&stdout);
    Ok(ProviderProbe { models, latency_ms: started.elapsed().as_millis() as u64 })
}

/// Executes a single read-only completion via `kiro-cli chat --no-interactive --trust-workspace
/// --output-format stream-json --model <model>` inside an isolated scratch directory.
/// When images are attached, they are materialized inside the scratch directory and read-only
/// `fs_read` is permitted so Kiro can inspect them.
pub(crate) async fn run_completion(
    model: &str,
    prompt: &str,
    images: &[ExtractedImage],
    deadline: tokio::time::Instant,
    cancel: &CancellationToken,
) -> Result<CursorCompletion, CursorExecError> {
    let binary = find_kiro_binary().map_err(|e| CursorExecError { status: 503, message: e.message })?;
    let scratch = tempfile::tempdir()
        .map_err(|e| CursorExecError { status: 500, message: format!("failed to create scratch workspace: {e}") })?;
    write_scratch_images(scratch.path(), images)?;

    let trust_tools = if images.is_empty() { "--trust-tools=" } else { "--trust-tools=fs_read" };
    let mut cmd = tokio::process::Command::new(&binary);
    configure_kiro_command(&mut cmd);
    cmd.args([
        "chat",
        "--no-interactive",
        "--trust-workspace",
        trust_tools,
        "--output-format",
        "stream-json",
        "--model",
        model,
    ])
    .current_dir(scratch.path())
    .stdin(std::process::Stdio::piped())
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::piped())
    .kill_on_drop(true);

    let mut child = cmd
        .spawn()
        .map_err(|e| CursorExecError { status: 502, message: format!("failed to launch kiro-cli: {e}") })?;

    if let Some(mut stdin) = child.stdin.take() {
        use tokio::io::AsyncWriteExt;
        let _ = stdin.write_all(prompt.as_bytes()).await;
        let _ = stdin.write_all(b"\n").await;
        let _ = stdin.shutdown().await;
    }

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| CursorExecError { status: 502, message: "kiro-cli stdout unavailable".into() })?;
    let stderr = child.stderr.take();

    let stderr_task = tokio::spawn(async move {
        let mut buf = String::new();
        if let Some(mut err) = stderr {
            use tokio::io::AsyncReadExt;
            let _ = err.read_to_string(&mut buf).await;
        }
        buf
    });

    let mut reader = BufReader::new(stdout).lines();
    let mut accumulated = String::new();
    let mut final_text: Option<String> = None;
    let mut stream_error: Option<String> = None;

    loop {
        let next = tokio::select! {
            _ = cancel.cancelled() => {
                let _ = child.kill().await;
                return Err(CursorExecError { status: 503, message: "gateway stopped".into() });
            }
            line = timeout_at(deadline, reader.next_line()) => match line {
                Ok(Ok(l)) => l,
                Ok(Err(e)) => {
                    let _ = child.kill().await;
                    return Err(CursorExecError { status: 502, message: format!("kiro-cli read failed: {e}") });
                }
                Err(_) => {
                    let _ = child.kill().await;
                    return Err(CursorExecError { status: 504, message: "kiro-cli request timed out".into() });
                }
            }
        };
        let Some(line) = next else { break };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(event) = serde_json::from_str::<Value>(trimmed) {
            let kind = event.get("type").and_then(Value::as_str).unwrap_or_default();
            match kind {
                "sessionUpdate" => {
                    if event.pointer("/data/update/sessionUpdate").and_then(Value::as_str) == Some("agent_message_chunk")
                        && let Some(text) = event.pointer("/data/update/content/text").and_then(Value::as_str)
                    {
                        accumulated.push_str(text);
                    }
                }
                "runFinished" => {
                    let status = event.pointer("/data/status").and_then(Value::as_str).unwrap_or("success");
                    if !status.eq_ignore_ascii_case("success") {
                        stream_error = event
                            .pointer("/data/error")
                            .or_else(|| event.pointer("/data/message"))
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                            .or_else(|| Some(format!("kiro-cli run finished with status: {status}")));
                    } else if let Some(text) = event.pointer("/data/finalText").and_then(Value::as_str) {
                        final_text = Some(text.to_owned());
                    }
                }
                "error" | "runFailed" => {
                    stream_error = event
                        .pointer("/data/message")
                        .or_else(|| event.pointer("/data/error"))
                        .or_else(|| event.get("message"))
                        .or_else(|| event.get("error"))
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                }
                _ => {}
            }
        }
    }

    let exit = tokio::select! {
        _ = cancel.cancelled() => {
            let _ = child.kill().await;
            return Err(CursorExecError { status: 503, message: "gateway stopped".into() });
        }
        r = timeout_at(deadline, child.wait()) => match r {
            Ok(Ok(status)) => status,
            Ok(Err(e)) => return Err(CursorExecError { status: 502, message: format!("kiro-cli wait failed: {e}") }),
            Err(_) => {
                let _ = child.kill().await;
                return Err(CursorExecError { status: 504, message: "kiro-cli request timed out".into() });
            }
        }
    };
    let stderr_text = stderr_task.await.unwrap_or_default();

    if let Some(err) = stream_error {
        return Err(classify_cursor_error(&err));
    }
    if !exit.success() {
        let detail = if !stderr_text.trim().is_empty() {
            stderr_text.trim().to_owned()
        } else if !accumulated.trim().is_empty() {
            accumulated.trim().to_owned()
        } else {
            format!("kiro-cli exited with {exit}")
        };
        return Err(classify_cursor_error(&detail));
    }

    let text = match final_text {
        Some(res) if !res.is_empty() => res,
        _ => accumulated,
    };

    Ok(CursorCompletion { text, input_tokens: None, output_tokens: None })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{GatewayConfig, ModelProtocol};

    #[test]
    fn detects_kiro_provider_by_base_url() {
        let p = ModelProvider {
            id: "k1".into(),
            name: "Kiro".into(),
            protocol: ModelProtocol::OpenAi,
            base_url: KIRO_BASE_URL.into(),
            enabled: true,
            models: vec![],
            has_api_key: false,
        };
        assert!(is_kiro_provider(&p));
    }

    #[test]
    fn parses_kiro_whoami_json_with_profile_footer() {
        let raw = r#"{"accountType":"IamIdentityCenter","startUrl":"https://d-9066607f5c.awsapps.com/start/","region":"us-east-1","email":"alice@example.com"}

Profile:
KiroProfile-us-east-1
arn:aws:codewhisperer:us-east-1:123456789012:profile/ABC
"#;
        let parsed = parse_whoami_output(raw);
        assert!(parsed.authenticated);
        assert_eq!(parsed.account.as_deref(), Some("alice@example.com"));
        assert_eq!(parsed.account_type.as_deref(), Some("IAM Identity Center"));
        assert_eq!(parsed.region.as_deref(), Some("us-east-1"));
        assert_eq!(
            build_suggested_name(parsed.account.as_deref(), parsed.account_type.as_deref()),
            "Kiro (alice@example.com · IAM Identity Center)"
        );
    }

    #[test]
    fn parses_kiro_list_models_json() {
        let raw = r#"{"models":[{"model_name":"auto","model_id":"auto"},{"model_name":"claude-sonnet-5.5","model_id":"claude-sonnet-5.5"},{"model_name":"gpt-5.6-sol","model_id":"gpt-5.6-sol"}],"default_model":"auto"}"#;
        assert_eq!(parse_models_json(raw), vec!["auto", "claude-sonnet-5.5", "gpt-5.6-sol"]);
    }

    #[test]
    fn config_validation_allows_at_most_one_kiro_provider() {
        let mk = |id: &str| ModelProvider {
            id: id.into(),
            name: format!("Kiro {id}"),
            protocol: ModelProtocol::OpenAi,
            base_url: KIRO_BASE_URL.into(),
            enabled: true,
            models: vec![],
            has_api_key: false,
        };
        let one = GatewayConfig { providers: vec![mk("k1")], ..Default::default() };
        assert!(crate::config::validate(&one).is_ok());

        let two = GatewayConfig { providers: vec![mk("k1"), mk("k2")], ..Default::default() };
        let err = crate::config::validate(&two).unwrap_err();
        assert!(err.message.contains("only one Kiro provider"), "unexpected error: {}", err.message);
    }
}
