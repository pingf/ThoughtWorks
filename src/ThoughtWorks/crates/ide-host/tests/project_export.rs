use ide_core::NullSink;
use ide_host::{Host, HostConfig, ops};
use ide_workspace::settings::SettingsScope;
use std::sync::Arc;

fn host(base: &std::path::Path) -> Arc<Host> {
    Arc::new(Host::new(HostConfig {
        config_dir: base.join("config"),
        data_dir: base.join("data"),
        local_data_dir: base.join("data"),
        languages: Arc::new(ide_language::LanguageRegistry::load(None).unwrap()),
        syntax: Arc::default(),
        sink_for: Box::new(|_| Arc::new(NullSink)),
        owner: |w| w,
        runtime: tokio::runtime::Handle::current(),
        project_environment: false,
    }))
}

fn run_config(id: &str, local: bool) -> ide_run::RunConfig {
    let mut c: ide_run::RunConfig = serde_json::from_value(serde_json::json!({
        "id": id, "name": id, "kind": "shell", "command": "make", "args": [], "env": {},
        "detected": false, "isTest": false, "allowParallel": false,
    }))
    .unwrap();
    c.extras.local = local;
    c
}

/// A teammate's machine exports, this one imports: settings, shared run configurations and
/// project data sources arrive; workspace-only configurations, secrets and plugin sources stay.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn project_configuration_round_trips_between_machines_without_secrets() {
    ide_ssh::secrets::testing::use_memory_store();
    let tmp = tempfile::tempdir().unwrap();
    let (a_root, b_root) = (tmp.path().join("a"), tmp.path().join("b"));
    for root in [&a_root, &b_root] {
        std::fs::create_dir_all(root).unwrap();
    }
    let (a_root, b_root) = (dunce::canonicalize(&a_root).unwrap(), dunce::canonicalize(&b_root).unwrap());
    let a = host(&tmp.path().join("machine-a"));
    a.trust.decide(&a_root, true, false).unwrap();
    a.open_project("main", &a_root).unwrap();
    let project = a.project("main").unwrap();
    project.settings.set(SettingsScope::Project, "editor.tabSize", serde_json::json!(3)).unwrap();
    ide_run::save_user_configs(&a_root, &[run_config("user:build", false), run_config("user:mine", true)]).unwrap();
    let url = format!("postgres://me:{}@db:5432/app", "s3cret");
    let source = ide_db::DataSource {
        id: "db".into(),
        name: "App DB".into(),
        driver: ide_db::DbDriver::Postgres,
        url_only: true,
        url,
        save_password: true,
        ..Default::default()
    };
    project.db.save_sources(vec![source]).await.unwrap();
    project.db.set_password("db", Some("keychain-only".into()), true).await.unwrap();

    let file = ops::project_export::export(&a, "main").unwrap();
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(!text.contains("s3cret") && !text.contains("keychain-only") && !text.contains("user:mine"), "{text}");
    assert!(!ops::project_export::status(&a, "main").unwrap().unwrap().changed);

    // The file is committed and checked out on machine B.
    std::fs::create_dir_all(b_root.join(".thoughtworks")).unwrap();
    std::fs::copy(&file, b_root.join(".thoughtworks/project.export.json")).unwrap();
    let b = host(&tmp.path().join("machine-b"));
    b.trust.decide(&b_root, true, false).unwrap();
    b.open_project("main", &b_root).unwrap();
    assert!(ops::project_export::status(&b, "main").unwrap().unwrap().changed, "a new file is offered");
    let settings = ops::project_export::import(&b, "main").await.unwrap();
    assert_eq!(settings.editor.tab_size, 3);
    let ids: Vec<String> = ide_run::load_user_configs(&b_root).unwrap().into_iter().map(|c| c.id).collect();
    assert_eq!(ids, ["user:build"]);
    let imported = b.project("main").unwrap().db.sources().unwrap();
    assert_eq!(imported.len(), 1);
    assert_eq!(imported[0].url, "postgres://me@db:5432/app");
    assert!(
        !ops::project_export::status(&b, "main").unwrap().unwrap().changed,
        "imported content is not offered again"
    );

    // A teammate changes the file: offered again until dismissed.
    std::fs::write(b_root.join(".thoughtworks/project.export.json"), text.replace("\"tabSize\": 3", "\"tabSize\": 5"))
        .unwrap();
    assert!(ops::project_export::status(&b, "main").unwrap().unwrap().changed);
    ops::project_export::dismiss(&b, "main").unwrap();
    assert!(!ops::project_export::status(&b, "main").unwrap().unwrap().changed);
    assert_eq!(b.project("main").unwrap().settings.effective().editor.tab_size, 3, "dismissing changes nothing");

    // An invalid file changes nothing.
    std::fs::write(
        b_root.join(".thoughtworks/project.export.json"),
        r#"{"format":"thoughtworks-project","version":1,"settings":{"editor":{"tabSize":"wide"}}}"#,
    )
    .unwrap();
    assert!(ops::project_export::import(&b, "main").await.is_err());
    assert_eq!(b.project("main").unwrap().settings.effective().editor.tab_size, 3);
    assert_eq!(b.project("main").unwrap().db.sources().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn project_export_masks_mcp_and_run_secrets_and_rejects_placeholders_before_writes() {
    ide_ssh::secrets::testing::use_memory_store();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("project");
    std::fs::create_dir(&root).unwrap();
    let root = dunce::canonicalize(root).unwrap();
    let host = host(&tmp.path().join("machine"));
    host.trust.decide(&root, true, false).unwrap();
    host.open_project("main", &root).unwrap();
    let project = host.project("main").unwrap();
    project
        .settings
        .set(
            SettingsScope::Project,
            "agents.mcpServers",
            serde_json::json!({
                "demo": {"command": "demo", "env": {"API_TOKEN": "project-mcp-token"},
                    "headers": {"Authorization": "project-mcp-header"}}
            }),
        )
        .unwrap();
    let mut run = run_config("user:build", false);
    run.env.insert("BUILD_SECRET".into(), "project-run-secret".into());
    ide_run::save_user_configs(&root, &[run]).unwrap();
    let before_settings = project.settings.layer_tree(SettingsScope::Project).unwrap();
    let before_run = ide_run::shared_configs_doc(&root).unwrap();
    let file = ops::project_export::export(&host, "main").unwrap();
    let text = std::fs::read_to_string(file).unwrap();
    for secret in ["project-mcp-token", "project-mcp-header", "project-run-secret", "keychain:"] {
        assert!(!text.contains(secret), "export contains {secret}");
    }
    assert!(text.contains(ide_ssh::secrets::SECRET_PLACEHOLDER));
    assert!(ops::project_export::import(&host, "main").await.is_err());
    assert_eq!(project.settings.layer_tree(SettingsScope::Project).unwrap(), before_settings);
    assert_eq!(ide_run::shared_configs_doc(&root).unwrap(), before_run);
}
