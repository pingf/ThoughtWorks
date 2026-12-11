mod builder;
mod keys;
mod license;
mod signing;
mod workspace;

use builder::{AppReleaseRequest, BuildManager, BuildRequest, BuildStateEvent};
use chrono::Utc;
use keys::{VaultStatus, default_license_key_path, default_publisher_key_path};
use license::{
    IssueLicenseRequest, IssuedLicenseRecord, VerifyLicenseResult, append_ledger_record,
    default_issued_dir, delete_ledger_record, issue_token, load_ledger, sanitize_filename_part,
    save_token_file, verify_token,
};
use std::fs;
use std::path::{Path, PathBuf};
use tauri::{AppHandle, State};
use tauri_plugin_opener::OpenerExt;
use workspace::{
    WorkspaceOverview, check_toolchain, discover_local_plugins, load_config,
    normalize_workspace_root, resolve_plugin_dir, resolve_workspace_root, save_config,
};

fn effective_license_key_path(override_path: Option<&str>) -> Result<PathBuf, String> {
    if let Some(p) = override_path.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(PathBuf::from(p));
    }
    let cfg = load_config();
    if let Some(p) = cfg.license_key_path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(PathBuf::from(p));
    }
    default_license_key_path()
}

fn effective_publisher_key_path(override_path: Option<&str>) -> Result<PathBuf, String> {
    if let Some(p) = override_path.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(PathBuf::from(p));
    }
    let cfg = load_config();
    if let Some(p) = cfg.publisher_key_path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(PathBuf::from(p));
    }
    default_publisher_key_path()
}

fn build_workspace_overview(root: Option<PathBuf>) -> WorkspaceOverview {
    let valid = root.as_deref().is_some_and(workspace::is_valid_thoughtworks_root);
    let app_release = if valid {
        root.as_deref().map(workspace::discover_app_release_info)
    } else {
        None
    };
    let plugins = if valid {
        root.as_deref().map(discover_local_plugins).unwrap_or_default()
    } else {
        Vec::new()
    };
    let toolchain = check_toolchain(root.as_deref());
    let cfg = load_config();
    WorkspaceOverview {
        workspace_root: root.map(|p| p.display().to_string()),
        workspace_valid: valid,
        app_release,
        plugins,
        toolchain,
        proxy: cfg.proxy,
        env_proxy_detected: workspace::detect_env_proxy(),
    }
}

#[tauri::command]
fn get_workspace_overview() -> Result<WorkspaceOverview, String> {
    Ok(build_workspace_overview(resolve_workspace_root()))
}

#[tauri::command]
fn set_workspace_root(path: String) -> Result<WorkspaceOverview, String> {
    let normalized = normalize_workspace_root(Path::new(path.trim())).ok_or_else(|| {
        format!(
            "Selected folder ({}) is not a ThoughtWorks workspace (expected plugins/ and scripts/pack-plugin.ts).",
            path.trim()
        )
    })?;
    let mut cfg = load_config();
    cfg.workspace_root = Some(normalized.display().to_string());
    save_config(&cfg)?;
    Ok(build_workspace_overview(Some(normalized)))
}

#[tauri::command]
fn get_vault_status() -> Result<VaultStatus, String> {
    let root = resolve_workspace_root();
    let plugins = root.as_deref().map(discover_local_plugins).unwrap_or_default();
    let lic_path = effective_license_key_path(None)?;
    let pub_path = effective_publisher_key_path(None)?;
    Ok(keys::get_vault_status(&lic_path, &pub_path, &plugins))
}

#[tauri::command]
fn save_release_signing_config(
    apple_signing_identity: Option<String>,
    apple_notary_profile: Option<String>,
    apple_id: Option<String>,
    apple_team_id: Option<String>,
    tauri_signing_key_path: Option<String>,
) -> Result<WorkspaceOverview, String> {
    let clean = |v: Option<String>| v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let mut cfg = load_config();
    cfg.apple_signing_identity = clean(apple_signing_identity);
    cfg.apple_notary_profile = clean(apple_notary_profile);
    cfg.apple_id = clean(apple_id);
    cfg.apple_team_id = clean(apple_team_id);
    cfg.tauri_signing_key_path = clean(tauri_signing_key_path);
    save_config(&cfg)?;
    Ok(build_workspace_overview(resolve_workspace_root()))
}

