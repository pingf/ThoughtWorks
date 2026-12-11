//! Workspace auto-detection, local plugin discovery (pro / official / partner), artifact listing, and toolchain checks.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct ProxyConfig {
    pub enabled: bool,
    pub url: Option<String>,
    pub no_proxy: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct StudioConfig {
    pub workspace_root: Option<String>,
    pub license_key_path: Option<String>,
    pub publisher_key_path: Option<String>,
    pub apple_signing_identity: Option<String>,
    pub apple_notary_profile: Option<String>,
    pub apple_id: Option<String>,
    pub apple_team_id: Option<String>,
    pub tauri_signing_key_path: Option<String>,
    pub proxy: ProxyConfig,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactInfo {
    pub name: String,
    pub path: String,
    pub kind: String, // "thoughtplugin" | "dist-zip" | "oiplugin" | "index" | "other"
    pub size_bytes: u64,
    pub modified_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProPluginInfo {
    pub slug: String,
    pub rel_path: String,
    pub tier: String, // "pro" | "official" | "partner"
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub engine: String,
    pub ecosystem: String, // "thoughtworks" | "openidea"
    pub publisher_namespace: String,
    pub dir: String,
    pub requires_license: bool,
    pub has_wasm: bool,
    pub has_web: bool,
    pub has_sidecar: bool,
    pub license_pub_path: String,
    pub license_pub: Option<String>,
    pub targets: Vec<String>,
    pub artifacts: Vec<ArtifactInfo>,
    pub latest_artifact_version: Option<String>,
    pub artifact_version_ahead: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCheck {
    pub name: String,
    pub available: bool,
    pub version: Option<String>,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolchainStatus {
    pub host_target: Option<String>,
    pub wasm_target_installed: bool,
    pub plugin_cli_path: Option<String>,
    pub checks: Vec<ToolCheck>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppArtifactInfo {
    pub name: String,
    pub path: String,
    pub arch: String, // "host" | "arm64" | "x64" | "universal"
    pub kind: String, // "dmg" | "app" | "updater" | "sig" | "sha256" | "installer"
    pub size_bytes: u64,
    pub modified_at: String,
    pub is_dir: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AppleSigningIdentityInfo {
    pub sha1: String,
    pub name: String,
    pub kind: String, // "developer-id" | "apple-development" | "self-signed"
    pub team_id: Option<String>,
    pub notarizable: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppReleaseInfo {
    pub product_name: String,
    pub version: String,
    pub identifier: String,
    pub platform: String, // "macos" | "windows" | "linux"
    pub git_branch: Option<String>,
    pub git_commit: Option<String>,
    pub git_dirty: bool,
    pub target_dir: String,
    pub has_release_script: bool,
    pub apple_signing_identity_env: Option<String>,
    pub apple_notary_profile_env: Option<String>,
    pub apple_id_env: Option<String>,
    pub apple_team_id_env: Option<String>,
    pub apple_password_env: bool,
    pub tauri_updater_key_env: bool,
    pub apple_signing_identities: Vec<AppleSigningIdentityInfo>,
    pub saved_apple_signing_identity: Option<String>,
    pub saved_apple_notary_profile: Option<String>,
    pub saved_apple_id: Option<String>,
    pub saved_apple_team_id: Option<String>,
    pub saved_tauri_signing_key_path: Option<String>,
    pub artifacts: Vec<AppArtifactInfo>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceOverview {
    pub workspace_root: Option<String>,
    pub workspace_valid: bool,
    pub app_release: Option<AppReleaseInfo>,
    pub plugins: Vec<ProPluginInfo>,
    pub toolchain: ToolchainStatus,
    pub proxy: ProxyConfig,
    pub env_proxy_detected: Option<String>,
}

pub const DEFAULT_NO_PROXY: &str = "localhost,127.0.0.1,::1";

pub fn validate_proxy_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("代理地址不能为空，例如 http://127.0.0.1:7890 或 socks5://127.0.0.1:7890".into());
    }
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("代理地址不能包含空格或控制字符".into());
    }
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return Err("代理地址必须包含协议前缀（http://、https://、socks5:// 或 socks5h://）".into());
    };
    let lower_scheme = scheme.to_ascii_lowercase();
    if !matches!(lower_scheme.as_str(), "http" | "https" | "socks5" | "socks5h") {
        return Err(format!(
            "不支持的代理协议 `{scheme}://`，请使用 http://、https://、socks5:// 或 socks5h://"
        ));
    }
    let host_part = rest.rsplit('@').next().unwrap_or(rest);
    if host_part.is_empty() || host_part.starts_with('/') || host_part.starts_with(':') {
        return Err("代理地址缺少有效主机名，例如 http://127.0.0.1:7890".into());
    }
    Ok(trimmed.to_string())
}

pub fn redact_proxy_url(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_string();
    };
    if let Some((_, host)) = rest.rsplit_once('@') {
        format!("{scheme}://***@{host}")
    } else {
        url.to_string()
    }
}

pub fn detect_env_proxy() -> Option<String> {
    for key in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(redact_proxy_url(trimmed));
            }
        }
    }
    None
}

pub fn proxy_env_vars(proxy: &ProxyConfig) -> Vec<(String, String, bool)> {
    if !proxy.enabled {
        return Vec::new();
    }
    let Some(url) = proxy
        .url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Vec::new();
    };
    let has_secret = url.contains('@');
    let no_proxy = proxy
        .no_proxy
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_NO_PROXY)
        .to_string();
    vec![
        ("HTTP_PROXY".into(), url.to_string(), has_secret),
        ("HTTPS_PROXY".into(), url.to_string(), has_secret),
        ("ALL_PROXY".into(), url.to_string(), has_secret),
        ("http_proxy".into(), url.to_string(), has_secret),
        ("https_proxy".into(), url.to_string(), has_secret),
        ("all_proxy".into(), url.to_string(), has_secret),
        ("NO_PROXY".into(), no_proxy.clone(), false),
        ("no_proxy".into(), no_proxy, false),
    ]
}

