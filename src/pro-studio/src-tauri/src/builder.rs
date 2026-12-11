//! Async streaming builder for both ThoughtWorks Pro plugins and ThoughtWorks desktop releases.

use crate::workspace::{find_prebuilt_plugin_cli, load_config, proxy_env_vars};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use tauri::{AppHandle, Emitter};
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::Command;
use tokio::sync::{Mutex, oneshot};

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildRequest {
    pub plugin_slug: String,
    #[serde(default)]
    pub plugin_path: Option<String>,
    pub mode: String, // "dist" | "package" | "dev" | "prebuild-cli"
    pub target: Option<String>,
    pub all_targets: bool,
    pub include_index: bool,
    #[serde(default)]
    pub unsigned: bool,
    #[serde(default)]
    pub publisher: Option<String>,
    pub license_path: Option<String>,
    pub out_path: Option<String>,
    pub publisher_key_path: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppReleaseRequest {
    pub profile: String, // "quick" | "full" | "dry-run"
    pub arch: String,    // "host" | "arm64" | "x64" | "universal"
    pub bundles: String, // "dmg" | "app" | "all"
    pub version_bump: Option<String>, // None | "patch" | "minor" | "major" | "x.y.z"
    pub updater: bool,
    pub notarize: bool,
    pub verify: bool,
    pub tag: bool,
    pub push: bool,
    pub apple_signing_identity: Option<String>,
    pub apple_notary_profile: Option<String>,
    #[serde(default)]
    pub apple_id: Option<String>,
    #[serde(default)]
    pub apple_password: Option<String>,
    #[serde(default)]
    pub apple_team_id: Option<String>,
    pub tauri_signing_key_path: Option<String>,
    pub tauri_signing_key_password: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildLogEvent {
    pub kind: String, // "plugin" | "app"
    pub stream: String, // "stdout" | "stderr" | "system"
    pub line: String,
    pub timestamp: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildStateEvent {
    pub kind: String, // "plugin" | "app"
    pub running: bool,
    pub status: String, // "running" | "succeeded" | "failed" | "cancelled"
    pub target_label: String,
    pub mode: String,
    pub command_preview: String,
    pub exit_code: Option<i32>,
    pub message: Option<String>,
}

pub struct ActiveBuild {
    pub cancel_tx: Option<oneshot::Sender<()>>,
    pub kind: String,
    pub target_label: String,
    pub mode: String,
    pub command_preview: String,
}

#[derive(Default)]
pub struct BuildManager {
    pub active: Arc<Mutex<Option<ActiveBuild>>>,
}

struct SpawnPlan {
    kind: String,
    target_label: String,
    mode: String,
    program: String,
    args: Vec<String>,
    extra_env: Vec<(String, String, bool)>, // (key, value, is_secret)
}

fn now_hms() -> String {
    Utc::now().format("%H:%M:%S").to_string()
}

fn extract_sgr_sequences(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'[' {
            let start = i;
            i += 2;
            while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                i += 1;
            }
            if i < bytes.len() {
                if bytes[i] == b'm' {
                    out.push_str(&input[start..=i]);
                }
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    out
}

fn has_visible_content(segment: &str) -> bool {
    let bytes = segment.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b {
            i += 1;
            if i < bytes.len() {
                match bytes[i] {
                    b'[' => {
                        i += 1;
                        while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                            i += 1;
                        }
                        if i < bytes.len() {
                            i += 1;
                        }
                    }
                    b']' => {
                        i += 1;
                        while i < bytes.len() {
                            if bytes[i] == 0x07 {
                                i += 1;
                                break;
                            }
                            if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                                i += 2;
                                break;
                            }
                            i += 1;
                        }
                    }
                    _ => {
                        i += 1;
                    }
                }
            }
        } else if bytes[i] == 0 {
            i += 1;
        } else {
            return true;
        }
    }
    false
}

/// Normalizes a raw line read from a subprocess pipe:
/// - Strips line endings (`\r\n` / `\n` / trailing `\r`) and NUL bytes.
/// - Collapses carriage-return (`\r`) progress overwrites to the final visible frame
///   while preserving any SGR color state set earlier on the same line.
fn normalize_terminal_line(raw: &str) -> String {
    let trimmed = raw
        .trim_end_matches('\n')
        .trim_end_matches('\r')
        .replace('\0', "");

    if !trimmed.contains('\r') {
        return trimmed;
    }

    let segments: Vec<&str> = trimmed.split('\r').collect();
    let mut chosen_idx = None;
    for (idx, seg) in segments.iter().enumerate().rev() {
        if has_visible_content(seg) {
            chosen_idx = Some(idx);
            break;
        }
    }

    match chosen_idx {
        Some(idx) => {
            let mut prefix_sgr = String::new();
            for seg in &segments[..idx] {
                prefix_sgr.push_str(&extract_sgr_sequences(seg));
            }
            if prefix_sgr.is_empty() {
                segments[idx].to_string()
            } else {
                format!("{prefix_sgr}{}", segments[idx])
            }
        }
        None => extract_sgr_sequences(&trimmed),
    }
}

async fn stream_pipe_lines<R: AsyncRead + Unpin>(
    reader: R,
    app: AppHandle,
    kind: String,
    stream: &'static str,
) {
    let mut buf_reader = BufReader::new(reader);
    let mut raw_buf: Vec<u8> = Vec::with_capacity(512);
    loop {
        raw_buf.clear();
        match buf_reader.read_until(b'\n', &mut raw_buf).await {
            Ok(0) => break,
            Ok(_) => {
                let text = String::from_utf8_lossy(&raw_buf);
                let line = normalize_terminal_line(&text);
                emit_log(&app, &kind, stream, line);
            }
            Err(_) => break,
        }
    }
}

fn emit_log(app: &AppHandle, kind: &str, stream: &str, line: impl Into<String>) {
    let _ = app.emit(
        "pro-studio://build-log",
        BuildLogEvent {
            kind: kind.into(),
            stream: stream.into(),
            line: line.into(),
            timestamp: now_hms(),
        },
    );
}

fn emit_state(app: &AppHandle, state: BuildStateEvent) {
    let _ = app.emit("pro-studio://build-state", state);
}

async fn spawn_plan(
    app: AppHandle,
    manager: &BuildManager,
    workspace_root: PathBuf,
    plan: SpawnPlan,
) -> Result<BuildStateEvent, String> {
    let mut guard = manager.active.lock().await;
    if guard.is_some() {
        return Err("Another build task is already running. Cancel it or wait for it to finish.".into());
    }

    let command_preview = format!("{} {}", plan.program, plan.args.join(" "));
    let (cancel_tx, cancel_rx) = oneshot::channel::<()>();
    *guard = Some(ActiveBuild {
        cancel_tx: Some(cancel_tx),
        kind: plan.kind.clone(),
        target_label: plan.target_label.clone(),
        mode: plan.mode.clone(),
        command_preview: command_preview.clone(),
    });
    drop(guard);

    let initial_state = BuildStateEvent {
        kind: plan.kind.clone(),
        running: true,
        status: "running".into(),
        target_label: plan.target_label.clone(),
        mode: plan.mode.clone(),
        command_preview: command_preview.clone(),
        exit_code: None,
        message: Some("Build started".into()),
    };
    emit_state(&app, initial_state.clone());
    emit_log(&app, &plan.kind, "system", format!("$ {command_preview}"));
    emit_log(
        &app,
        &plan.kind,
        "system",
        format!("cwd: {}", workspace_root.display()),
    );
    let mut extra_env = plan.extra_env;
    let proxy_vars = proxy_env_vars(&load_config().proxy);
    extra_env.extend(proxy_vars);
    for (k, v, is_secret) in &extra_env {
        emit_log(
            &app,
            &plan.kind,
            "system",
            if *is_secret {
                format!("env {k}=<redacted>")
            } else {
                format!("env {k}={v}")
            },
        );
    }

    let active_arc = Arc::clone(&manager.active);
    let app_clone = app.clone();
    let kind = plan.kind;
    let target_label = plan.target_label;
    let mode = plan.mode;
    let program = plan.program;
    let args = plan.args;
    let preview_clone = command_preview;

    tokio::spawn(async move {
        let mut cmd = Command::new(&program);
        cmd.args(&args)
            .current_dir(&workspace_root)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        for (k, v, _) in extra_env {
            cmd.env(k, v);
        }

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                emit_log(
                    &app_clone,
                    &kind,
                    "stderr",
                    format!("Failed to spawn {program}: {e}"),
                );
                let mut g = active_arc.lock().await;
                *g = None;
                emit_state(
                    &app_clone,
                    BuildStateEvent {
                        kind,
                        running: false,
                        status: "failed".into(),
                        target_label,
                        mode,
                        command_preview: preview_clone,
                        exit_code: None,
                        message: Some(format!("Failed to start process: {e}")),
                    },
                );
                return;
            }
        };

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        let app_out = app_clone.clone();
        let kind_out = kind.clone();
        let out_task = tokio::spawn(async move {
            if let Some(out) = stdout {
                stream_pipe_lines(out, app_out, kind_out, "stdout").await;
            }
        });

        let app_err = app_clone.clone();
        let kind_err = kind.clone();
        let err_task = tokio::spawn(async move {
            if let Some(err) = stderr {
                stream_pipe_lines(err, app_err, kind_err, "stderr").await;
            }
        });

        let mut cancelled = false;
        let exit_status = tokio::select! {
            res = child.wait() => Some(res),
            _ = cancel_rx => {
                cancelled = true;
                emit_log(&app_clone, &kind, "system", "Cancelling build process...");
                let _ = child.kill().await;
                let _ = child.wait().await;
                None
            }
        };

        let _ = out_task.await;
        let _ = err_task.await;

        let mut g = active_arc.lock().await;
        *g = None;
        drop(g);

        if cancelled {
            emit_log(&app_clone, &kind, "system", "Build cancelled by user.");
            emit_state(
                &app_clone,
                BuildStateEvent {
                    kind,
                    running: false,
                    status: "cancelled".into(),
                    target_label,
                    mode,
                    command_preview: preview_clone,
                    exit_code: None,
                    message: Some("Build cancelled".into()),
                },
            );
            return;
        }

        match exit_status {
            Some(Ok(status)) => {
                let code = status.code();
                let ok = status.success();
                emit_log(
                    &app_clone,
                    &kind,
                    "system",
                    if ok {
                        "Build completed successfully.".to_string()
                    } else {
                        format!("Build exited with status {:?}.", code)
                    },
                );
                emit_state(
                    &app_clone,
                    BuildStateEvent {
                        kind,
                        running: false,
                        status: if ok { "succeeded" } else { "failed" }.into(),
                        target_label,
                        mode,
                        command_preview: preview_clone,
                        exit_code: code,
                        message: Some(if ok {
                            "Build finished cleanly".into()
                        } else {
                            format!("Build failed (exit code {:?})", code)
                        }),
                    },
                );
            }
            Some(Err(e)) => {
                emit_log(&app_clone, &kind, "stderr", format!("Process wait error: {e}"));
                emit_state(
                    &app_clone,
                    BuildStateEvent {
                        kind,
                        running: false,
                        status: "failed".into(),
                        target_label,
                        mode,
                        command_preview: preview_clone,
                        exit_code: None,
                        message: Some(format!("Process error: {e}")),
                    },
                );
            }
            None => {}
        }
    });

    Ok(initial_state)
}

