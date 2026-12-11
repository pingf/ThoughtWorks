//! The `thoughtworks` command: this executable in CLI mode (started by the bundle's
//! launcher script with [`CLI_FLAG`]), the socket the app answers it on, and
//! installing the command on `PATH`.

use ide_cli::args::{self, Command};
use ide_cli::{Request, Response, SettingsOperation, SettingsRequest, socket};
use ide_core::{IdeError, IdeResult, IpcPath};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};

/// First argument from `Contents/Resources/bin/thoughtworks`.
const CLI_FLAG: &str = "--cli";
/// How long a starting app has to open its socket.
const START_TIMEOUT: Duration = Duration::from_secs(30);

/// Runs as the `thoughtworks` command when started with [`CLI_FLAG`]; returns the exit code.
pub fn run(identifier: &str) -> Option<i32> {
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() != Some(CLI_FLAG) {
        return None;
    }
    let args: Vec<String> = args.collect();
    #[cfg(windows)]
    ide_cli::attach_console();
    Some(match client(identifier, &args) {
        Ok(()) => 0,
        Err(message) => {
            eprintln!("thoughtworks: {message}");
            1
        }
    })
}

fn client(identifier: &str, args: &[String]) -> Result<(), String> {
    let cwd = std::env::current_dir().map_err(|e| format!("no working directory: {e}"))?;
    let command = args::parse(args, &cwd)?;
    let diff = matches!(command, Command::Diff(_));
    let mut settings = None;
    let targets = match command {
        Command::Help => {
            print!("{}", args::USAGE);
            return Ok(());
        }
        Command::Version => {
            println!("ThoughtWorks {}", env!("CARGO_PKG_VERSION"));
            println!("Build #{}", option_env!("THOUGHTWORKS_BUILD").unwrap_or("dev"));
            return Ok(());
        }
        Command::Open(targets) | Command::Diff(targets) => targets,
        Command::Settings(request) => {
            settings = Some(request);
            Vec::new()
        }
    };
    let socket = socket::socket_path(identifier).ok_or("no cache directory for the ThoughtWorks socket")?;
    let request = Request { diff, settings, ..Request::open(targets) };
    let response = match socket::send(&socket, &request) {
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => {
            start_app()?;
            send_when_started(&socket, &request)?
        }
        sent => sent.map_err(|e| format!("cannot reach ThoughtWorks: {e}"))?,
    };
    match response {
        Response::Ok => Ok(()),
        Response::Data { value } => {
            println!("{}", serde_json::to_string_pretty(&value).map_err(|e| e.to_string())?);
            Ok(())
        }
        Response::Error { message } => Err(message),
    }
}

/// Starts the app detached from this terminal: through Launch Services for a
/// bundle, else (a development build) this executable without [`CLI_FLAG`].
fn start_app() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let image = if cfg!(target_os = "linux") { std::env::var_os("APPIMAGE").map(PathBuf::from) } else { None };
    let exe = ide_cli::install::stable_executable(&exe, image.as_deref()).map_err(|e| e.to_string())?;
    let mut command = match app_bundle(&exe) {
        Some(bundle) => {
            let mut open = std::process::Command::new("/usr/bin/open");
            open.arg("-a").arg(bundle);
            open
        }
        None => std::process::Command::new(&exe),
    };
    command.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    ide_core::process::host_env(&mut command);
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0000_0008 | 0x0000_0200);
    command.spawn().map(drop).map_err(|e| format!("cannot start ThoughtWorks: {e}"))
}