pub fn test_proxy_connection(raw_url: &str) -> Result<String, String> {
    let url = validate_proxy_url(raw_url)?;
    let out = Command::new("curl")
        .args([
            "-sS",
            "-o",
            "/dev/null",
            "-w",
            "%{http_code} %{time_total}",
            "--max-time",
            "10",
            "--proxy",
            &url,
            "https://appstoreconnect.apple.com",
        ])
        .output()
        .map_err(|e| format!("无法运行 curl 测试代理：{e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            "代理连接失败，请检查代理地址与本地代理软件是否已启动".into()
        } else {
            format!("代理连接失败：{stderr}")
        });
    }
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let mut parts = stdout.split_whitespace();
    let code = parts.next().unwrap_or("000");
    let secs = parts.next().unwrap_or("?");
    if code == "000" {
        return Err("未能从 Apple 服务器收到有效 HTTP 响应，请检查代理配置".into());
    }
    Ok(format!(
        "代理连通正常（Apple 服务器响应 HTTP {code}，耗时 {secs}s）"
    ))
}

pub fn config_path() -> Result<PathBuf, String> {
    let home = dirs::home_dir().ok_or_else(|| "Cannot determine user home directory".to_string())?;
    Ok(home.join(".thoughtworks/pro/studio-config.json"))
}

pub fn load_config() -> StudioConfig {
    let Ok(path) = config_path() else {
        return StudioConfig::default();
    };
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_config(cfg: &StudioConfig) -> Result<(), String> {
    let path = config_path()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Failed to create config directory: {e}"))?;
    }
    let json = serde_json::to_string_pretty(cfg)
        .map_err(|e| format!("Failed to serialize studio config: {e}"))?;
    fs::write(path, json).map_err(|e| format!("Failed to save studio config: {e}"))
}

/// Normalizes a candidate directory so either the monorepo root OR `src/ThoughtWorks` resolves to `src/ThoughtWorks`.
pub fn normalize_workspace_root(candidate: &Path) -> Option<PathBuf> {
    if is_valid_thoughtworks_root(candidate) {
        return Some(candidate.to_path_buf());
    }
    let nested = candidate.join("src/ThoughtWorks");
    if is_valid_thoughtworks_root(&nested) {
        return Some(nested);
    }
    None
}

pub fn is_valid_thoughtworks_root(dir: &Path) -> bool {
    let has_plugins = dir.join("plugins/pro").is_dir()
        || dir.join("plugins/official").is_dir()
        || dir.join("plugins/partner").is_dir();
    has_plugins && dir.join("scripts/pack-plugin.ts").is_file()
}

pub fn resolve_workspace_root() -> Option<PathBuf> {
    let cfg = load_config();
    if let Some(saved) = cfg.workspace_root.as_deref() {
        if let Some(found) = normalize_workspace_root(Path::new(saved)) {
            return Some(found);
        }
    }
    if let Ok(env_root) = std::env::var("THOUGHTWORKS_REPO_ROOT") {
        if let Some(found) = normalize_workspace_root(Path::new(&env_root)) {
            return Some(found);
        }
    }
    let mut seeds = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        seeds.push(cwd);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            seeds.push(parent.to_path_buf());
        }
    }
    for seed in seeds {
        let mut cur: Option<&Path> = Some(seed.as_path());
        for _ in 0..8 {
            let Some(p) = cur else { break };
            if let Some(found) = normalize_workspace_root(p) {
                return Some(found);
            }
            cur = p.parent();
        }
    }
    None
}

fn parse_engine_and_ecosystem(parsed: &toml::Value, has_sidecar: bool) -> (String, String) {
    let tw_engine = parsed
        .get("engines")
        .and_then(|e| e.get("thoughtworks"))
        .and_then(|v| v.as_str());
    let oi_engine = parsed
        .get("engines")
        .and_then(|e| e.get("openidea"))
        .and_then(|v| v.as_str());
    let legacy_engine = parsed.get("engine").and_then(|v| v.as_str());

    let uses_center_top = parsed
        .get("contributes")
        .and_then(|c| c.get("views"))
        .and_then(|v| v.as_array())
        .is_some_and(|views| {
            views.iter().any(|v| {
                v.get("location").and_then(|l| l.as_str()) == Some("center-top")
            })
        });

    if let Some(eng) = tw_engine {
        return (eng.to_string(), "thoughtworks".to_string());
    }
    if let Some(eng) = oi_engine {
        let eco = if has_sidecar || uses_center_top {
            "thoughtworks"
        } else {
            "openidea"
        };
        return (eng.to_string(), eco.to_string());
    }
    (
        legacy_engine.unwrap_or("^2.0").to_string(),
        "thoughtworks".to_string(),
    )
}

