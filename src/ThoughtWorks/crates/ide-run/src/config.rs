//! User-defined run configurations, stored in the project database (plans/4.md §2) as two
//! JSON documents of the same shape as the former `.thoughtworks/run.toml`:
//!
//! ```json
//! { "configurations": [{ "id": "user:server", "name": "Server", "kind": "shell",
//!     "command": "cargo", "args": ["run", "--release"], "cwd": "server",
//!     "env": { "RUST_LOG": "debug" }, "debug-adapter": "codelldb", "allow-parallel": true,
//!     "folder": "Servers", "params": { "mode": "command" }, "env-files": [".env"],
//!     "include-system-env": false, "stdin-file": "input.txt", "output-file": "out/server.log",
//!     "before-launch": [{ "kind": "build" }, { "kind": "run", "target": "user:migrate" }],
//!     "emulate-terminal": true, "stop-command": "docker stop server" }],
//!   "templates": [{ "kind": "npm", "env": { "NODE_ENV": "development" } }] }
//! ```
//!
//! `run` holds the configurations shared with the team (exported to `project.export.json`),
//! `run.local` the workspace-only ones and the suppressed detections. A `run.toml` /
//! `run.local.toml` found in `.thoughtworks/` is imported once and moved to `legacy/`.

use crate::BuildPolicy;
use crate::{BeforeLaunchTask, RunConfig, RunExtras};
use ide_core::{IdeError, IdeResult, project_dir};
use ide_store::settings::ConfigRepo;
use serde::Deserialize;
use serde_json::{Map, Value as Json, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

const CONFIGURATIONS: &str = "configurations";
const TEMPLATES: &str = "templates";
const SUPPRESSED: &str = "suppressed-ids";

/// The shared and the workspace-only document, and the file each was imported from.
#[derive(Clone, Copy)]
enum Doc {
    Shared,
    Local,
}

impl Doc {
    const fn kind(self) -> &'static str {
        match self {
            Doc::Shared => "run",
            Doc::Local => "run.local",
        }
    }

    fn legacy_file(self, root: &Path) -> PathBuf {
        project_dir::path(root, if matches!(self, Doc::Shared) { "run.toml" } else { "run.local.toml" })
    }
}

#[derive(Deserialize)]
struct FileDoc {
    #[serde(default, rename = "suppressed-ids")]
    suppressed_ids: Vec<String>,
    #[serde(default)]
    configurations: Vec<FileConfig>,
    #[serde(default)]
    templates: Vec<FileConfig>,
}

fn yes() -> bool {
    true
}

/// A before launch task as the configuration file writes it (`project-dir` in kebab case).
#[derive(Deserialize)]
struct FileTask {
    kind: String,
    #[serde(default)]
    target: String,
    #[serde(default, alias = "projectDir", alias = "project-dir")]
    project_dir: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct FileComposeOverride {
    ports: Vec<String>,
    run_options: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct FileConfig {
    id: Option<String>,
    name: Option<String>,
    kind: Option<String>,
    #[serde(default)]
    command: String,
    #[serde(default)]
    args: Vec<String>,
    cwd: Option<PathBuf>,
    module: Option<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default, alias = "isTest", alias = "is_test")]
    is_test: bool,
    #[serde(alias = "debugAdapter", alias = "debug_adapter")]
    debug_adapter: Option<String>,
    #[serde(default, alias = "allowParallel", alias = "allow_parallel")]
    allow_parallel: bool,
    #[serde(default)]
    params: BTreeMap<String, String>,
    folder: Option<String>,
    #[serde(default = "yes", alias = "includeSystemEnv")]
    include_system_env: bool,
    #[serde(default, alias = "envFiles")]
    env_files: Vec<String>,
    #[serde(alias = "stdinFile")]
    stdin_file: Option<String>,
    #[serde(alias = "outputFile")]
    output_file: Option<String>,
    #[serde(default, alias = "beforeLaunch")]
    before_launch: Vec<FileTask>,
    #[serde(alias = "buildPolicy")]
    build_policy: Option<BuildPolicy>,
    #[serde(default)]
    compound: Vec<String>,
    #[serde(default, alias = "showOnStdout")]
    show_on_stdout: bool,
    #[serde(default, alias = "showOnStderr")]
    show_on_stderr: bool,
    #[serde(alias = "openToolWindow")]
    open_tool_window: Option<bool>,
    #[serde(default, alias = "focusToolWindow")]
    focus_tool_window: bool,
    #[serde(default, alias = "emulateTerminal")]
    emulate_terminal: bool,
    #[serde(alias = "stopCommand")]
    stop_command: Option<String>,
    target: Option<String>,
    compose_override: Option<FileComposeOverride>,
    #[serde(alias = "testRunner")]
    test_runner: Option<String>,
    #[serde(default)]
    watch: bool,
}