pub async fn start_build(
    app: AppHandle,
    manager: &BuildManager,
    workspace_root: PathBuf,
    req: BuildRequest,
) -> Result<BuildStateEvent, String> {
    let (program, args, extra_env) = build_plugin_command(&workspace_root, &req)?;
    let target_label = req
        .plugin_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| req.plugin_slug.clone());
    let plan = SpawnPlan {
        kind: "plugin".into(),
        target_label,
        mode: req.mode,
        program,
        args,
        extra_env: extra_env.into_iter().map(|(k, v)| (k, v, false)).collect(),
    };
    spawn_plan(app, manager, workspace_root, plan).await
}

pub async fn start_app_release(
    app: AppHandle,
    manager: &BuildManager,
    workspace_root: PathBuf,
    req: AppReleaseRequest,
) -> Result<BuildStateEvent, String> {
    let (program, args, extra_env) = build_app_release_command(&workspace_root, &req)?;
    let plan = SpawnPlan {
        kind: "app".into(),
        target_label: "ThoughtWorks".into(),
        mode: req.profile,
        program,
        args,
        extra_env,
    };
    spawn_plan(app, manager, workspace_root, plan).await
}

pub async fn cancel_build(manager: &BuildManager) -> Result<(), String> {
    let mut guard = manager.active.lock().await;
    let Some(active) = guard.as_mut() else {
        return Err("No active build to cancel".into());
    };
    if let Some(tx) = active.cancel_tx.take() {
        let _ = tx.send(());
    }
    Ok(())
}

