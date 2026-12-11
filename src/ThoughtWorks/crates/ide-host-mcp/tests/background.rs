//! Integration tests verifying `ide_host_mcp::Registry` interaction with background-project policy.

use ide_host::mcp::BackgroundProjects;
use ide_host::{Host, HostConfig, Project};
use ide_mcp::ToolRegistry;
use ide_workspace::SettingsScope;
use serde_json::json;
use std::path::PathBuf;
use std::sync::Arc;

struct Fixture {
    host: Arc<Host>,
    base: PathBuf,
    _tmp: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let base = dunce::canonicalize(tmp.path()).unwrap();
        for name in ["inventory", "billing"] {
            std::fs::create_dir_all(base.join(name).join("parts")).unwrap();
            std::fs::write(base.join(name).join("notes.txt"), "stock\n").unwrap();
        }
        let host = Arc::new(Host::new(HostConfig {
            config_dir: base.join("config"),
            data_dir: base.join("data"),
            local_data_dir: base.join("local"),
            languages: Arc::new(ide_language::LanguageRegistry::load(None).unwrap()),
            syntax: Arc::default(),
            sink_for: Box::new(|_| Arc::new(|_| {})),
            owner: |w| w,
            runtime: tokio::runtime::Handle::current(),
            project_environment: false,
        }));
        let fixture = Self { host, base, _tmp: tmp };
        fixture.set("enabled", json!(true));
        fixture.set("backgroundProjects", json!("listed"));
        fixture.list(&["inventory", "billing"]);
        fixture
    }

    fn set(&self, key: &str, value: serde_json::Value) {
        self.host.global_settings.set(SettingsScope::Global, &format!("mcpServer.{key}"), value).unwrap();
    }

    fn list(&self, names: &[&str]) {
        self.set("backgroundProjectPaths", json!(names.iter().map(|name| self.root(name)).collect::<Vec<_>>()));
    }

    fn root(&self, name: &str) -> PathBuf {
        self.base.join(name)
    }

    fn background(&self) -> &BackgroundProjects {
        &self.host.mcp_background
    }

    fn open(&self, name: &str) -> Arc<Project> {
        self.background().open(&self.host, &self.root(name)).expect("the project is served").1
    }

    fn refused(&self, name: &str) -> String {
        self.background().open(&self.host, &self.root(name)).err().expect("refused").message
    }

    fn loaded(&self) -> Vec<String> {
        self.background()
            .snapshot(&self.host, std::time::Instant::now())
            .into_iter()
            .map(|p| p.root.0.file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_host_that_serves_none_refuses_every_folder_whatever_the_settings_say() {
    let f = Fixture::new();
    let root = f.root("inventory");
    f.host.mcp_background.serve_none();
    let registry = ide_host_mcp::Registry::new(f.host.clone());
    assert_eq!(registry.resolve(&root.join("parts"), None), None);
    assert_eq!(f.refused("inventory"), format!("{} is not served in the background", root.display()));
    assert!(f.loaded().is_empty());
    assert!(f.host.projects().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_that_arrives_after_the_server_was_turned_off_opens_nothing() {
    let f = Fixture::new();
    let root = f.root("inventory");
    // A request the server had accepted before it stopped still reaches the open.
    f.set("enabled", json!(false));
    f.host.apply_background_policy();
    assert_eq!(f.refused("inventory"), format!("{} is not served in the background", root.display()));
    assert!(f.loaded().is_empty());
    assert!(f.host.projects().is_empty());
    let registry = ide_host_mcp::Registry::new(f.host.clone());
    assert_eq!(registry.resolve(&root.join("parts"), None), None, "no folder is served with the server off");
    assert!(registry.tools(&root).is_err());

    f.set("enabled", json!(true));
    assert_eq!(registry.resolve(&root.join("parts"), None), Some(root.clone()));
    f.open("inventory");
    assert_eq!(f.loaded(), ["inventory"]);
    // An untrusted listed background project exposes only read-only tools.
    let tools = registry.tools(&root).unwrap();
    assert!(tools.iter().all(|tool| tool.read_only), "only the tools that read stay on offer");
}