pub(crate) fn slug(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches('-').to_owned()
}

fn repo(root: &Path) -> ConfigRepo {
    ConfigRepo::project(root)
}

/// The stored document, importing its legacy TOML file the first time.
fn read_json(root: &Path, doc: Doc) -> IdeResult<Option<Json>> {
    let owner_root = root.to_string_lossy();
    Ok(repo(root).doc_or_import(
        doc.kind(),
        &ide_store::project_key(root),
        Some(&owner_root),
        &doc.legacy_file(root),
    )?)
}

fn read_doc(root: &Path, doc: Doc) -> IdeResult<Option<FileDoc>> {
    read_json(root, doc)?
        .map(|j| {
            serde_json::from_value(j).map_err(|e| IdeError::invalid(format!("{} configurations: {e}", doc.kind())))
        })
        .transpose()
}

/// The shared document as stored (exported to `project.export.json`).
pub(crate) fn shared_doc(root: &Path) -> IdeResult<Option<Json>> {
    read_json(root, Doc::Shared)
}

/// Whether `doc` is a valid shared document.
pub(crate) fn check_doc(doc: &Json) -> IdeResult<()> {
    serde_json::from_value::<FileDoc>(doc.clone())
        .map(drop)
        .map_err(|e| IdeError::invalid(format!("run configurations: {e}")))
}

/// Replaces the shared document (an import), validated first.
pub(crate) fn put_shared_doc(root: &Path, doc: &Json) -> IdeResult<()> {
    check_doc(doc)?;
    let owner_root = root.to_string_lossy();
    repo(root).put_doc(Doc::Shared.kind(), &ide_store::project_key(root), Some(&owner_root), Some(doc))?;
    Ok(())
}

fn non_empty(s: Option<String>) -> Option<String> {
    s.filter(|s| !s.trim().is_empty())
}

fn convert(configs: Vec<FileConfig>, local: bool) -> Vec<RunConfig> {
    let mut out = Vec::with_capacity(configs.len());
    for (i, c) in configs.into_iter().enumerate() {
        let name = c.name.filter(|n| !n.is_empty()).unwrap_or_else(|| {
            if c.command.is_empty() { format!("Configuration {}", i + 1) } else { c.command.clone() }
        });
        let id = c.id.filter(|id| !id.is_empty()).unwrap_or_else(|| format!("user:{}", slug(&name)));
        out.push(RunConfig {
            id,
            name,
            kind: c.kind.filter(|k| !k.is_empty()).unwrap_or_else(|| "shell".to_owned()),
            command: c.command,
            args: c.args,
            cwd: c.cwd.filter(|p| !p.as_os_str().is_empty()).map(Into::into),
            env: c.env,
            detected: false,
            is_test: c.is_test,
            debug_adapter: c.debug_adapter.filter(|d| !d.is_empty()),
            allow_parallel: c.allow_parallel,
            extras: RunExtras {
                module: c.module,
                params: c.params,
                folder: non_empty(c.folder),
                local,
                include_system_env: c.include_system_env,
                env_files: c.env_files.into_iter().filter(|f| !f.trim().is_empty()).collect(),
                stdin_file: non_empty(c.stdin_file),
                output_file: non_empty(c.output_file),
                before_launch: c
                    .before_launch
                    .into_iter()
                    .filter(|t| !t.kind.is_empty())
                    .map(|t| BeforeLaunchTask { kind: t.kind, target: t.target, project_dir: t.project_dir })
                    .collect(),
                build_policy: c.build_policy,
                compound: c.compound,
                show_on_stdout: c.show_on_stdout,
                show_on_stderr: c.show_on_stderr,
                open_tool_window: c.open_tool_window,
                focus_tool_window: c.focus_tool_window,
                emulate_terminal: c.emulate_terminal,
                stop_command: non_empty(c.stop_command),
                // Only the exact empty string explicitly selects Local machine.
                target: c.target.filter(|s| s.is_empty() || !s.trim().is_empty()),
                compose_override: c
                    .compose_override
                    .map(|p| crate::ComposeOverride { ports: p.ports, run_options: p.run_options }),
                test_runner: non_empty(c.test_runner),
                watch: c.watch,
                executor: None,
                display: None,
            },
        });
    }
    out
}

