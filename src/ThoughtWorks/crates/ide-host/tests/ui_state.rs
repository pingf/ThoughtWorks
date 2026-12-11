use ide_core::IdeEvent;
use ide_core::event::UiStateEntry;
use ide_host::{Host, HostConfig, ops::ui_state};
use std::path::Path;
use std::sync::{Arc, Mutex};

fn host(base: &Path, remote: bool, events: Arc<Mutex<Vec<IdeEvent>>>) -> Host {
    struct Sink(Arc<Mutex<Vec<IdeEvent>>>);
    impl ide_core::EventSink for Sink {
        fn emit(&self, event: IdeEvent) {
            self.0.lock().unwrap().push(event);
        }
    }
    Host::new(HostConfig {
        config_dir: base.join("config"),
        data_dir: base.join("data"),
        local_data_dir: base.join("cache"),
        languages: Arc::new(ide_language::LanguageRegistry::load(None).unwrap()),
        syntax: Arc::default(),
        sink_for: Box::new(move |_| Arc::new(Sink(events.clone()))),
        owner: |window| window,
        runtime: tokio::runtime::Handle::current(),
        project_environment: remote,
    })
}

fn project_entry(root: &Path, value: &str) -> UiStateEntry {
    let owner = root.to_string_lossy().replace('\\', "/");
    UiStateEntry {
        scope: format!("project:{}", ide_store::project_key(Path::new(&owner))),
        key: format!("thoughtworks.editorSession.v1:{owner}"),
        value: Some(value.into()),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_ui_state_is_scoped_and_broadcasts_only_committed_entries() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("current");
    let other = dir.path().join("other");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    let desktop = host(&dir.path().join("app"), false, events.clone());
    ui_state::write(&desktop, "welcome", vec![project_entry(&other, "private")], "desktop".into()).unwrap();
    let server = host(&dir.path().join("app"), true, events.clone());
    let project = server.open_project("remote", &root).unwrap();
    assert!(!project.is_trusted());
    let current = project_entry(&project.root, "current");
    let saved = ui_state::write(&server, "remote", vec![current.clone()], "remote-client".into()).unwrap();
    let read = ui_state::read(&server, "remote").unwrap();
    assert_eq!(read.entries, vec![current.clone()]);
    assert_eq!(read.store_id, saved.store_id);
    assert!(
        ui_state::write(&server, "remote", vec![project_entry(&other, "overwrite")], "remote-client".into()).is_err()
    );
    let mut forged = project_entry(&other, "forged");
    forged.scope = "global".into();
    assert!(ui_state::write(&server, "remote", vec![forged], "remote-client".into()).is_err());
    assert!(events.lock().unwrap().iter().any(|event| matches!(event,
        IdeEvent::UiStateChanged { store_id, entries, origin, .. }
        if store_id == &saved.store_id && entries == std::slice::from_ref(&current) && origin == "remote-client")));
    assert_eq!(ui_state::read(&desktop, "welcome").unwrap().entries.len(), 2);
}