fn send_when_started(socket: &Path, request: &Request) -> Result<Response, String> {
    let start = Instant::now();
    loop {
        match socket::send(socket, request) {
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => {
                if start.elapsed() > START_TIMEOUT {
                    return Err("ThoughtWorks did not start in time".into());
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            sent => return sent.map_err(|e| format!("cannot reach ThoughtWorks: {e}")),
        }
    }
}

/// `….app` of the bundle executable `exe` (`….app/Contents/MacOS/thoughtworks`).
fn app_bundle(exe: &Path) -> Option<PathBuf> {
    let bundle = exe.parent()?.parent()?.parent()?;
    (cfg!(target_os = "macos") && bundle.extension().is_some_and(|e| e == "app")).then(|| bundle.to_path_buf())
}

/// Answers the `thoughtworks` command for this app: its targets open like paths from Finder.
pub fn serve(app: &AppHandle, identifier: &str) {
    let Some(socket) = socket::socket_path(identifier) else { return };
    let app = app.clone();
    let served = socket::serve(&socket, move |request| {
        if let Some(settings) = request.settings {
            return match settings_request(&app, settings) {
                Ok(value) => Response::Data { value },
                Err(error) => Response::Error { message: error.to_string() },
            };
        }
        let handle = app.clone();
        match app.run_on_main_thread(move || {
            if request.diff {
                let mut targets = request.targets.into_iter();
                if let (Some(left), Some(right)) = (targets.next(), targets.next()) {
                    let base = targets.next().map(|base| base.path.into());
                    crate::windows::open_diff_files(
                        &handle,
                        crate::windows::DiffFilesLaunch { left: left.path.into(), right: right.path.into(), base },
                    );
                }
            } else {
                crate::windows::open_targets(&handle, request.targets);
            }
        }) {
            Ok(()) => Response::Ok,
            Err(e) => Response::Error { message: format!("ThoughtWorks cannot open windows: {e}") },
        }
    });
    if let Err(e) = served {
        tracing::warn!("cannot listen for the thoughtworks command on {}: {e}", socket.display());
    }
}

fn settings_request(app: &AppHandle, request: SettingsRequest) -> IdeResult<serde_json::Value> {
    use ide_workspace::settings::SettingsScope;
    let state = app.state::<crate::state::AppState>();
    let window = match &request.project {
        Some(root) => app
            .webview_windows()
            .into_keys()
            .find(|label| {
                state.project(label).is_ok_and(|p| !p.light && p.root.canonicalize().is_ok_and(|path| path == *root))
            })
            .ok_or_else(|| IdeError::invalid("The selected project is not open. Open it in ThoughtWorks first."))?,
        None => "cli-global".to_owned(),
    };
    let scope = if request.project.is_some() { SettingsScope::Project } else { SettingsScope::Global };
    let project = if scope == SettingsScope::Project { Some(state.project(&window)?) } else { None };
    let store = project.as_ref().map(|p| p.settings.as_ref()).unwrap_or(&state.global_settings);
    match request.operation {
        SettingsOperation::Get { key } => {
            let mut value = serde_json::to_value(store.reload()).map_err(|e| IdeError::internal(e.to_string()))?;
            ide_ssh::secrets::SecretReferences::redact_json(&mut value);
            if let Some(key) = key {
                value = key
                    .split('.')
                    .try_fold(&value, |value, key| value.get(key))
                    .cloned()
                    .ok_or_else(|| IdeError::invalid(format!("unknown setting {key:?}")))?;
            }
            Ok(value)
        }
        SettingsOperation::Set { key, value } => {
            let applied = ide_host::ops::project::set_settings_by(&state.host, &window, scope, &key, &value, "cli")?;
            crate::commands::app::settings_applied(&state, &window, &key, &applied);
            Ok(serde_json::json!({"saved": true}))
        }
        SettingsOperation::Export { path } => {
            let storage = if scope == SettingsScope::Global {
                ide_store::kv::KvRepo::new(ide_store::app_store(&state.data_dir))
                    .ui_entries("global")?
                    .into_iter()
                    .filter(|(key, _)| exported_storage_key(key))
                    .filter_map(|(key, value)| value.as_str().map(|value| (key, value.to_owned())))
                    .collect()
            } else {
                Default::default()
            };
            store.export_bundle_scope(scope, &path, storage)?;
            Ok(serde_json::json!({"exported": path}))
        }
        SettingsOperation::Import { path } => {
            let (_, storage) = store.import_bundle_scope(scope, &path, "cli")?;
            let applied = ide_host::ops::project::refresh_settings(&state.host, &window, scope)?;
            crate::commands::app::settings_applied(&state, &window, "*", &applied);
            if scope == SettingsScope::Global {
                let entries = storage
                    .into_iter()
                    .filter(|(key, _)| exported_storage_key(key))
                    .map(|(key, value)| ide_core::event::UiStateEntry {
                        scope: "global".into(),
                        key,
                        value: Some(value),
                    })
                    .collect();
                let result = ide_host::ops::ui_state::write(&state.host, &window, entries, "settings-import".into())
                    .map_err(|e| {
                        IdeError::internal(format!(
                            "Settings imported, but companion templates and preferences could not be saved: {e}"
                        ))
                    })?;
                state.sink.emit(ide_core::IdeEvent::UiStateChanged {
                    store_id: result.store_id,
                    revision: result.revision,
                    entries: result.entries,
                    origin: "settings-import".into(),
                });
            }
            Ok(serde_json::json!({"imported": path, "restartRecommended": true}))
        }
    }
}

fn exported_storage_key(key: &str) -> bool {
    ["thoughtworks.liveTemplates.", "thoughtworks.fileTemplates.", "thoughtworks.postfix.", "thoughtworks.macros."]
        .iter()
        .any(|prefix| key.starts_with(prefix))
        || matches!(
            key,
            "thoughtworks.projectTree.options"
                | "thoughtworks.todo.v1"
                | "thoughtworks.vim.v1"
                | "thoughtworks.vcs.diffOptions"
                | "thoughtworks.vcs.diffPreview"
                | "thoughtworks.vcs.branchesPopup.options"
                | "thoughtworks.merge.autoApplyNonConflicting"
                | "thoughtworks.markdown.defaultMode"
                | "thoughtworks.imageViewer.chessboard"
                | "thoughtworks.welcome.reopenLastProject"
        )
}

fn install_error(e: std::io::Error) -> IdeError {
    if e.kind() == ErrorKind::Interrupted { IdeError::cancelled() } else { IdeError::internal(e.to_string()) }
}

/// Links the `thoughtworks` command onto `PATH`; returns the link. Blocks while the
/// administrator password prompt is up.
pub fn install() -> IdeResult<crate::commands::window::CliInstallation> {
    let result = ide_cli::install::install_current().map_err(install_error)?;
    Ok(crate::commands::window::CliInstallation {
        path: result.path.into(),
        path_directory: result.path_directory.map(Into::into),
    })
}

/// Removes every installed `thoughtworks` command link; returns them.
pub fn uninstall() -> IdeResult<Vec<IpcPath>> {
    let links = ide_cli::install::uninstall_current().map_err(install_error)?;
    Ok(links.into_iter().map(Into::into).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundle_of_the_app_executable() {
        let exe = Path::new("/Applications/ThoughtWorks.app/Contents/MacOS/thoughtworks");
        let expected = cfg!(target_os = "macos").then(|| PathBuf::from("/Applications/ThoughtWorks.app"));
        assert_eq!(app_bundle(exe), expected);
        assert_eq!(app_bundle(Path::new("/repo/target/debug/thoughtworks")), None);
    }
}