#[tauri::command]
fn save_proxy_config(
    enabled: bool,
    url: Option<String>,
    no_proxy: Option<String>,
) -> Result<WorkspaceOverview, String> {
    let cleaned_url = url.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let cleaned_no_proxy = no_proxy.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    if enabled {
        let Some(ref u) = cleaned_url else {
            return Err("启用代理前请先填写代理地址，例如 http://127.0.0.1:7890".into());
        };
        workspace::validate_proxy_url(u)?;
    } else if let Some(ref u) = cleaned_url {
        workspace::validate_proxy_url(u)?;
    }
    let mut cfg = load_config();
    cfg.proxy = workspace::ProxyConfig {
        enabled,
        url: cleaned_url,
        no_proxy: cleaned_no_proxy,
    };
    save_config(&cfg)?;
    Ok(build_workspace_overview(resolve_workspace_root()))
}

#[tauri::command]
async fn test_proxy_connection(url: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || workspace::test_proxy_connection(&url))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
fn set_key_paths(
    license_key_path: Option<String>,
    publisher_key_path: Option<String>,
) -> Result<VaultStatus, String> {
    let mut cfg = load_config();
    cfg.license_key_path = license_key_path
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    cfg.publisher_key_path = publisher_key_path
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    save_config(&cfg)?;
    get_vault_status()
}

#[tauri::command]
fn generate_license_key(
    overwrite: bool,
    sync_plugin_slug: Option<String>,
) -> Result<VaultStatus, String> {
    let root = resolve_workspace_root();
    let lic_path = effective_license_key_path(None)?;
    let sync_dir = match (root.as_deref(), sync_plugin_slug.as_deref().map(str::trim).filter(|s| !s.is_empty())) {
        (Some(r), Some(slug)) => resolve_plugin_dir(r, slug).or_else(|| Some(r.join("plugins/pro").join(slug))),
        _ => None,
    };
    keys::generate_license_key(&lic_path, root.as_deref(), overwrite, sync_dir.as_deref())?;
    get_vault_status()
}

#[tauri::command]
fn sync_license_pub(plugin_slug: String) -> Result<VaultStatus, String> {
    let root = resolve_workspace_root()
        .ok_or_else(|| "Workspace root is not configured. Select your ThoughtWorks repo first.".to_string())?;
    let plugin_dir = resolve_plugin_dir(&root, plugin_slug.trim())
        .unwrap_or_else(|| root.join("plugins/pro").join(plugin_slug.trim()));
    if !plugin_dir.is_dir() {
        return Err(format!("Plugin directory not found: {}", plugin_dir.display()));
    }
    let lic_path = effective_license_key_path(None)?;
    keys::sync_license_pub_to_plugin(&lic_path, &plugin_dir)?;
    get_vault_status()
}

#[tauri::command]
fn generate_publisher_key(overwrite: bool) -> Result<VaultStatus, String> {
    let root = resolve_workspace_root();
    let pub_path = effective_publisher_key_path(None)?;
    keys::generate_publisher_key(&pub_path, root.as_deref(), overwrite)?;
    get_vault_status()
}

#[tauri::command]
fn detect_local_device_fingerprint(plugin_slug: String) -> Result<String, String> {
    let root = resolve_workspace_root()
        .ok_or_else(|| "Workspace root is not configured.".to_string())?;
    workspace::detect_local_device_fingerprint(&root, plugin_slug.trim())
}