pub async fn current_build_state(manager: &BuildManager) -> Option<BuildStateEvent> {
    let guard = manager.active.lock().await;
    guard.as_ref().map(|a| BuildStateEvent {
        kind: a.kind.clone(),
        running: true,
        status: "running".into(),
        target_label: a.target_label.clone(),
        mode: a.mode.clone(),
        command_preview: a.command_preview.clone(),
        exit_code: None,
        message: Some("Build in progress".into()),
    })
}

fn build_plugin_command(
    workspace_root: &Path,
    req: &BuildRequest,
) -> Result<(String, Vec<String>, Vec<(String, String)>), String> {
    if req.mode == "prebuild-cli" {
        return Ok((
            "cargo".into(),
            vec![
                "build".into(),
                "--locked".into(),
                "-p".into(),
                "ide-host".into(),
                "--bin".into(),
                "thoughtworks-plugin".into(),
            ],
            Vec::new(),
        ));
    }

    let mut args = vec!["scripts/pack-plugin.ts".to_string()];
    match req.mode.as_str() {
        "dist" => args.push("--dist".into()),
        "dev" => args.push("--dev".into()),
        "package" => {}
        other => return Err(format!("Unsupported build mode: {other}")),
    }

    let plugin_spec = req
        .plugin_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| req.plugin_slug.trim());
    if !plugin_spec.is_empty() {
        args.push(plugin_spec.to_string());
    }

    if let Some(version) = req
        .version
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "none")
    {
        if !is_valid_plugin_version_spec(version) {
            return Err(format!(
                "Invalid plugin version `{version}`. Expected patch, minor, major, or semantic version such as 0.2.0 or 0.2.0-beta.1"
            ));
        }
        args.push("--version".into());
        args.push(version.to_string());
    }

    if req.mode != "dev" {
        if req.unsigned {
            args.push("--unsigned".into());
        } else if let Some(pub_id) = req.publisher.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if !is_valid_publisher_id(pub_id) {
                return Err(format!(
                    "Invalid publisher namespace `{pub_id}`. Expected lowercase identifier such as thoughtworks or envision."
                ));
            }
            args.push("--publisher".into());
            args.push(pub_id.to_string());
        }

        if req.all_targets {
            args.push("--all-targets".into());
        } else if let Some(target) = req.target.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            args.push("--target".into());
            args.push(target.to_string());
        }
    }

    if req.mode == "dist" {
        if !req.include_index {
            args.push("--no-index".into());
        }
        if let Some(lic) = req.license_path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            args.push("--license".into());
            args.push(lic.to_string());
        }
        if let Some(out) = req.out_path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            args.push("--out".into());
            args.push(out.to_string());
        }
    }

    let mut extra_env = Vec::new();
    if !req.unsigned {
        if let Some(pub_key) = req
            .publisher_key_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            extra_env.push(("TW_PLUGIN_PUBLISHER_KEY".into(), pub_key.to_string()));
        }
    }
    if let Some(cli) = find_prebuilt_plugin_cli(workspace_root) {
        extra_env.push(("THOUGHTWORKS_PLUGIN_CLI".into(), cli.display().to_string()));
    }

    Ok(("node".into(), args, extra_env))
}

