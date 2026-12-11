//! Both user and project MCP credentials are immutable keychain references in DuckDB.
//! Legacy TOML is sanitized and archived after import; revisions never hold plaintext.

use crate::common;

use ide_agent::{McpKeyValue, McpScope, McpServer, McpServerInput};
use ide_core::settings::McpTransport;
use ide_host::Host;
use ide_ssh::secrets::testing::{files_containing, use_memory_store};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const VALUE: &str = "mcp-value-0f3c9a";

fn host(dir: &Path) -> Arc<Host> {
    Arc::new(Host::new(common::host_config(dir)))
}

fn project(tmp: &tempfile::TempDir) -> PathBuf {
    let root = dunce::canonicalize(tmp.path()).unwrap().join("project");
    std::fs::create_dir_all(root.join(".thoughtworks")).unwrap();
    root
}

fn open(host: &Host, root: &Path) {
    host.trust.decide(root, true, false).unwrap();
    host.open_project("main", root).unwrap();
}

fn header(servers: &[McpServer], id: &str) -> String {
    let server = servers.iter().find(|s| s.id == id).unwrap_or_else(|| panic!("{id} in {servers:?}"));
    let value = server.headers.iter().find(|h| h.name == "Authorization").map(|h| h.value.as_str()).unwrap_or_default();
    resolved(value)
}

fn resolved(value: &str) -> String {
    match ide_ssh::secrets::SecretRef::parse(value) {
        Some(reference) => ide_ssh::secrets::SecretReferences::new("test").resolve(&reference).unwrap(),
        None => value.to_owned(),
    }
}

fn input(name: &str, scope: McpScope) -> McpServerInput {
    McpServerInput {
        id: None,
        name: name.into(),
        scope,
        transport: McpTransport::Http,
        enabled: true,
        command: None,
        args: vec![],
        env: vec![],
        url: Some("https://mcp.example/v1".into()),
        headers: vec![McpKeyValue { name: "Authorization".into(), value: format!("Bearer {VALUE}") }],
        agents: vec![],
        registry_name: None,
        registry_url: None,
    }
}

const SERVER_WITH_VALUE: &str = r#"
[agents.mcpServers.remote]
transport = "http"
enabled = true
url = "https://mcp.example/v1"
headers = { Authorization = "Bearer mcp-value-0f3c9a" }
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn user_server_values_stay_out_of_the_user_settings() {
    use_memory_store();
    let tmp = tempfile::tempdir().unwrap();
    let root = project(&tmp);
    let host = host(tmp.path());
    open(&host, &root);
    for (name, scope) in [("user-server", McpScope::User), ("repo-server", McpScope::Workspace)] {
        ide_host::ops::agent::agent_mcp_save(&host, "main", input(name, scope)).unwrap();
    }
    host.close_project("main");

    assert_eq!(files_containing(tmp.path(), VALUE), Vec::<PathBuf>::new());

    let host = self::host(tmp.path());
    open(&host, &root);
    let servers = ide_host::ops::agent::agent_mcp_list(&host, "main").unwrap();
    assert_eq!(header(&servers, "user::user-server"), format!("Bearer {VALUE}"));
    assert_eq!(header(&servers, "workspace::repo-server"), format!("Bearer {VALUE}"));
    host.close_project("main");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn values_in_user_settings_move_to_the_credential_store() {
    use_memory_store();
    let tmp = tempfile::tempdir().unwrap();
    let root = project(&tmp);
    std::fs::create_dir_all(tmp.path().join("config")).unwrap();
    let saved = SERVER_WITH_VALUE.replace("Authorization =", "X-Saved = \"\", Authorization =");
    std::fs::write(tmp.path().join("config/settings.toml"), saved).unwrap();
    ide_host::agent_secrets::AgentSecrets::new(&tmp.path().join("data"))
        .set("mcp/user/remote/header/X-Saved", "saved-earlier")
        .unwrap();
    let host = host(tmp.path());
    assert_eq!(files_containing(tmp.path(), VALUE), Vec::<PathBuf>::new());
    open(&host, &root);
    let servers = ide_host::ops::agent::agent_mcp_list(&host, "main").unwrap();
    assert_eq!(header(&servers, "user::remote"), format!("Bearer {VALUE}"));
    let remote = servers.iter().find(|s| s.id == "user::remote").unwrap();
    assert!(remote.headers.iter().any(|h| h.name == "X-Saved" && resolved(&h.value) == "saved-earlier"), "{remote:?}");
    host.close_project("main");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn project_values_are_imported_as_immutable_references() {
    use_memory_store();
    let tmp = tempfile::tempdir().unwrap();
    let root = project(&tmp);
    let file = root.join(".thoughtworks/settings.toml");
    std::fs::write(&file, SERVER_WITH_VALUE).unwrap();
    let host = host(tmp.path());
    open(&host, &root);
    let servers = ide_host::ops::agent::agent_mcp_list(&host, "main").unwrap();
    assert_eq!(header(&servers, "workspace::remote"), format!("Bearer {VALUE}"));
    assert!(!file.exists());
    let archived = root.join(".thoughtworks/legacy/settings.toml");
    assert!(!std::fs::read_to_string(&archived).unwrap().contains(VALUE));

    // Saving retains the credential reference without restoring a plaintext shared file.
    let servers =
        ide_host::ops::agent::agent_mcp_set_enabled(&host, "main", "workspace::remote".into(), false).unwrap();
    assert_eq!(header(&servers, "workspace::remote"), format!("Bearer {VALUE}"));
    assert!(!file.exists());
    assert_eq!(files_containing(tmp.path(), VALUE), Vec::<PathBuf>::new());
    host.close_project("main");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn saved_mcp_revisions_restore_the_original_credential() {
    use ide_workspace::settings::SettingsScope;
    use_memory_store();
    let tmp = tempfile::tempdir().unwrap();
    let root = project(&tmp);
    let host = host(tmp.path());
    open(&host, &root);
    ide_host::ops::agent::agent_mcp_save(&host, "main", input("remote", McpScope::User)).unwrap();
    let mut changed = input("remote", McpScope::User);
    changed.id = Some("user::remote".into());
    changed.headers[0].value = "replacement credential".into();
    ide_host::ops::agent::agent_mcp_save(&host, "main", changed).unwrap();
    let revisions = host.global_settings.revisions(SettingsScope::Global, 1).unwrap();
    host.global_settings.undo(SettingsScope::Global, revisions[0].rev).unwrap();
    let servers = ide_host::ops::agent::agent_mcp_list(&host, "main").unwrap();
    assert_eq!(header(&servers, "user::remote"), format!("Bearer {VALUE}"));
    assert!(files_containing(tmp.path(), VALUE).is_empty());
    assert!(files_containing(tmp.path(), "replacement credential").is_empty());
    host.close_project("main");
}