fn load_plugin_info(plugins_root: &Path, dir: &Path, tier: &str) -> Option<ProPluginInfo> {
    let manifest_path = dir.join("plugin.toml");
    if !manifest_path.is_file() {
        return None;
    }
    let raw = fs::read_to_string(&manifest_path).ok()?;
    let parsed = raw.parse::<toml::Value>().ok()?;

    let rel_path = dir
        .strip_prefix(plugins_root)
        .ok()?
        .to_string_lossy()
        .replace('\\', "/");
    let slug = dir
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| rel_path.clone());
    let id = parsed
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or(&slug)
        .to_string();
    let name = parsed
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or(&slug)
        .to_string();
    let version = parsed
        .get("version")
        .and_then(|v| v.as_str())
        .unwrap_or("0.0.0")
        .to_string();
    let description = parsed
        .get("description")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let mut targets = Vec::new();
    if let Some(sidecars) = parsed
        .get("contributes")
        .and_then(|c| c.get("sidecars"))
        .and_then(|s| s.as_array())
    {
        for sc in sidecars {
            if let Some(program) = sc.get("program").and_then(|p| p.as_table()) {
                for key in program.keys() {
                    if !targets.contains(key) {
                        targets.push(key.clone());
                    }
                }
            }
        }
    }
    let has_sidecar = !targets.is_empty();
    let (engine, ecosystem) = parse_engine_and_ecosystem(&parsed, has_sidecar);
    let publisher_namespace = id
        .split('.')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("thoughtworks")
        .to_string();

    let has_wasm = dir.join("Cargo.toml").is_file()
        || dir.join("wasm/Cargo.toml").is_file()
        || parsed.get("wasm").and_then(|v| v.as_str()).is_some();
    let has_web = dir.join("web-src/package.json").is_file();
    let requires_license = tier == "pro";

    let license_pub_path = dir.join("license.pub");
    let license_pub = fs::read_to_string(&license_pub_path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let artifacts = list_plugin_artifacts(&dir.join("dist"));
    let latest_artifact_version = latest_artifact_version_for(&id, &artifacts, &targets);
    let artifact_version_ahead = latest_artifact_version
        .as_deref()
        .is_some_and(|latest| is_semver_newer(latest, &version));

    Some(ProPluginInfo {
        slug,
        rel_path,
        tier: tier.to_string(),
        id,
        name,
        version,
        description,
        engine,
        ecosystem,
        publisher_namespace,
        dir: dir.display().to_string(),
        requires_license,
        has_wasm,
        has_web,
        has_sidecar,
        license_pub_path: license_pub_path.display().to_string(),
        license_pub,
        targets,
        artifacts,
        latest_artifact_version,
        artifact_version_ahead,
    })
}

fn scan_tier_plugins(
    plugins_root: &Path,
    dir: &Path,
    tier: &str,
    max_depth: usize,
    out: &mut Vec<ProPluginInfo>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.')
            || matches!(
                name.as_str(),
                "dist" | "target" | "node_modules" | "web-src" | "web" | "agent" | "wasm" | "src"
            )
        {
            continue;
        }
        if path.join("plugin.toml").is_file() {
            if let Some(info) = load_plugin_info(plugins_root, &path, tier) {
                out.push(info);
            }
            // Do not recurse inside a discovered plugin directory (avoids dist/dev/plugin.toml).
            continue;
        }
        if max_depth > 1 {
            scan_tier_plugins(plugins_root, &path, tier, max_depth - 1, out);
        }
    }
}

fn tier_rank(tier: &str) -> u8 {
    match tier {
        "pro" => 0,
        "official" => 1,
        "partner" => 2,
        _ => 3,
    }
}

pub fn discover_local_plugins(workspace_root: &Path) -> Vec<ProPluginInfo> {
    let plugins_root = workspace_root.join("plugins");
    let mut plugins = Vec::new();
    for (tier, max_depth) in [("pro", 2usize), ("official", 2usize), ("partner", 2usize)] {
        let tier_dir = plugins_root.join(tier);
        if tier_dir.is_dir() {
            scan_tier_plugins(&plugins_root, &tier_dir, tier, max_depth, &mut plugins);
        }
    }
    plugins.sort_by(|a, b| {
        tier_rank(&a.tier)
            .cmp(&tier_rank(&b.tier))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.rel_path.cmp(&b.rel_path))
    });
    plugins
}

/// Resolves a plugin directory by relative path (`pro/browser-pro`, `partner/envision/nova-http-server`) or bare slug (`browser-pro`).
pub fn resolve_plugin_dir(workspace_root: &Path, slug_or_rel_path: &str) -> Option<PathBuf> {
    let needle = slug_or_rel_path.trim().replace('\\', "/");
    let needle = needle.trim_matches('/');
    if needle.is_empty() {
        return None;
    }
    let plugins = discover_local_plugins(workspace_root);
    if let Some(found) = plugins.iter().find(|p| p.rel_path == needle) {
        return Some(PathBuf::from(&found.dir));
    }
    if let Some(found) = plugins.iter().find(|p| p.slug == needle) {
        return Some(PathBuf::from(&found.dir));
    }
    let direct_pro = workspace_root.join("plugins/pro").join(needle);
    if direct_pro.is_dir() {
        return Some(direct_pro);
    }
    None
}

pub fn list_plugin_artifacts(dist_dir: &Path) -> Vec<ArtifactInfo> {
    let Ok(entries) = fs::read_dir(dist_dir) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        let kind = if name.ends_with(".thoughtplugin") {
            "thoughtplugin"
        } else if name.ends_with("-dist.zip") || name.ends_with(".zip") {
            "dist-zip"
        } else if name.ends_with(".oiplugin") {
            "oiplugin"
        } else if name.ends_with(".json") {
            "index"
        } else {
            continue;
        };
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let modified_at = meta
            .modified()
            .ok()
            .map(|t| DateTime::<Utc>::from(t).to_rfc3339())
            .unwrap_or_default();
        items.push(ArtifactInfo {
            name,
            path: path.display().to_string(),
            kind: kind.into(),
            size_bytes: meta.len(),
            modified_at,
        });
    }
    items.sort_by(|a, b| b.modified_at.cmp(&a.modified_at));
    items
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PreIdent {
    Num(u64),
    Alpha(String),
}