#[tauri::command]
fn issue_license(req: IssueLicenseRequest) -> Result<IssuedLicenseRecord, String> {
    let lic_path = effective_license_key_path(req.key_path.as_deref())?;
    let signing_key = keys::load_license_signing_key(&lic_path)?;

    // Check against the target plugin's license.pub if available so we never issue an unverifiable token.
    let expected_pub = if let (Some(root), Some(slug)) = (
        resolve_workspace_root(),
        req.plugin_slug.as_deref().map(str::trim).filter(|s| !s.is_empty()),
    ) {
        let pub_file = resolve_plugin_dir(&root, slug)
            .unwrap_or_else(|| root.join("plugins/pro").join(slug))
            .join("license.pub");
        fs::read_to_string(pub_file)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty() && !s.starts_with("REPLACE_"))
    } else {
        None
    };

    let now = Utc::now();
    let (token, payload) = issue_token(
        &signing_key,
        expected_pub.as_deref(),
        &req.product,
        &req.licensee,
        req.days,
        req.until.as_deref(),
        req.device.as_deref(),
        now,
    )?;

    let out_file = match req.out_path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(custom) => PathBuf::from(custom),
        None => {
            let dir = default_issued_dir()?;
            let slug_name = sanitize_filename_part(&payload.licensee);
            let date_tag = now.format("%Y%m%d-%H%M%S");
            dir.join(format!("{slug_name}-{date_tag}.twlic"))
        }
    };
    save_token_file(&out_file, &token)?;

    append_ledger_record(
        &payload,
        token,
        Some(out_file.display().to_string()),
        req.note,
    )
}

#[tauri::command]
fn save_license_to_file(path: String, token: String) -> Result<String, String> {
    let target = PathBuf::from(path.trim());
    save_token_file(&target, &token)?;
    Ok(target.display().to_string())
}

#[tauri::command]
fn verify_license(
    token: Option<String>,
    file_path: Option<String>,
    public_key: Option<String>,
    plugin_slug: Option<String>,
    expected_product: Option<String>,
    expected_device: Option<String>,
) -> Result<VerifyLicenseResult, String> {
    let raw_token = match (
        token.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        file_path.as_deref().map(str::trim).filter(|s| !s.is_empty()),
    ) {
        (Some(t), _) => t.to_string(),
        (None, Some(fp)) => fs::read_to_string(fp)
            .map_err(|e| format!("Failed to read license file {fp}: {e}"))?,
        (None, None) => return Err("Provide a license token or choose a .twlic file to verify.".into()),
    };

    let resolved_pub = if let Some(pk) = public_key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        pk.to_string()
    } else if let (Some(root), Some(slug)) = (
        resolve_workspace_root(),
        plugin_slug.as_deref().map(str::trim).filter(|s| !s.is_empty()),
    ) {
        let pub_path = resolve_plugin_dir(&root, slug)
            .unwrap_or_else(|| root.join("plugins/pro").join(slug))
            .join("license.pub");
        fs::read_to_string(&pub_path)
            .map_err(|e| format!("Failed to read {}: {e}", pub_path.display()))?
            .trim()
            .to_string()
    } else {
        let lic_path = effective_license_key_path(None)?;
        let sk = keys::load_license_signing_key(&lic_path)?;
        license::public_key_base64url(&sk)
    };

    Ok(verify_token(
        &raw_token,
        &resolved_pub,
        expected_product.as_deref(),
        expected_device.as_deref(),
        Utc::now(),
    ))
}

#[tauri::command]
fn list_issued_licenses() -> Result<Vec<IssuedLicenseRecord>, String> {
    load_ledger()
}

#[tauri::command]
fn delete_issued_license(id: String) -> Result<Vec<IssuedLicenseRecord>, String> {
    delete_ledger_record(id.trim())
}

#[tauri::command]
async fn start_plugin_build(
    app: AppHandle,
    manager: State<'_, BuildManager>,
    mut req: BuildRequest,
) -> Result<BuildStateEvent, String> {
    let root = resolve_workspace_root()
        .ok_or_else(|| "Workspace root is not configured. Select your ThoughtWorks repo first.".to_string())?;
    if !req.unsigned
        && req
            .publisher_key_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_none()
    {
        if let Ok(path) = effective_publisher_key_path(None) {
            req.publisher_key_path = Some(path.display().to_string());
        }
    }
    builder::start_build(app, &manager, root, req).await
}