/// Shared configurations followed by workspace-local ones.
pub(crate) fn load(root: &Path) -> IdeResult<Vec<RunConfig>> {
    let mut out = read_doc(root, Doc::Shared)?.map(|d| convert(d.configurations, false)).unwrap_or_default();
    if let Some(local) = read_doc(root, Doc::Local)? {
        let ids: Vec<String> = out.iter().map(|c| c.id.clone()).collect();
        out.extend(convert(local.configurations, true).into_iter().filter(|c| !ids.contains(&c.id)));
    }
    Ok(out)
}

pub(crate) fn load_templates(root: &Path) -> IdeResult<Vec<RunConfig>> {
    Ok(read_doc(root, Doc::Shared)?.map(|d| convert(d.templates, false)).unwrap_or_default())
}

pub(crate) fn load_suppressed(root: &Path) -> IdeResult<Vec<String>> {
    Ok(read_doc(root, Doc::Local)?.map(|d| d.suppressed_ids).unwrap_or_default())
}

fn to_json(c: &RunConfig) -> Json {
    let mut t = Map::new();
    let mut put = |k: &str, v: Json| {
        t.insert(k.to_owned(), v);
    };
    put("id", json!(c.id));
    put("name", json!(c.name));
    put("kind", json!(c.kind));
    put("command", json!(c.command));
    if !c.args.is_empty() {
        put("args", json!(c.args));
    }
    if let Some(module) = &c.extras.module {
        put("module", json!(module));
    }
    if let Some(cwd) = &c.cwd {
        put("cwd", json!(cwd.to_string_lossy().replace('\\', "/")));
    }
    if !c.env.is_empty() {
        put("env", json!(c.env));
    }
    if c.is_test {
        put("is-test", json!(true));
    }
    if let Some(adapter) = &c.debug_adapter {
        put("debug-adapter", json!(adapter));
    }
    if c.allow_parallel {
        put("allow-parallel", json!(true));
    }
    let x = &c.extras;
    if let Some(folder) = &x.folder {
        put("folder", json!(folder));
    }
    if !x.params.is_empty() {
        put("params", json!(x.params));
    }
    if !x.include_system_env {
        put("include-system-env", json!(false));
    }
    if !x.env_files.is_empty() {
        put("env-files", json!(x.env_files));
    }
    if let Some(f) = &x.stdin_file {
        put("stdin-file", json!(f));
    }
    if let Some(f) = &x.output_file {
        put("output-file", json!(f));
    }
    if !x.before_launch.is_empty() {
        let tasks: Vec<Json> = x
            .before_launch
            .iter()
            .map(|task| {
                let mut obj = serde_json::Map::new();
                obj.insert("kind".into(), json!(task.kind));
                if !task.target.is_empty() {
                    obj.insert("target".into(), json!(task.target));
                }
                if let Some(dir) = &task.project_dir {
                    obj.insert("project-dir".into(), json!(dir));
                }
                Json::Object(obj)
            })
            .collect();
        put("before-launch", Json::Array(tasks));
    }
    if let Some(policy) = x.build_policy {
        put("build-policy", json!(policy.key()));
    }
    if !x.compound.is_empty() {
        put("compound", json!(x.compound));
    }
    for (key, on) in [
        ("show-on-stdout", x.show_on_stdout),
        ("show-on-stderr", x.show_on_stderr),
        ("focus-tool-window", x.focus_tool_window),
        ("emulate-terminal", x.emulate_terminal),
        ("watch", x.watch),
    ] {
        if on {
            put(key, json!(true));
        }
    }
    if let Some(open) = x.open_tool_window {
        put("open-tool-window", json!(open));
    }
    if let Some(stop) = &x.stop_command {
        put("stop-command", json!(stop));
    }
    if let Some(target) = &x.target {
        put("target", json!(target));
    }
    if let Some(pair) = &x.compose_override {
        put("compose-override", json!({ "ports": pair.ports, "run-options": pair.run_options }));
    }
    if let Some(runner) = &x.test_runner {
        put("test-runner", json!(runner));
    }
    Json::Object(t)
}