impl Ord for PreIdent {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        match (self, other) {
            (PreIdent::Num(a), PreIdent::Num(b)) => a.cmp(b),
            (PreIdent::Num(_), PreIdent::Alpha(_)) => std::cmp::Ordering::Less,
            (PreIdent::Alpha(_), PreIdent::Num(_)) => std::cmp::Ordering::Greater,
            (PreIdent::Alpha(a), PreIdent::Alpha(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PreIdent {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedSemver {
    major: u64,
    minor: u64,
    patch: u64,
    pre: Vec<PreIdent>,
}

impl Ord for ParsedSemver {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.major
            .cmp(&other.major)
            .then_with(|| self.minor.cmp(&other.minor))
            .then_with(|| self.patch.cmp(&other.patch))
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => std::cmp::Ordering::Equal,
                (true, false) => std::cmp::Ordering::Greater,
                (false, true) => std::cmp::Ordering::Less,
                (false, false) => self.pre.cmp(&other.pre),
            })
    }
}

impl PartialOrd for ParsedSemver {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

fn parse_semver(raw: &str) -> Option<ParsedSemver> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let without_build = match trimmed.split_once('+') {
        Some((before, build)) => {
            if build.is_empty()
                || !build
                    .split('.')
                    .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
            {
                return None;
            }
            before
        }
        None => trimmed,
    };
    let (core, pre_str) = match without_build.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (without_build, None),
    };
    let mut parts = core.split('.');
    let major_s = parts.next()?;
    let minor_s = parts.next()?;
    let patch_s = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let parse_num = |s: &str| -> Option<u64> {
        if s.is_empty() || (s.len() > 1 && s.starts_with('0')) || !s.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        s.parse::<u64>().ok()
    };
    let major = parse_num(major_s)?;
    let minor = parse_num(minor_s)?;
    let patch = parse_num(patch_s)?;

    let mut pre = Vec::new();
    if let Some(p) = pre_str {
        if p.is_empty() {
            return None;
        }
        for ident in p.split('.') {
            if ident.is_empty() || !ident.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
                return None;
            }
            if ident.chars().all(|c| c.is_ascii_digit()) {
                if ident.len() > 1 && ident.starts_with('0') {
                    return None;
                }
                pre.push(PreIdent::Num(ident.parse::<u64>().ok()?));
            } else {
                pre.push(PreIdent::Alpha(ident.to_string()));
            }
        }
    }

    Some(ParsedSemver {
        major,
        minor,
        patch,
        pre,
    })
}

pub fn is_semver_newer(candidate: &str, baseline: &str) -> bool {
    match (parse_semver(candidate), parse_semver(baseline)) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

const KNOWN_TARGET_SUFFIXES: &[&str] = &[
    "aarch64-apple-darwin",
    "x86_64-apple-darwin",
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
    "x86_64-pc-windows-msvc",
    "aarch64-pc-windows-msvc",
    "all",
];

fn extract_artifact_version(plugin_id: &str, filename: &str, known_targets: &[String]) -> Option<String> {
    let stem = filename
        .strip_suffix("-dist.zip")
        .or_else(|| filename.strip_suffix(".thoughtplugin"))
        .or_else(|| filename.strip_suffix(".oiplugin"))
        .or_else(|| filename.strip_suffix(".zip"))?;

    let prefix = format!("{plugin_id}-");
    let mut rest = stem.strip_prefix(&prefix)?;

    for target in known_targets
        .iter()
        .map(String::as_str)
        .chain(KNOWN_TARGET_SUFFIXES.iter().copied())
    {
        let suffix = format!("-{target}");
        if let Some(stripped) = rest.strip_suffix(&suffix) {
            rest = stripped;
            break;
        }
    }

    parse_semver(rest)?;
    Some(rest.to_string())
}

pub fn latest_artifact_version_for(
    plugin_id: &str,
    artifacts: &[ArtifactInfo],
    known_targets: &[String],
) -> Option<String> {
    let mut best: Option<(ParsedSemver, String)> = None;
    for art in artifacts {
        if !matches!(art.kind.as_str(), "thoughtplugin" | "oiplugin" | "dist-zip") {
            continue;
        }
        let Some(ver_str) = extract_artifact_version(plugin_id, &art.name, known_targets) else {
            continue;
        };
        let Some(parsed) = parse_semver(&ver_str) else {
            continue;
        };
        if best.as_ref().is_none_or(|(b, _)| parsed > *b) {
            best = Some((parsed, ver_str));
        }
    }
    best.map(|(_, s)| s)
}

fn run_version_cmd(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program).args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if stdout.is_empty() {
        None
    } else {
        Some(stdout)
    }
}