#[tauri::command]
async fn start_app_release(
    app: AppHandle,
    manager: State<'_, BuildManager>,
    req: AppReleaseRequest,
) -> Result<BuildStateEvent, String> {
    let root = resolve_workspace_root()
        .ok_or_else(|| "Workspace root is not configured. Select your ThoughtWorks repo first.".to_string())?;
    if let Some(identity) = req
        .apple_signing_identity
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && req.profile != "dry-run")
    {
        let check = signing::preflight(identity);
        if !check.ok {
            return Err(format!(
                "签名证书预检失败：{}{}",
                check.message,
                check.detail.map(|d| format!("（{d}）")).unwrap_or_default()
            ));
        }
    }
    builder::start_app_release(app, &manager, root, req).await
}

#[tauri::command]
async fn check_signing_identity(identity: String) -> Result<signing::SigningPreflight, String> {
    tauri::async_runtime::spawn_blocking(move || signing::preflight(&identity))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn repair_signing_chain() -> Result<Vec<String>, String> {
    tauri::async_runtime::spawn_blocking(signing::install_apple_intermediates)
        .await
        .map_err(|e| e.to_string())?
}

/// Apps launched from Finder/Dock get launchd's minimal PATH, so `node` (nvm) and `cargo`
/// (~/.cargo/bin) are missing. Adopt the login shell's PATH once, before any thread starts.
fn adopt_login_shell_path() {
    if !cfg!(target_os = "macos") {
        return;
    }
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
    let Ok(out) = std::process::Command::new(&shell)
        .args(["-ilc", "printf '__TWPATH__%s' \"$PATH\""])
        .stdin(std::process::Stdio::null())
        .output()
    else {
        return;
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let Some(path) = text.rsplit("__TWPATH__").next().map(str::trim) else {
        return;
    };
    if path.is_empty() || !text.contains("__TWPATH__") {
        return;
    }
    let mut merged: Vec<String> = path.split(':').map(str::to_string).collect();
    if let Ok(current) = std::env::var("PATH") {
        for p in current.split(':') {
            if !merged.iter().any(|m| m == p) {
                merged.push(p.to_string());
            }
        }
    }
    // SAFETY: called at the top of `run()` before Tauri or Tokio spawn any threads.
    unsafe { std::env::set_var("PATH", merged.join(":")) };
}

#[tauri::command]
async fn cancel_plugin_build(manager: State<'_, BuildManager>) -> Result<(), String> {
    builder::cancel_build(&manager).await
}

#[tauri::command]
async fn get_build_state(manager: State<'_, BuildManager>) -> Result<Option<BuildStateEvent>, String> {
    Ok(builder::current_build_state(&manager).await)
}

#[tauri::command]
fn reveal_path(app: AppHandle, path: String) -> Result<(), String> {
    let target = PathBuf::from(path.trim());
    if target.is_file() {
        app.opener()
            .reveal_item_in_dir(&target)
            .map_err(|e| format!("Failed to reveal file: {e}"))
    } else if target.is_dir() {
        app.opener()
            .open_path(target.display().to_string(), None::<&str>)
            .map_err(|e| format!("Failed to open directory: {e}"))
    } else {
        Err(format!("Path does not exist: {}", target.display()))
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    adopt_login_shell_path();
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .manage(BuildManager::default())
        .invoke_handler(tauri::generate_handler![
            get_workspace_overview,
            set_workspace_root,
            save_release_signing_config,
            save_proxy_config,
            test_proxy_connection,
            get_vault_status,
            set_key_paths,
            generate_license_key,
            sync_license_pub,
            generate_publisher_key,
            detect_local_device_fingerprint,
            issue_license,
            save_license_to_file,
            verify_license,
            list_issued_licenses,
            delete_issued_license,
            start_plugin_build,
            start_app_release,
            check_signing_identity,
            repair_signing_chain,
            cancel_plugin_build,
            get_build_state,
            reveal_path,
        ])
        .run(tauri::generate_context!())
        .expect("error while running ThoughtWorks Pro Studio");
}