fn is_valid_publisher_id(publisher: &str) -> bool {
    let mut chars = publisher.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

fn is_valid_plugin_version_spec(version: &str) -> bool {
    matches!(version, "patch" | "minor" | "major") || is_valid_plugin_semver(version)
}

fn is_valid_plugin_semver(version: &str) -> bool {
    let core_and_pre = version.split('+').next().unwrap_or(version);
    if let Some(build) = version.split_once('+').map(|(_, b)| b) {
        if build.is_empty()
            || !build
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        {
            return false;
        }
    }
    let (core, pre) = match core_and_pre.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (core_and_pre, None),
    };
    if let Some(pre) = pre {
        if pre.is_empty()
            || !pre
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        {
            return false;
        }
    }
    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() != 3 {
        return false;
    }
    parts.into_iter().all(|part| {
        !part.is_empty()
            && part.chars().all(|c| c.is_ascii_digit())
            && !(part.len() > 1 && part.starts_with('0'))
    })
}

pub fn build_app_release_command(
    workspace_root: &Path,
    req: &AppReleaseRequest,
) -> Result<(String, Vec<String>, Vec<(String, String, bool)>), String> {
    if !workspace_root.join("scripts/release.ts").is_file() {
        return Err(format!(
            "Release script not found at {}/scripts/release.ts",
            workspace_root.display()
        ));
    }

    let mut args = vec!["scripts/release.ts".to_string()];
    match req.profile.as_str() {
        "quick" => args.push("--fast".into()),
        "full" => {}
        "dry-run" => {
            args.push("--fast".into());
            args.push("--dry-run".into());
        }
        other => return Err(format!("Unsupported release profile: {other}")),
    }

    match req.arch.as_str() {
        "host" | "arm64" | "x64" | "universal" => {
            if req.arch != "host" {
                args.push("--arch".into());
                args.push(req.arch.clone());
            }
        }
        other => return Err(format!("Unsupported target architecture: {other}")),
    }

    match req.bundles.as_str() {
        "dmg" | "app" | "all" => {
            args.push("--bundles".into());
            args.push(req.bundles.clone());
        }
        other => return Err(format!("Unsupported bundle format: {other}")),
    }

    let version_spec = req
        .version_bump
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "none");

    if let Some(ver) = version_spec {
        args.push("--version".into());
        args.push(ver.to_string());
    }

    if req.updater {
        args.push("--updater".into());
    } else {
        args.push("--no-updater".into());
    }

    if req.notarize {
        args.push("--notarize".into());
    }

    if !req.verify {
        args.push("--no-verify".into());
    }

    if req.tag {
        if version_spec.is_none() {
            return Err("--tag requires selecting a version bump (patch / minor / major / explicit semver).".into());
        }
        args.push("--tag".into());
        if req.push {
            args.push("--push".into());
        }
    } else if req.push {
        return Err("--push requires --tag to be enabled.".into());
    }

    let mut extra_env: Vec<(String, String, bool)> = Vec::new();
    let signing_identity = req
        .apple_signing_identity
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if req.notarize && req.profile != "dry-run" {
        if let Some(id) = signing_identity {
            let lower = id.to_ascii_lowercase();
            if lower.starts_with("apple development:") || lower.starts_with("mac developer:") {
                return Err(format!(
                    "已开启 Apple 公证，但当前选用的证书为个人开发证书「{id}」。Apple 公证仅支持 Developer ID Application 证书；本地开发打包请关闭「Apple 公证与装订」。"
                ));
            }
        }
    }

    if let Some(id) = signing_identity {
        extra_env.push(("APPLE_SIGNING_IDENTITY".into(), id.to_string(), false));
    }
    if req.notarize {
        if let Some(profile) = req
            .apple_notary_profile
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            extra_env.push(("APPLE_NOTARY_PROFILE".into(), profile.to_string(), false));
        }
        if let Some(apple_id) = req
            .apple_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            extra_env.push(("APPLE_ID".into(), apple_id.to_string(), false));
        }
        if let Some(apple_password) = req
            .apple_password
            .as_deref()
            .filter(|s| !s.is_empty())
        {
            extra_env.push(("APPLE_PASSWORD".into(), apple_password.to_string(), true));
        }
        if let Some(apple_team_id) = req
            .apple_team_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            extra_env.push(("APPLE_TEAM_ID".into(), apple_team_id.to_string(), false));
        }
    }
    if let Some(key_path) = req
        .tauri_signing_key_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let key_content = fs::read_to_string(key_path)
            .map_err(|e| format!("Failed to read Tauri updater signing key {key_path}: {e}"))?;
        extra_env.push(("TAURI_SIGNING_PRIVATE_KEY".into(), key_content, true));
    }
    if let Some(pass) = req
        .tauri_signing_key_password
        .as_deref()
        .filter(|s| !s.is_empty())
    {
        extra_env.push((
            "TAURI_SIGNING_PRIVATE_KEY_PASSWORD".into(),
            pass.to_string(),
            true,
        ));
    }

    Ok(("node".into(), args, extra_env))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn sample_req() -> AppReleaseRequest {
        AppReleaseRequest {
            profile: "quick".into(),
            arch: "arm64".into(),
            bundles: "dmg".into(),
            version_bump: None,
            updater: false,
            notarize: false,
            verify: true,
            tag: false,
            push: false,
            apple_signing_identity: None,
            apple_notary_profile: None,
            apple_id: None,
            apple_password: None,
            apple_team_id: None,
            tauri_signing_key_path: None,
            tauri_signing_key_password: None,
        }
    }

    #[test]
    fn builds_quick_arm64_dmg_release_args() {
        let dir = tempdir().unwrap();
        fs::create_dir_all(dir.path().join("scripts")).unwrap();
        fs::write(dir.path().join("scripts/release.ts"), "// mock").unwrap();

        let (prog, args, env) = build_app_release_command(dir.path(), &sample_req()).unwrap();
        assert_eq!(prog, "node");
        assert_eq!(
            args,
            vec![
                "scripts/release.ts",
                "--fast",
                "--arch",
                "arm64",
                "--bundles",
                "dmg",
                "--no-updater",
            ]
        );
        assert!(env.is_empty());
    }

    #[test]
    fn rejects_tag_without_version_bump() {
        let dir = tempdir().unwrap();
        fs::create_dir_all(dir.path().join("scripts")).unwrap();
        fs::write(dir.path().join("scripts/release.ts"), "// mock").unwrap();

        let mut req = sample_req();
        req.tag = true;
        let err = build_app_release_command(dir.path(), &req).unwrap_err();
        assert!(err.contains("--tag requires"));
    }

    #[test]
    fn marks_updater_signing_secrets_as_redacted() {
        let dir = tempdir().unwrap();
        fs::create_dir_all(dir.path().join("scripts")).unwrap();
        fs::write(dir.path().join("scripts/release.ts"), "// mock").unwrap();
        let key_file = dir.path().join("updater.key");
        fs::write(&key_file, "SECRET_KEY_BODY").unwrap();

        let mut req = sample_req();
        req.updater = true;
        req.tauri_signing_key_path = Some(key_file.display().to_string());
        req.tauri_signing_key_password = Some("hunter2".into());

        let (_, args, env) = build_app_release_command(dir.path(), &req).unwrap();
        assert!(args.contains(&"--updater".to_string()));
        assert_eq!(env.len(), 2);
        assert!(env.iter().all(|(_, _, is_secret)| *is_secret));
    }

    #[test]
    fn builds_plugin_command_with_custom_version_and_rejects_invalid() {
        let dir = tempdir().unwrap();
        let req = BuildRequest {
            plugin_slug: "browser-pro".into(),
            plugin_path: None,
            mode: "dist".into(),
            target: None,
            all_targets: false,
            include_index: true,
            unsigned: false,
            publisher: None,
            license_path: None,
            out_path: None,
            publisher_key_path: None,
            version: Some("0.2.0-beta.1".into()),
        };
        let (prog, args, _) = build_plugin_command(dir.path(), &req).unwrap();
        assert_eq!(prog, "node");
        assert_eq!(
            args,
            vec![
                "scripts/pack-plugin.ts",
                "--dist",
                "browser-pro",
                "--version",
                "0.2.0-beta.1"
            ]
        );

        let mut bump = req.clone();
        bump.version = Some("patch".into());
        let (_, bump_args, _) = build_plugin_command(dir.path(), &bump).unwrap();
        assert_eq!(
            bump_args,
            vec!["scripts/pack-plugin.ts", "--dist", "browser-pro", "--version", "patch"]
        );

        let mut none_spec = req.clone();
        none_spec.version = Some("none".into());
        let (_, none_args, _) = build_plugin_command(dir.path(), &none_spec).unwrap();
        assert_eq!(none_args, vec!["scripts/pack-plugin.ts", "--dist", "browser-pro"]);

        let mut bad = req;
        bad.version = Some("v0.2".into());
        assert!(build_plugin_command(dir.path(), &bad).is_err());
    }

    #[test]
    fn builds_non_pro_plugin_command_signed_and_unsigned() {
        let dir = tempdir().unwrap();
        let unsigned_req = BuildRequest {
            plugin_slug: "nova-http-server".into(),
            plugin_path: Some("partner/envision/nova-http-server".into()),
            mode: "package".into(),
            target: None,
            all_targets: false,
            include_index: false,
            unsigned: true,
            publisher: Some("envision".into()),
            license_path: None,
            out_path: None,
            publisher_key_path: Some("/tmp/should-not-be-passed.key".into()),
            version: None,
        };
        let (_, args, env) = build_plugin_command(dir.path(), &unsigned_req).unwrap();
        assert_eq!(
            args,
            vec![
                "scripts/pack-plugin.ts",
                "partner/envision/nova-http-server",
                "--unsigned"
            ]
        );
        assert!(env.iter().all(|(k, _)| k != "TW_PLUGIN_PUBLISHER_KEY"));

        let signed_req = BuildRequest {
            unsigned: false,
            publisher: Some("envision".into()),
            publisher_key_path: Some("/tmp/envision.key".into()),
            ..unsigned_req
        };
        let (_, args2, env2) = build_plugin_command(dir.path(), &signed_req).unwrap();
        assert_eq!(
            args2,
            vec![
                "scripts/pack-plugin.ts",
                "partner/envision/nova-http-server",
                "--publisher",
                "envision"
            ]
        );
        assert!(env2.iter().any(|(k, v)| k == "TW_PLUGIN_PUBLISHER_KEY" && v == "/tmp/envision.key"));
    }

    #[test]
    fn normalizes_crlf_and_progress_carriage_returns() {
        assert_eq!(normalize_terminal_line("hello world\r\n"), "hello world");
        assert_eq!(
            normalize_terminal_line("\rtransforming (1)...\rtransforming (99)...\r✓ 9077 modules transformed.\n"),
            "✓ 9077 modules transformed."
        );
        assert_eq!(
            normalize_terminal_line("\x1b[32m\r✓ built in 2.27s\x1b[39m\n"),
            "\x1b[32m✓ built in 2.27s\x1b[39m"
        );
        assert_eq!(
            normalize_terminal_line("    \x1b[38;5;246m╭─[\x1b[0m foo.js:1:1 \x1b[38;5;246m]\x1b[0m\r\n"),
            "    \x1b[38;5;246m╭─[\x1b[0m foo.js:1:1 \x1b[38;5;246m]\x1b[0m"
        );
        assert_eq!(normalize_terminal_line("foo\0bar\n"), "foobar");
    }

    #[test]
    fn omits_notary_env_when_notarize_disabled_and_rejects_dev_cert_notarization() {
        let dir = tempdir().unwrap();
        fs::create_dir_all(dir.path().join("scripts")).unwrap();
        fs::write(dir.path().join("scripts/release.ts"), "// mock").unwrap();

        let mut req = sample_req();
        req.notarize = false;
        req.apple_signing_identity = Some("Apple Development: Test (56353MUZ8T)".into());
        req.apple_id = Some("dev@example.com".into());
        req.apple_password = Some("app-specific-pass".into());
        req.apple_team_id = Some("56353MUZ8T".into());
        let (_, _, env) = build_app_release_command(dir.path(), &req).unwrap();
        assert!(env.iter().any(|(k, _, _)| k == "APPLE_SIGNING_IDENTITY"));
        assert!(!env.iter().any(|(k, _, _)| k == "APPLE_ID" || k == "APPLE_PASSWORD" || k == "APPLE_TEAM_ID"));

        req.notarize = true;
        let err = build_app_release_command(dir.path(), &req).unwrap_err();
        assert!(err.contains("Developer ID Application"));

        req.apple_signing_identity = Some("Developer ID Application: Test (56353MUZ8T)".into());
        let (_, _, env_notarize) = build_app_release_command(dir.path(), &req).unwrap();
        assert!(env_notarize.iter().any(|(k, _, _)| k == "APPLE_ID"));
        assert!(env_notarize.iter().any(|(k, _, sec)| k == "APPLE_PASSWORD" && *sec));
        assert!(env_notarize.iter().any(|(k, _, _)| k == "APPLE_TEAM_ID"));
    }
}