pub fn find_prebuilt_plugin_cli(workspace_root: &Path) -> Option<PathBuf> {
    let exe_name = if cfg!(windows) {
        "thoughtworks-plugin.exe"
    } else {
        "thoughtworks-plugin"
    };
    for profile in ["release", "debug"] {
        let candidate = workspace_root.join("target").join(profile).join(exe_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

pub fn check_toolchain(workspace_root: Option<&Path>) -> ToolchainStatus {
    let mut checks = Vec::new();

    let node_ver = run_version_cmd("node", &["--version"]);
    checks.push(ToolCheck {
        name: "Node.js".into(),
        available: node_ver.is_some(),
        version: node_ver,
        detail: Some("Runs pack-plugin.ts orchestrator".into()),
    });

    let cargo_ver = run_version_cmd("cargo", &["--version"]).map(|s| {
        s.strip_prefix("cargo ")
            .unwrap_or(&s)
            .split_whitespace()
            .next()
            .unwrap_or(&s)
            .to_string()
    });
    checks.push(ToolCheck {
        name: "Cargo".into(),
        available: cargo_ver.is_some(),
        version: cargo_ver,
        detail: Some("Builds sidecar and WASM plugin crates".into()),
    });

    let host_target = run_version_cmd("rustc", &["-vV"]).and_then(|out| {
        out.lines()
            .find_map(|l| l.strip_prefix("host: ").map(|s| s.trim().to_string()))
    });
    checks.push(ToolCheck {
        name: "Rust Host Target".into(),
        available: host_target.is_some(),
        version: host_target.clone(),
        detail: Some("Default local build target".into()),
    });

    let wasm_installed = run_version_cmd("rustup", &["target", "list", "--installed"])
        .map(|out| out.lines().any(|l| l.trim() == "wasm32-wasip2"))
        .unwrap_or(false);
    checks.push(ToolCheck {
        name: "wasm32-wasip2".into(),
        available: wasm_installed,
        version: if wasm_installed { Some("installed".into()) } else { None },
        detail: Some(if wasm_installed {
            "WASI Preview 2 component target ready".into()
        } else {
            "Run: rustup target add wasm32-wasip2".into()
        }),
    });

    let cli_path = workspace_root.and_then(find_prebuilt_plugin_cli);
    checks.push(ToolCheck {
        name: "thoughtworks-plugin CLI".into(),
        available: cli_path.is_some(),
        version: cli_path
            .as_ref()
            .and_then(|p| p.parent())
            .and_then(|p| p.file_name())
            .map(|p| format!("prebuilt ({})", p.to_string_lossy())),
        detail: Some(if let Some(p) = &cli_path {
            p.display().to_string()
        } else {
            "Will build via cargo run on first pack (or prebuild for faster runs)".into()
        }),
    });

    ToolchainStatus {
        host_target,
        wasm_target_installed: wasm_installed,
        plugin_cli_path: cli_path.map(|p| p.display().to_string()),
        checks,
    }
}

/// Attempts to query `tw-browser-agent --device-fingerprint` if a built sidecar exists locally.
pub fn detect_local_device_fingerprint(workspace_root: &Path, plugin_slug: &str) -> Result<String, String> {
    let bin_name = if cfg!(windows) {
        "tw-browser-agent.exe"
    } else {
        "tw-browser-agent"
    };
    let plugin_dir = resolve_plugin_dir(workspace_root, plugin_slug)
        .unwrap_or_else(|| workspace_root.join("plugins/pro").join(plugin_slug));
    let cargo_dir = plugin_dir.join("dist/cargo");

    let mut candidates = Vec::new();
    if let Ok(entries) = fs::read_dir(&cargo_dir) {
        for entry in entries.flatten() {
            let p = entry.path().join("release").join(bin_name);
            if p.is_file() {
                candidates.push(p);
            }
            let p_dbg = entry.path().join("debug").join(bin_name);
            if p_dbg.is_file() {
                candidates.push(p_dbg);
            }
        }
    }
    let direct_rel = cargo_dir.join("release").join(bin_name);
    if direct_rel.is_file() {
        candidates.push(direct_rel);
    }

    for bin in candidates {
        if let Ok(out) = Command::new(&bin).arg("--device-fingerprint").output() {
            if out.status.success() {
                let fp = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if crate::license::is_device_fingerprint(&fp) {
                    return Ok(fp);
                }
            }
        }
    }

    Err(
        "No compiled local sidecar binary (tw-browser-agent) found yet. Build the plugin once first, or paste the 64-hex fingerprint reported by the user's machine.".into(),
    )
}

fn resolve_cargo_target_dir(workspace_root: &Path) -> PathBuf {
    if let Ok(env_dir) = std::env::var("CARGO_TARGET_DIR") {
        let trimmed = env_dir.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            return if p.is_absolute() { p } else { workspace_root.join(p) };
        }
    }
    if let Ok(out) = Command::new("cargo")
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .current_dir(workspace_root)
        .output()
    {
        if out.status.success() {
            if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&out.stdout) {
                if let Some(dir) = val.get("target_directory").and_then(|v| v.as_str()) {
                    if !dir.is_empty() {
                        return PathBuf::from(dir);
                    }
                }
            }
        }
    }
    workspace_root.join("target")
}

fn dir_size_bytes(path: &Path) -> u64 {
    let Ok(meta) = fs::metadata(path) else {
        return 0;
    };
    if meta.is_file() {
        return meta.len();
    }
    let mut total = 0u64;
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            let p = entry.path();
            if let Ok(m) = entry.metadata() {
                if m.is_file() {
                    total = total.saturating_add(m.len());
                } else if m.is_dir() {
                    total = total.saturating_add(dir_size_bytes(&p));
                }
            }
        }
    }
    total
}

