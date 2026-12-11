//! Database migration, interrupted streams, and persistence batching.

use super::*;

fn manager(root: &Path) -> AgentManager {
    AgentManager::with_connector(
        AgentPaths {
            project_root: root.to_owned(),
            store_dir: root.join("agents/project"),
            worktrees_dir: root.join("worktrees"),
            models_file: root.join("agents/models.json"),
            cli_dir: root.join("agent-cli"),
            catalogs: Arc::default(),
            custom_agents_dir: None,
            home_dir: Some(root.to_owned()),
            env_secrets: None,
        },
        tokio::runtime::Handle::current(),
        Arc::new(|_, _, _, _| Err(std::io::Error::other("persistence tests never start an agent"))),
    )
}

fn legacy(root: &Path, id: &str, status: &str) -> Value {
    json!({
        "task": {
            "id": id, "title": "saved task", "provider": "claude", "status": status,
            "isolation": "local", "cwd": root.to_string_lossy(),
            "createdMs": 1000.25, "updatedMs": 2000.5
        },
        "sessionId": "main-session",
        "entries": [{"type": "user", "text": "old prompt", "sentMs": 1000.25},
            {"type": "agent", "text": "partial response"}],
        "subagents": [{"id": "child", "parent": null, "entries": [{"type": "thought", "text": "child thought"}]},
            {"id": "nested", "parent": "child", "entries": []}],
        "pendingRollback": 2,
        "titleRenamed": true
    })
}

fn insert_task(manager: &AgentManager, id: &str) -> Arc<Task> {
    let mut file: TaskFile =
        serde_json::from_value(upgrade(legacy(&manager.shared.paths.project_root, id, "running"))).unwrap();
    file.entries.clear();
    file.subagents.clear();
    let task = Task::restore(file, manager.shared.clone());
    manager.tasks.write().insert(id.to_owned(), task.clone());
    task.persist();
    task
}

#[tokio::test(flavor = "multi_thread")]
async fn legacy_files_import_independently_and_restore_interrupted_status() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("agents/project");
    std::fs::create_dir_all(&dir).unwrap();
    for (id, status) in [("one", "running"), ("two", "needsInput"), ("three", "starting"), ("four", "archived")] {
        std::fs::write(dir.join(format!("{id}.json")), serde_json::to_vec(&legacy(root.path(), id, status)).unwrap())
            .unwrap();
    }
    std::fs::write(dir.join("broken.json"), b"{broken").unwrap();
    let manager = manager(root.path());
    assert_eq!(manager.shared.sessions.list().unwrap().len(), 4);
    for id in ["one", "two", "three"] {
        assert_eq!(manager.task(id).unwrap().state.lock().task.status, AgentStatus::Ready);
        assert!(!dir.join(format!("{id}.json")).exists());
        assert!(dir.join(format!("legacy/{id}.json")).exists());
    }
    let one = manager.task("one").unwrap();
    let state = one.state.lock();
    assert_eq!(state.task.created_ms, 1000.25);
    assert_eq!(state.task.updated_ms, 2000.5);
    assert_eq!(state.session_id.as_deref(), Some("main-session"));
    assert_eq!(state.pending_rollback, 2);
    assert!(state.title_renamed);
    let children = state.history.conversation.saved_subagents();
    assert_eq!(children[0].id, "child");
    assert_eq!(children[1].parent.as_deref(), Some("child"));
    assert_eq!(children[0].entries, [AgentEntry::Thought { text: "child thought".into(), started_ms: None }]);
    drop(state);
    assert_eq!(manager.task("four").unwrap().state.lock().task.status, AgentStatus::Archived);
    assert!(dir.join("broken.json").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn in_memory_import_keeps_the_source_for_a_persistent_retry() {
    let root = tempfile::tempdir().unwrap();
    let mut manager = manager(root.path());
    manager.shared.paths.catalogs.clear_subscribers();
    Arc::get_mut(&mut manager.shared).unwrap().sessions = ide_store::sessions::SessionsRepo::new(
        ide_store::Store::memory(ide_store::sessions::MIGRATIONS, false).unwrap(),
        "project".into(),
    );
    let path = manager.shared.paths.store_dir.join("one.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, serde_json::to_vec(&legacy(root.path(), "one", "ready")).unwrap()).unwrap();
    import_task_files(&manager.shared);
    assert!(path.exists());
    assert_eq!(manager.shared.sessions.list().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn streaming_commits_on_message_bound_without_shutdown() {
    let root = tempfile::tempdir().unwrap();
    let manager = manager(root.path());
    let task = insert_task(&manager, "stream");
    for index in 0..PERSIST_MESSAGES - 1 {
        task.push_entry(AgentEntry::Agent { text: format!("message {index}") });
    }
    assert_eq!(task.persist_pending.load(Ordering::Acquire), PERSIST_MESSAGES - 1);
    assert!(manager.shared.sessions.list().unwrap()[0].entries.is_empty());
    task.push_entry(AgentEntry::Agent { text: "last message".into() });
    // Message bound flushes immediately on a background worker (well before `PERSIST_DELAY`).
    tokio::time::timeout(Duration::from_millis(400), async {
        while task.persist_pending.load(Ordering::Acquire) > 0
            || manager.shared.sessions.list().unwrap()[0].entries.len() < PERSIST_MESSAGES as usize
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(task.persist_pending.load(Ordering::Acquire), 0);
    assert_eq!(manager.shared.sessions.list().unwrap()[0].entries.len(), PERSIST_MESSAGES as usize);
    let restored = self::manager(root.path());
    assert_eq!(restored.task("stream").unwrap().state.lock().task.status, AgentStatus::Ready);
    assert_eq!(restored.entries("stream", None).unwrap().len(), PERSIST_MESSAGES as usize);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_quiet_partial_stream_commits_on_timer_and_shutdown_flushes_the_tail() {
    let root = tempfile::tempdir().unwrap();
    let manager = manager(root.path());
    let task = insert_task(&manager, "stream");
    task.push_entry(AgentEntry::Agent { text: "partial".into() });
    assert_eq!(PERSIST_DELAY, Duration::from_millis(500));
    tokio::time::timeout(Duration::from_secs(2), async {
        while task.persist_pending.load(Ordering::Acquire) > 0
            || manager.shared.sessions.list().unwrap()[0].entries.is_empty()
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    task.push_entry(AgentEntry::Thought { text: "unsaved tail".into(), started_ms: None });
    manager.shutdown();
    let saved = manager.shared.sessions.list().unwrap().pop().unwrap().into_document().unwrap();
    assert_eq!(saved["entries"][1]["text"], "unsaved tail");
}

#[tokio::test(flavor = "multi_thread")]
async fn deleting_with_a_pending_batch_cannot_resurrect_the_task() {
    let root = tempfile::tempdir().unwrap();
    let manager = manager(root.path());
    let id = "0123456789abcdef0123456789abcdef";
    let task = insert_task(&manager, id);
    task.push_entry(AgentEntry::Agent { text: "pending".into() });
    manager.delete(id, false, false).await.unwrap();
    task.persist(); // The same operation a pending timer will perform.
    assert!(manager.shared.sessions.list().unwrap().is_empty());
}