/// Replaces the `key` array in `doc`, keeping its other keys.
fn write_array(
    root: &Path,
    doc: Doc,
    key: &str,
    configs: &[&RunConfig],
    suppressed: Option<&[String]>,
) -> IdeResult<()> {
    let existing = read_json(root, doc)?;
    if existing.is_none() && configs.is_empty() && suppressed.is_none_or(|ids| ids.is_empty()) {
        return Ok(());
    }
    // A document that is not an object is replaced.
    let mut map = match existing.clone() {
        Some(Json::Object(map)) => map,
        _ => Map::new(),
    };
    if configs.is_empty() {
        map.remove(key);
    } else {
        map.insert(key.to_owned(), Json::Array(configs.iter().map(|c| to_json(c)).collect()));
    }
    if let Some(ids) = suppressed {
        if ids.is_empty() {
            map.remove(SUPPRESSED);
        } else {
            map.insert(SUPPRESSED.to_owned(), json!(ids));
        }
    }
    let updated = Json::Object(map);
    if existing.as_ref() == Some(&updated) {
        return Ok(());
    }
    repo(root).put_doc(doc.kind(), &ide_store::project_key(root), Some(&root.to_string_lossy()), Some(&updated))?;
    Ok(())
}

/// Adds `entry` to `.thoughtworks/.gitignore` unless it is already listed.
pub(crate) fn ignore_private(root: &Path, entry: &str) -> IdeResult<()> {
    let file = project_dir::path(root, ".gitignore");
    let current = fs::read_to_string(&file).unwrap_or_default();
    if current.lines().any(|l| l.trim() == entry) {
        return Ok(());
    }
    let mut text = current;
    if text.is_empty() {
        text.push_str("# Per-user IDE state\n");
    } else if !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(entry);
    text.push('\n');
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::write(file, text)?;
    Ok(())
}

pub(crate) fn save(root: &Path, configs: &[RunConfig], removed_detected_ids: &[String]) -> IdeResult<()> {
    let mut suppressed = load_suppressed(root)?;
    suppressed.extend_from_slice(removed_detected_ids);
    suppressed.sort();
    suppressed.dedup();
    suppressed.retain(|id| !configs.iter().any(|c| &c.id == id));
    let (local, shared): (Vec<&RunConfig>, Vec<&RunConfig>) = configs.iter().partition(|c| c.extras.local);
    write_array(root, Doc::Shared, CONFIGURATIONS, &shared, None)?;
    write_array(root, Doc::Local, CONFIGURATIONS, &local, Some(&suppressed))
}

pub(crate) fn save_templates(root: &Path, templates: &[RunConfig]) -> IdeResult<()> {
    write_array(root, Doc::Shared, TEMPLATES, &templates.iter().collect::<Vec<_>>(), None)
}