fn collect_bundle_artifacts(bundle_dir: &Path, arch: &str, out: &mut Vec<AppArtifactInfo>) {
    for sub in ["dmg", "macos", "msi", "nsis", "deb", "rpm", "appimage"] {
        let dir = bundle_dir.join(sub);
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let is_dir = meta.is_dir();
            let lower = name.to_lowercase();

            let kind = if is_dir && lower.ends_with(".app") {
                "app"
            } else if !is_dir && lower.ends_with(".dmg") {
                "dmg"
            } else if !is_dir && lower.ends_with(".tar.gz") {
                "updater"
            } else if !is_dir && lower.ends_with(".sig") {
                "sig"
            } else if !is_dir && lower.ends_with(".sha256") {
                "sha256"
            } else if !is_dir
                && (lower.ends_with(".msi")
                    || lower.ends_with(".exe")
                    || lower.ends_with(".deb")
                    || lower.ends_with(".rpm")
                    || lower.ends_with(".appimage"))
            {
                "installer"
            } else {
                continue;
            };

            let size_bytes = if is_dir {
                dir_size_bytes(&path)
            } else {
                meta.len()
            };
            let modified_at = meta
                .modified()
                .ok()
                .map(|t| DateTime::<Utc>::from(t).to_rfc3339())
                .unwrap_or_default();

            out.push(AppArtifactInfo {
                name,
                path: path.display().to_string(),
                arch: arch.to_string(),
                kind: kind.to_string(),
                size_bytes,
                modified_at,
                is_dir,
            });
        }
    }
}

fn extract_trailing_team_id(name: &str) -> Option<String> {
    let open = name.rfind('(')?;
    let close = name.rfind(')')?;
    if close <= open + 1 || close + 1 != name.len() {
        return None;
    }
    let candidate = name[open + 1..close].trim();
    if candidate.len() == 10 && candidate.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()) {
        Some(candidate.to_string())
    } else {
        None
    }
}

pub fn parse_security_find_identity_output(raw: &str) -> Vec<AppleSigningIdentityInfo> {
    let mut seen = std::collections::HashSet::<(String, String)>::new();
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        let Some((_, rest)) = trimmed.split_once(')') else {
            continue;
        };
        let rest = rest.trim();
        let Some((sha1, quoted)) = rest.split_once(' ') else {
            continue;
        };
        if sha1.len() != 40 || !sha1.chars().all(|c| c.is_ascii_hexdigit()) {
            continue;
        }
        let quoted = quoted.trim();
        let Some(first_q) = quoted.find('"') else {
            continue;
        };
        let Some(last_q) = quoted.rfind('"') else {
            continue;
        };
        if last_q <= first_q + 1 {
            continue;
        }
        let name = quoted[first_q + 1..last_q].trim().to_string();
        if name.is_empty() {
            continue;
        }
        let sha1_upper = sha1.to_ascii_uppercase();
        if !seen.insert((sha1_upper.clone(), name.clone())) {
            continue;
        }
        let (kind, notarizable) = if name.starts_with("Developer ID Application:") {
            ("developer-id", true)
        } else if name.starts_with("Apple Development:") || name.starts_with("Mac Developer:") {
            ("apple-development", false)
        } else {
            ("self-signed", false)
        };
        let team_id = extract_trailing_team_id(&name);
        out.push(AppleSigningIdentityInfo {
            sha1: sha1_upper,
            name,
            kind: kind.to_string(),
            team_id,
            notarizable,
        });
    }
    let rank = |kind: &str| match kind {
        "developer-id" => 0u8,
        "apple-development" => 1u8,
        _ => 2u8,
    };
    out.sort_by(|a, b| rank(&a.kind).cmp(&rank(&b.kind)).then_with(|| a.name.cmp(&b.name)));
    out
}

pub fn discover_apple_signing_identities() -> Vec<AppleSigningIdentityInfo> {
    #[cfg(target_os = "macos")]
    {
        let Ok(out) = Command::new("security")
            .args(["find-identity", "-v", "-p", "codesigning"])
            .output()
        else {
            return Vec::new();
        };
        if !out.status.success() {
            return Vec::new();
        }
        parse_security_find_identity_output(&String::from_utf8_lossy(&out.stdout))
    }
    #[cfg(not(target_os = "macos"))]
    {
        Vec::new()
    }
}

pub fn discover_app_release_info(workspace_root: &Path) -> AppReleaseInfo {
    let tauri_conf = fs::read_to_string(workspace_root.join("src-tauri/tauri.conf.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok());
    let pkg_json = fs::read_to_string(workspace_root.join("package.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok());

    let product_name = tauri_conf
        .as_ref()
        .and_then(|v| v.get("productName"))
        .and_then(|v| v.as_str())
        .unwrap_or("ThoughtWorks")
        .to_string();
    let version = pkg_json
        .as_ref()
        .and_then(|v| v.get("version"))
        .and_then(|v| v.as_str())
        .or_else(|| {
            tauri_conf
                .as_ref()
                .and_then(|v| v.get("version"))
                .and_then(|v| v.as_str())
        })
        .unwrap_or("0.1.0")
        .to_string();
    let identifier = tauri_conf
        .as_ref()
        .and_then(|v| v.get("identifier"))
        .and_then(|v| v.as_str())
        .unwrap_or("com.thoughtworks.ide")
        .to_string();

    let git_branch = Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(workspace_root)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty());

    let git_commit = Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .current_dir(workspace_root)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty());

    let git_dirty = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(workspace_root)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| !String::from_utf8_lossy(&o.stdout).trim().is_empty())
        .unwrap_or(false);

    let target_dir = resolve_cargo_target_dir(workspace_root);
    let mut artifacts = Vec::new();
    let bundle_roots = [
        ("host", target_dir.join("release/bundle")),
        ("arm64", target_dir.join("aarch64-apple-darwin/release/bundle")),
        ("x64", target_dir.join("x86_64-apple-darwin/release/bundle")),
        ("universal", target_dir.join("universal-apple-darwin/release/bundle")),
    ];
    for (arch, dir) in bundle_roots {
        if dir.is_dir() {
            collect_bundle_artifacts(&dir, arch, &mut artifacts);
        }
    }
    artifacts.sort_by(|a, b| b.modified_at.cmp(&a.modified_at));

    let platform = if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        "linux"
    };

    let apple_signing_identity_env = std::env::var("APPLE_SIGNING_IDENTITY")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let apple_notary_profile_env = std::env::var("APPLE_NOTARY_PROFILE")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let apple_id_env = std::env::var("APPLE_ID")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let apple_team_id_env = std::env::var("APPLE_TEAM_ID")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let apple_password_env = std::env::var("APPLE_PASSWORD")
        .ok()
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    let tauri_updater_key_env = std::env::var("TAURI_SIGNING_PRIVATE_KEY")
        .ok()
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    let apple_signing_identities = discover_apple_signing_identities();
    let cfg = load_config();

    AppReleaseInfo {
        product_name,
        version,
        identifier,
        platform: platform.into(),
        git_branch,
        git_commit,
        git_dirty,
        target_dir: target_dir.display().to_string(),
        has_release_script: workspace_root.join("scripts/release.ts").is_file(),
        apple_signing_identity_env,
        apple_notary_profile_env,
        apple_id_env,
        apple_team_id_env,
        apple_password_env,
        tauri_updater_key_env,
        apple_signing_identities,
        saved_apple_signing_identity: cfg.apple_signing_identity,
        saved_apple_notary_profile: cfg.apple_notary_profile,
        saved_apple_id: cfg.apple_id,
        saved_apple_team_id: cfg.apple_team_id,
        saved_tauri_signing_key_path: cfg.tauri_signing_key_path,
        artifacts,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn discovers_pro_official_and_nested_partner_plugins_without_dist_duplicates() {
        let dir = tempdir().unwrap();
        let root = dir.path();

        // Pro plugin with sidecar + staged dist/dev/plugin.toml (must be ignored)
        let pro_dir = root.join("plugins/pro/browser-pro");
        fs::create_dir_all(pro_dir.join("dist/dev")).unwrap();
        fs::create_dir_all(pro_dir.join("wasm")).unwrap();
        fs::write(pro_dir.join("wasm/Cargo.toml"), "[package]\nname = \"tw-browser-pro\"\n").unwrap();
        fs::write(
            pro_dir.join("plugin.toml"),
            r#"
id = "thoughtworks.browser-pro"
name = "Browser Pro"
version = "0.1.0"
engines.thoughtworks = "^1.2"
[[contributes.sidecars]]
id = "agent"
[contributes.sidecars.program]
aarch64-apple-darwin = "bin/aarch64-apple-darwin/tw-browser-agent"
"#,
        )
        .unwrap();
        fs::write(
            pro_dir.join("dist/dev/plugin.toml"),
            "id = \"thoughtworks.browser-pro\"\nname = \"Duplicate\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();

        // Official OpenIDEA WASM plugin
        let off_dir = root.join("plugins/official/csv-editor");
        fs::create_dir_all(&off_dir).unwrap();
        fs::write(off_dir.join("Cargo.toml"), "[package]\nname = \"csv-editor\"\n").unwrap();
        fs::write(
            off_dir.join("plugin.toml"),
            r#"
id = "thoughtworks.csv-editor"
name = "CSV Editor"
version = "0.1.0"
engines.openidea = "^1.0"
wasm = "dist/plugin.wasm"
"#,
        )
        .unwrap();

        // Nested Partner declarative plugin
        let partner_dir = root.join("plugins/partner/envision/nova-http-server");
        fs::create_dir_all(&partner_dir).unwrap();
        fs::write(
            partner_dir.join("plugin.toml"),
            r#"
id = "envision.nova-http-server"
name = "Nova HTTP Server"
version = "0.1.1"
engines.thoughtworks = "^1.2"
"#,
        )
        .unwrap();

        let plugins = discover_local_plugins(root);
        assert_eq!(plugins.len(), 3);

        // Ordered: pro -> official -> partner
        assert_eq!(plugins[0].tier, "pro");
        assert_eq!(plugins[0].rel_path, "pro/browser-pro");
        assert!(plugins[0].requires_license);
        assert!(plugins[0].has_sidecar);
        assert!(plugins[0].has_wasm);
        assert_eq!(plugins[0].ecosystem, "thoughtworks");

        assert_eq!(plugins[1].tier, "official");
        assert_eq!(plugins[1].rel_path, "official/csv-editor");
        assert!(!plugins[1].requires_license);
        assert!(!plugins[1].has_sidecar);
        assert!(plugins[1].has_wasm);
        assert_eq!(plugins[1].ecosystem, "openidea");
        assert_eq!(plugins[1].publisher_namespace, "thoughtworks");

        assert_eq!(plugins[2].tier, "partner");
        assert_eq!(plugins[2].rel_path, "partner/envision/nova-http-server");
        assert!(!plugins[2].requires_license);
        assert!(!plugins[2].has_wasm);
        assert!(!plugins[2].has_web);
        assert_eq!(plugins[2].ecosystem, "thoughtworks");
        assert_eq!(plugins[2].publisher_namespace, "envision");

        // resolve_plugin_dir supports both rel_path and bare slug
        assert_eq!(
            resolve_plugin_dir(root, "partner/envision/nova-http-server").unwrap(),
            partner_dir
        );
        assert_eq!(resolve_plugin_dir(root, "browser-pro").unwrap(), pro_dir);
    }

    #[test]
    fn detects_higher_artifact_versions_in_dist() {
        let dir = tempdir().unwrap();
        let root = dir.path();

        let pro_dir = root.join("plugins/pro/browser-pro");
        let dist_dir = pro_dir.join("dist");
        fs::create_dir_all(&dist_dir).unwrap();
        fs::write(
            pro_dir.join("plugin.toml"),
            r#"
id = "thoughtworks.browser-pro"
name = "Browser Pro"
version = "0.1.0"
engines.thoughtworks = "^2.0"
[[contributes.sidecars]]
id = "agent"
[contributes.sidecars.program]
aarch64-apple-darwin = "bin/aarch64-apple-darwin/tw-browser-agent"
"#,
        )
        .unwrap();

        fs::write(
            dist_dir.join("thoughtworks.browser-pro-0.1.0-aarch64-apple-darwin.oiplugin"),
            b"v010",
        )
        .unwrap();
        fs::write(
            dist_dir.join("thoughtworks.browser-pro-0.1.2-aarch64-apple-darwin-dist.zip"),
            b"v012",
        )
        .unwrap();
        fs::write(
            dist_dir.join("thoughtworks.browser-pro-0.1.10-beta.1-aarch64-apple-darwin.thoughtplugin"),
            b"v0110b1",
        )
        .unwrap();
        fs::write(dist_dir.join("marketplace-index.json"), b"{}").unwrap();
        // Unrelated file should be ignored
        fs::write(dist_dir.join("other.plugin-9.9.9.thoughtplugin"), b"other").unwrap();

        let plugins = discover_local_plugins(root);
        assert_eq!(plugins.len(), 1);
        assert_eq!(plugins[0].version, "0.1.0");
        assert_eq!(
            plugins[0].latest_artifact_version.as_deref(),
            Some("0.1.10-beta.1")
        );
        assert!(plugins[0].artifact_version_ahead);

        // Once a stable 0.1.10 exists, it outranks 0.1.10-beta.1
        fs::write(
            dist_dir.join("thoughtworks.browser-pro-0.1.10-all.thoughtplugin"),
            b"v0110",
        )
        .unwrap();
        let plugins = discover_local_plugins(root);
        assert_eq!(plugins[0].latest_artifact_version.as_deref(), Some("0.1.10"));
        assert!(plugins[0].artifact_version_ahead);

        // When plugin.toml catches up to 0.1.10, artifact_version_ahead is false
        fs::write(
            pro_dir.join("plugin.toml"),
            r#"
id = "thoughtworks.browser-pro"
name = "Browser Pro"
version = "0.1.10"
engines.thoughtworks = "^2.0"
"#,
        )
        .unwrap();
        let plugins = discover_local_plugins(root);
        assert_eq!(plugins[0].latest_artifact_version.as_deref(), Some("0.1.10"));
        assert!(!plugins[0].artifact_version_ahead);
    }

    #[test]
    fn parses_and_deduplicates_macos_signing_identities() {
        let sample = r#"
  1) 3A2E427C6EF2B5DF266F8C3BD30FD146AB4091A4 "Apple Development: pingf0@gmail.com (56353MUZ8T)"
  2) 3A2E427C6EF2B5DF266F8C3BD30FD146AB4091A4 "Apple Development: pingf0@gmail.com (56353MUZ8T)"
  3) BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB "Developer ID Application: Dishui AI Studio (56353MUZ8T)"
  4) CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC "ThoughtWorks Local Dev"
     4 valid identities found
"#;
        let ids = parse_security_find_identity_output(sample);
        assert_eq!(ids.len(), 3);
        assert_eq!(ids[0].kind, "developer-id");
        assert!(ids[0].notarizable);
        assert_eq!(ids[0].team_id.as_deref(), Some("56353MUZ8T"));

        assert_eq!(ids[1].kind, "apple-development");
        assert!(!ids[1].notarizable);
        assert_eq!(ids[1].team_id.as_deref(), Some("56353MUZ8T"));

        assert_eq!(ids[2].kind, "self-signed");
        assert!(!ids[2].notarizable);
        assert_eq!(ids[2].team_id, None);
    }

    #[test]
    fn validates_redacts_and_expands_proxy_config() {
        assert!(validate_proxy_url("http://127.0.0.1:7890").is_ok());
        assert!(validate_proxy_url("socks5h://127.0.0.1:1080").is_ok());
        assert!(validate_proxy_url("ftp://127.0.0.1:21").is_err());
        assert!(validate_proxy_url("127.0.0.1:7890").is_err());
        assert!(validate_proxy_url("http://127.0.0.1:7890 bad").is_err());

        assert_eq!(
            redact_proxy_url("http://alice:s3cr3t@127.0.0.1:7890"),
            "http://***@127.0.0.1:7890"
        );
        assert_eq!(
            redact_proxy_url("http://127.0.0.1:7890"),
            "http://127.0.0.1:7890"
        );

        let disabled = ProxyConfig {
            enabled: false,
            url: Some("http://127.0.0.1:7890".into()),
            no_proxy: None,
        };
        assert!(proxy_env_vars(&disabled).is_empty());

        let enabled = ProxyConfig {
            enabled: true,
            url: Some("http://user:pass@127.0.0.1:7890".into()),
            no_proxy: None,
        };
        let vars = proxy_env_vars(&enabled);
        assert!(vars.iter().any(|(k, v, sec)| k == "HTTPS_PROXY" && v == "http://user:pass@127.0.0.1:7890" && *sec));
        assert!(vars.iter().any(|(k, v, sec)| k == "NO_PROXY" && v == DEFAULT_NO_PROXY && !*sec));
    }
}
