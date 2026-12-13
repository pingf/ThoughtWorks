use super::*;
use crate::*;
use ide_jsonrpc::{Framing, Handler, codes};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

fn binding(route: &str) -> AgentGatewayBinding {
    AgentGatewayBinding {
        base_url: "http://127.0.0.1:47821/".into(),
        token: "local-secret-\"quoted\"-\\token".into(),
        route_id: route.into(),
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn gateway_discovery_keeps_route_credentials_and_reservation_after_caller_leaves() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("project");
    std::fs::create_dir_all(&root).unwrap();
    let script = root.join("fake-claude");
    std::fs::write(
        &script,
        r#"#!/usr/bin/env python3
import json, os, pathlib, sys, time
root = pathlib.Path.cwd()
(root / 'launch.json').write_text(json.dumps({
    'args': sys.argv[1:], 'token': os.environ.get('ANTHROPIC_AUTH_TOKEN'),
    'url': os.environ.get('ANTHROPIC_BASE_URL'), 'model': os.environ.get('ANTHROPIC_MODEL'),
    'conflict': os.environ.get('ANTHROPIC_BEARER_TOKEN')}))
request = json.loads(sys.stdin.readline())
(root / 'initialized').touch()
while not (root / 'continue').exists():
    time.sleep(0.01)
print(json.dumps({'type': 'control_response', 'response': {
    'subtype': 'success', 'request_id': request['request_id'], 'response': {
        'commands': [], 'models': [{'value': 'upstream-default', 'displayName': 'Default'}]}}}), flush=True)
for line in sys.stdin:
    request = json.loads(line)
    print(json.dumps({'type': 'control_response', 'response': {
        'subtype': 'success', 'request_id': request['request_id'], 'response': {}}}), flush=True)
"#,
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mgr = manager(tmp.path(), &Arc::new(Agent::default()));
    std::fs::create_dir_all(tmp.path().join("agents")).unwrap();
    std::fs::write(
        tmp.path().join("agents/claude.toml"),
        format!(
            "driver = \"claude\"\ncommand = {:?}\n\n[env]\nANTHROPIC_BEARER_TOKEN = \"conflicting-credential\"\n",
            script.to_string_lossy()
        ),
    )
    .unwrap();
    mgr.reload_providers();
    let binding = binding("discovery-route");
    mgr.set_gateway_bindings(HashMap::from([("claude".into(), binding.clone())])).unwrap();
    let shared = mgr.shared.clone();
    let spec = shared.spec("claude").unwrap();
    let caller = tokio::spawn(async move {
        let (_, flight) = shared.paths.catalogs.request(&shared, spec, false, None);
        if let Some(mut ready) = flight {
            while !*ready.borrow_and_update() {
                if ready.changed().await.is_err() {
                    break;
                }
            }
        }
    });
    wait_until(|| root.join("initialized").exists()).await;
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    assert!(mgr.set_gateway_bindings(HashMap::new()).is_err(), "detached discovery still owns its credentials");
    let launch: Value = serde_json::from_slice(&std::fs::read(root.join("launch.json")).unwrap()).unwrap();
    assert_eq!(launch["token"], binding.token);
    assert_eq!(launch["url"], "http://127.0.0.1:47821/agent/claude");
    assert_eq!(launch["model"], binding.route_id);
    assert!(launch["conflict"].is_null());
    let args = launch["args"].as_array().unwrap();
    assert_eq!(&args[args.len() - 2..], &[json!("--model"), json!(binding.route_id)]);
    assert!(!launch["args"].to_string().contains(&binding.token));
    std::fs::write(root.join("continue"), "").unwrap();
    wait_until(|| mgr.set_gateway_bindings(HashMap::new()).is_ok()).await;
    let model = mgr.shared.known_config("claude").into_iter().find(|o| o.category.as_deref() == Some("model")).unwrap();
    assert_eq!(model.current.as_deref(), Some("discovery-route"));
    assert_eq!(model.values.len(), 1);
}

fn bindings() -> HashMap<String, AgentGatewayBinding> {
    HashMap::from([("claude".into(), binding("claude-route")), ("codex".into(), binding("codex-route"))])
}

#[test]
fn gateway_claude_overrides_all_models_and_conflicting_credentials() {
    let mut spec = provider::builtin_spec("claude").unwrap();
    spec.env = vec![
        ("ANTHROPIC_MODEL".into(), "old".into()),
        ("ANTHROPIC_AUTH_TOKEN".into(), "old-token".into()),
        ("ANTHROPIC_BEARER_TOKEN".into(), "wrong-bearer".into()),
        ("ANTHROPIC_CUSTOM_HEADERS".into(), "Authorization: wrong".into()),
        ("KEEP_ME".into(), "yes".into()),
    ];
    let original = spec.clone();
    let binding = binding("route");
    binding.apply(&mut spec);
    let env: HashMap<_, _> = spec.env.iter().cloned().collect();
    assert_eq!(env.len(), spec.env.len(), "overrides replace existing keys");
    assert_eq!(env["ANTHROPIC_BASE_URL"], "http://127.0.0.1:47821/agent/claude");
    assert_eq!(env["ANTHROPIC_AUTH_TOKEN"], binding.token);
    assert_eq!(env["ANTHROPIC_API_KEY"], binding.token);
    for key in [
        "ANTHROPIC_MODEL",
        "ANTHROPIC_DEFAULT_HAIKU_MODEL",
        "ANTHROPIC_DEFAULT_SONNET_MODEL",
        "ANTHROPIC_DEFAULT_OPUS_MODEL",
        "ANTHROPIC_SMALL_FAST_MODEL",
    ] {
        assert_eq!(env[key], "route");
    }
    for key in CLAUDE_REMOVE_ENV {
        assert!(!env.contains_key(*key));
    }
    assert_eq!(env["KEEP_ME"], "yes");
    assert_eq!(spec.args, original.args);
    assert!(!format!("{binding:?} {spec:?}").contains(&binding.token));
    assert!(!format!("{spec:?}").contains("quoted"), "debug must not leak escaped tokens either");
}

#[test]
fn gateway_codex_toml_round_trips_quotes_newlines_and_backslashes_without_secret_in_argv() {
    let mut spec = provider::builtin_spec("codex").unwrap();
    spec.args =
        vec!["--profile".into(), "my profile".into(), "app-server".into(), "--listen".into(), "stdio://".into()];
    let binding = binding("route \"quoted\" 'literal' \\path\nmodel_provider=\"injected\"\t中文");
    binding.apply(&mut spec);
    let at = spec.args.iter().position(|a| a == "app-server").unwrap();
    assert_eq!(&spec.args[..2], &["--profile", "my profile"]);
    assert_eq!(&spec.args[at..], &["app-server", "--listen", "stdio://"]);
    let mut merged = toml::Table::new();
    let (pairs, remainder) = spec.args[2..at].as_chunks::<2>();
    assert!(remainder.is_empty());
    for pair in pairs {
        assert_eq!(pair[0], "-c");
        let value: toml::Table = toml::from_str(&pair[1]).unwrap();
        merged.extend(value);
    }
    assert_eq!(merged["model"].as_str(), Some(binding.route_id.as_str()));
    assert_eq!(merged["model_provider"].as_str(), Some(CODEX_PROVIDER));
    let provider = &merged["model_providers"][CODEX_PROVIDER];
    assert_eq!(provider["name"].as_str(), Some("ThoughtWorks Gateway"));
    assert_eq!(provider["base_url"].as_str(), Some("http://127.0.0.1:47821/agent/codex/v1"));
    assert_eq!(provider["env_key"].as_str(), Some(TOKEN_ENV));
    assert_eq!(provider["wire_api"].as_str(), Some("responses"));
    assert_eq!(provider["requires_openai_auth"].as_bool(), Some(false));
    assert!(!spec.args.join(" ").contains(&binding.token));
    assert_eq!(spec.env.iter().find(|(k, _)| k == TOKEN_ENV).unwrap().1, binding.token);
}

#[derive(Default)]
struct Agent {
    peers: Mutex<Vec<Peer>>,
    specs: Mutex<Vec<provider::ProviderSpec>>,
    calls: Mutex<Vec<String>>,
    hold_initialize: std::sync::atomic::AtomicBool,
    hold_prompt: std::sync::atomic::AtomicBool,
    release: (std::sync::Mutex<bool>, std::sync::Condvar),
}

impl Handler for Agent {
    fn on_notification(&self, method: &str, _: Value) {
        self.calls.lock().push(method.into());
    }

    fn on_request(&self, method: &str, _: Value) -> Result<Value, (i64, String)> {
        self.calls.lock().push(method.into());
        if (method == "initialize" && self.hold_initialize.load(Ordering::Acquire))
            || (method == "session/prompt" && self.hold_prompt.load(Ordering::Acquire))
        {
            let (lock, wake) = &self.release;
            let ready = lock.lock().unwrap();
            let (ready, _) = wake.wait_timeout_while(ready, Duration::from_secs(5), |r| !*r).unwrap();
            assert!(*ready, "test must release the request");
        }
        match method {
            "initialize" => Ok(json!({"protocolVersion": 1, "agentCapabilities": {"loadSession": true}})),
            "session/new" => Ok(json!({"sessionId": "gateway-session"})),
            "session/load" => Ok(json!({})),
            "session/prompt" => Ok(json!({"stopReason": "end_turn"})),
            _ => Err((codes::METHOD_NOT_FOUND, method.into())),
        }
    }
}

fn manager(dir: &Path, agent: &Arc<Agent>) -> AgentManager {
    let agent = agent.clone();
    AgentManager::with_connector(
        AgentPaths {
            project_root: dir.join("project"),
            store_dir: dir.join("store"),
            worktrees_dir: dir.join("worktrees"),
            models_file: dir.join("models.json"),
            cli_dir: dir.join("agent-cli"),
            catalogs: Arc::default(),
            custom_agents_dir: Some(dir.join("agents")),
            home_dir: Some(dir.join("home")),
            env_secrets: None,
        },
        tokio::runtime::Handle::current(),
        Arc::new(move |spec, _, client, _| {
            agent.specs.lock().push(spec.clone());
            let (ours, theirs) = tokio::io::duplex(1 << 16);
            let (read, write) = tokio::io::split(theirs);
            agent.peers.lock().push(Peer::connect_framed(read, write, agent.clone(), Framing::Lines));
            let (read, write) = tokio::io::split(ours);
            Ok(Peer::connect_framed(read, write, client, Framing::Lines))
        }),
    )
}

fn tree(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn visit(root: &Path, dir: &Path, files: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                visit(root, &path, files);
            } else {
                files.insert(path.strip_prefix(root).unwrap().to_path_buf(), std::fs::read(path).unwrap());
            }
        }
    }
    let mut files = BTreeMap::new();
    visit(dir, dir, &mut files);
    files
}

async fn wait_until(mut condition: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("condition became true");
}

async fn create(mgr: &AgentManager, provider: &str) -> AgentTask {
    let task = mgr
        .create(NewAgentTask {
            instructions: None,
            project_root: None,
            provider: provider.into(),
            prompt: AgentPrompt { text: "hello".into(), ..Default::default() },
            config: vec![],
            isolation: Isolation::Local,
            base: None,
            worktree_path: None,
            mcp_overrides: BTreeMap::new(),
            skill_overrides: BTreeMap::new(),
            memory_overrides: None,
            dispatch_policy: None,
            idle: false,
            ephemeral: false,
            swarm: false,
            swarm_mode: None,
            swarm_pdca: None,
        })
        .await
        .unwrap();
    wait_until(|| !mgr.task(&task.id).unwrap().state.lock().busy).await;
    assert_eq!(mgr.task(&task.id).unwrap().state.lock().task.status, AgentStatus::Ready);
    task
}

#[tokio::test(flavor = "multi_thread")]
async fn gateway_is_runtime_only_reload_safe_and_leaves_unbound_agents_unchanged() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    for path in ["project", "home/.claude", "home/.codex", "agents"] {
        std::fs::create_dir_all(dir.join(path)).unwrap();
    }
    std::fs::write(dir.join("home/.claude/settings.json"), "{\"env\":{\"KEEP\":\"me\"}}").unwrap();
    std::fs::write(dir.join("home/.codex/config.toml"), "model = 'keep-me'\n").unwrap();
    std::fs::write(dir.join("agents/other.toml"), "command = 'other'\nargs = ['custom']\n[env]\nKEEP = 'yes'\n")
        .unwrap();
    let agent = Arc::new(Agent::default());
    let mgr = manager(dir, &agent);
    // Loading the providers imports `agents/other.toml` once; from then on nothing is written.
    assert!(dir.join("agents/legacy/other.toml").is_file());
    let before = tree(dir);
    let original = mgr.shared.providers.read().clone();
    let metadata = serde_json::to_value(mgr.providers()).unwrap();
    let parent_token = std::env::var_os(TOKEN_ENV);
    let parent_claude = std::env::var_os("ANTHROPIC_BASE_URL");
    mgr.set_gateway_bindings(bindings()).unwrap();
    mgr.reload_providers();
    assert_eq!(serde_json::to_value(mgr.providers()).unwrap(), metadata);
    assert_eq!(*mgr.shared.providers.read(), original);
    for spec in &original {
        if !matches!(spec.id.as_str(), "claude" | "codex") {
            assert_eq!(mgr.shared.spec(&spec.id).unwrap(), *spec);
        }
    }
    for id in ["claude", "codex"] {
        assert!(mgr.probe(id, false).await.unwrap().error.is_none());
        assert!(mgr.probe(id, false).await.unwrap().error.is_none());
    }
    assert_eq!(agent.specs.lock().len(), 2);
    for spec in agent.specs.lock().iter() {
        assert_eq!(spec.gateway.as_ref(), bindings().get(&spec.id));
    }
    mgr.set_gateway_bindings(HashMap::new()).unwrap();
    mgr.probe("claude", false).await.unwrap();
    assert_eq!(agent.specs.lock().len(), 3, "changing a binding invalidates its probe cache");
    for spec in &original {
        assert_eq!(mgr.shared.spec(&spec.id).unwrap(), *spec);
    }
    assert_eq!(tree(dir), before, "no external or ThoughtWorks config was written");
    assert_eq!(std::env::var_os(TOKEN_ENV), parent_token);
    assert_eq!(std::env::var_os("ANTHROPIC_BASE_URL"), parent_claude);
}

#[tokio::test(flavor = "multi_thread")]
async fn gateway_changes_reject_live_sessions_atomically_and_apply_after_restart() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir(tmp.path().join("project")).unwrap();
    let agent = Arc::new(Agent::default());
    let mgr = manager(tmp.path(), &agent);
    let initial = bindings();
    mgr.set_gateway_bindings(initial.clone()).unwrap();
    let task = create(&mgr, "codex").await;
    mgr.set_gateway_bindings(initial.clone()).unwrap();
    let mut changed = initial.clone();
    changed.get_mut("claude").unwrap().route_id = "other-claude".into();
    mgr.set_gateway_bindings(changed.clone()).unwrap();
    let live = mgr.task(&task.id).unwrap().live.lock().clone().unwrap();
    changed.get_mut("codex").unwrap().token = "rotated-secret".into();
    changed.get_mut("claude").unwrap().route_id = "must-not-apply".into();
    let err = mgr.set_gateway_bindings(changed.clone()).unwrap_err();
    assert_eq!(err.kind, ide_core::error::ErrorKind::Unavailable);
    assert!(!err.message.contains("secret"));
    assert!(!live.peer.is_closed(), "an idle connection must not be killed implicitly");
    assert_eq!(mgr.shared.spec("claude").unwrap().gateway.unwrap().route_id, "other-claude");
    assert_eq!(mgr.shared.spec("codex").unwrap().gateway.unwrap().token, initial["codex"].token);
    assert!(mgr.set_gateway_bindings(HashMap::new()).is_err(), "removal is a change too");
    mgr.shutdown();
    mgr.set_gateway_bindings(changed.clone()).unwrap();
    drop(live);
    let next_agent = Arc::new(Agent::default());
    let next = manager(tmp.path(), &next_agent);
    next.set_gateway_bindings(changed.clone()).unwrap();
    next.prompt(&task.id, AgentPrompt { text: "resume".into(), ..Default::default() }, false).await.unwrap();
    wait_until(|| !next.task(&task.id).unwrap().state.lock().busy).await;
    assert!(next_agent.calls.lock().iter().any(|c| c == "session/load"));
    assert_eq!(next_agent.specs.lock()[0].gateway.as_ref(), changed.get("codex"));
    for contents in tree(tmp.path()).values() {
        let text = String::from_utf8_lossy(contents);
        assert!(!text.contains("rotated-secret") && !text.contains("local-secret"));
    }
    next.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn gateway_changes_reject_inflight_probe_and_release_failed_starts() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(Agent::default());
    agent.hold_initialize.store(true, Ordering::Release);
    let mgr = Arc::new(manager(tmp.path(), &agent));
    mgr.set_gateway_bindings(bindings()).unwrap();
    let probe = {
        let mgr = mgr.clone();
        tokio::spawn(async move { mgr.probe("claude", true).await })
    };
    wait_until(|| agent.calls.lock().iter().any(|c| c == "initialize")).await;
    let rejected = mgr.set_gateway_bindings(HashMap::new());
    *agent.release.0.lock().unwrap() = true;
    agent.release.1.notify_all();
    assert!(rejected.is_err());
    assert!(probe.await.unwrap().unwrap().error.is_none());
    mgr.set_gateway_bindings(HashMap::new()).unwrap();

    let failed = AgentManager::with_connector(
        AgentPaths {
            project_root: tmp.path().into(),
            store_dir: tmp.path().join("store"),
            worktrees_dir: tmp.path().join("worktrees"),
            models_file: tmp.path().join("models.json"),
            cli_dir: tmp.path().join("agent-cli"),
            catalogs: Arc::default(),
            custom_agents_dir: None,
            home_dir: None,
            env_secrets: None,
        },
        tokio::runtime::Handle::current(),
        Arc::new(|_, _, _, _| Err(std::io::Error::other("could not start"))),
    );
    failed.set_gateway_bindings(bindings()).unwrap();
    assert!(failed.probe("claude", false).await.unwrap().error.is_some());
    failed.set_gateway_bindings(HashMap::new()).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn gateway_change_during_session_start_or_active_turn_never_interrupts_the_task() {
    for method in ["initialize", "session/prompt"] {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join("project")).unwrap();
        let agent = Arc::new(Agent::default());
        agent.hold_initialize.store(method == "initialize", Ordering::Release);
        agent.hold_prompt.store(method == "session/prompt", Ordering::Release);
        let mgr = manager(tmp.path(), &agent);
        mgr.set_gateway_bindings(bindings()).unwrap();
        let task = mgr
            .create(NewAgentTask {
                instructions: None,
                project_root: None,
                provider: "claude".into(),
                prompt: AgentPrompt { text: "keep running".into(), ..Default::default() },
                config: vec![],
                isolation: Isolation::Local,
                base: None,
                worktree_path: None,
                mcp_overrides: BTreeMap::new(),
                skill_overrides: BTreeMap::new(),
                memory_overrides: None,
                dispatch_policy: None,
                idle: false,
                ephemeral: false,
                swarm: false,
                swarm_mode: None,
                swarm_pdca: None,
            })
            .await
            .unwrap();
        wait_until(|| agent.calls.lock().iter().any(|c| c == method)).await;
        let mut changed = bindings();
        changed.get_mut("claude").unwrap().route_id = "different-route".into();
        let rejected = mgr.set_gateway_bindings(changed);
        *agent.release.0.lock().unwrap() = true;
        agent.release.1.notify_all();
        assert_eq!(rejected.unwrap_err().kind, ide_core::error::ErrorKind::Unavailable);
        wait_until(|| !mgr.task(&task.id).unwrap().state.lock().busy).await;
        assert_eq!(mgr.task(&task.id).unwrap().state.lock().task.status, AgentStatus::Ready);
        assert!(!agent.peers.lock()[0].is_closed());
        assert!(!agent.calls.lock().iter().any(|c| c == "session/cancel"));
        assert_eq!(mgr.shared.spec("claude").unwrap().gateway, Some(binding("claude-route")));
        mgr.shutdown();
    }
}

/// The host's synchronous prepare/save/commit sequence, without external services.
fn save_prepared(
    managers: &[&AgentManager],
    bindings: &HashMap<String, AgentGatewayBinding>,
    save: impl FnOnce() -> IdeResult<()>,
) -> IdeResult<()> {
    let prepared = managers
        .iter()
        .map(|manager| manager.prepare_gateway_bindings(bindings.clone()))
        .collect::<IdeResult<Vec<_>>>()?;
    save()?;
    let notifications: Vec<_> = prepared.into_iter().map(PreparedGatewayBindings::commit_deferred).collect();
    for notify in notifications {
        notify();
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn prepared_gateway_save_failure_drops_all_guards_without_changing_bindings_probes_or_events() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let agent_a = Arc::new(Agent::default());
    let agent_b = Arc::new(Agent::default());
    let mgr_a = manager(a.path(), &agent_a);
    let mgr_b = manager(b.path(), &agent_b);
    let managers = [&mgr_a, &mgr_b];
    let events = Arc::new(AtomicU32::new(0));
    for mgr in managers {
        mgr.set_gateway_bindings(bindings()).unwrap();
        mgr.probe("claude", false).await.unwrap();
        mgr.subscribe({
            let events = events.clone();
            Arc::new(move |event| {
                if matches!(event, AgentEvent::Providers) {
                    events.fetch_add(1, Ordering::Relaxed);
                }
            })
        });
    }
    let before = [tree(a.path()), tree(b.path())];
    let mut next = bindings();
    next.get_mut("claude").unwrap().token = "new-secret".into();
    let saved = AtomicBool::new(false);
    let result = save_prepared(&managers, &next, || {
        saved.store(true, Ordering::Relaxed);
        Err(IdeError::internal("save failed"))
    });
    assert_eq!(result.unwrap_err().message, "save failed");
    assert!(saved.load(Ordering::Relaxed), "both managers prepared successfully before save");
    assert_eq!(events.load(Ordering::Relaxed), 0);
    assert_eq!([tree(a.path()), tree(b.path())], before);
    for mgr in managers {
        assert_eq!(mgr.shared.gateway.lock().bindings, bindings());
        assert!(mgr.shared.probes.lock().contains_key("claude"));
        mgr.probe("claude", false).await.unwrap();
    }
    assert_eq!(agent_a.specs.lock().len(), 1, "dropping a prepare preserves probe caches");
    assert_eq!(agent_b.specs.lock().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn prepared_gateway_later_manager_failure_drops_earlier_guards_before_any_save() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    std::fs::create_dir(b.path().join("project")).unwrap();
    let mgr_a = manager(a.path(), &Arc::new(Agent::default()));
    let mgr_b = manager(b.path(), &Arc::new(Agent::default()));
    let managers = [&mgr_a, &mgr_b];
    for mgr in managers {
        mgr.set_gateway_bindings(bindings()).unwrap();
    }
    let task = create(&mgr_b, "codex").await;
    let live = mgr_b.task(&task.id).unwrap().live.lock().clone().unwrap();
    let events = Arc::new(AtomicU32::new(0));
    for mgr in managers {
        let events = events.clone();
        mgr.subscribe(Arc::new(move |event| {
            if matches!(event, AgentEvent::Providers) {
                events.fetch_add(1, Ordering::Relaxed);
            }
        }));
    }
    let mut next = bindings();
    next.get_mut("codex").unwrap().route_id = "new-route".into();
    let saved = AtomicBool::new(false);
    let err = save_prepared(&managers, &next, || {
        saved.store(true, Ordering::Relaxed);
        Ok(())
    })
    .unwrap_err();
    assert_eq!(err.kind, ide_core::error::ErrorKind::Unavailable);
    assert!(!saved.load(Ordering::Relaxed));
    assert!(!live.peer.is_closed());
    for mgr in managers {
        assert_eq!(mgr.shared.gateway.lock().bindings, bindings());
    }
    assert_eq!(events.load(Ordering::Relaxed), 0);
    mgr_b.archive(&task.id).unwrap();

    // Once the conflicting session closes, the same multi-manager transaction commits.
    save_prepared(&managers, &next, || {
        assert_eq!(events.load(Ordering::Relaxed), 0, "save happens before any commit");
        Ok(())
    })
    .unwrap();
    for mgr in managers {
        assert_eq!(mgr.shared.gateway.lock().bindings, next);
    }
    assert_eq!(events.load(Ordering::Relaxed), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn prepared_gateway_blocks_launch_and_driver_reload_until_commit_or_drop() {
    for commit in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let agent = Arc::new(Agent::default());
        let mgr = manager(tmp.path(), &agent);
        mgr.set_gateway_bindings(bindings()).unwrap();
        let mut next = bindings();
        next.get_mut("claude").unwrap().route_id = "prepared-route".into();
        let runtime = tokio::runtime::Handle::current();
        std::thread::scope(|scope| {
            // Declared inside the scope so even a failing assertion drops the guard
            // before the worker is joined. No synchronous guard crosses an await.
            let prepared = mgr.prepare_gateway_bindings(next.clone()).unwrap();
            assert!(mgr.shared.gateway.try_lock().is_none(), "blocks launches and binding mutations");
            assert!(mgr.shared.providers.try_write().is_none(), "keeps the validated drivers stable");
            let (started, starting) = std::sync::mpsc::channel();
            let (completed, completion) = std::sync::mpsc::channel();
            let mgr = &mgr;
            scope.spawn(move || {
                started.send(()).unwrap();
                completed.send(runtime.block_on(mgr.probe("claude", true))).unwrap();
            });
            starting.recv_timeout(Duration::from_secs(5)).unwrap();
            assert!(matches!(
                completion.recv_timeout(Duration::from_millis(50)),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            ));
            assert!(agent.specs.lock().is_empty(), "the connector cannot run while prepared");
            if commit {
                prepared.commit();
            } else {
                drop(prepared);
            }
            assert!(completion.recv_timeout(Duration::from_secs(5)).unwrap().unwrap().error.is_none());
        });
        let expected = if commit { next } else { bindings() };
        assert_eq!(agent.specs.lock()[0].gateway.as_ref(), expected.get("claude"));
        assert_eq!(mgr.shared.gateway.lock().bindings, expected);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn prepared_gateway_commit_releases_locks_before_emitting_and_only_invalidates_changed_probes() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = Arc::new(manager(tmp.path(), &Arc::new(Agent::default())));
    mgr.set_gateway_bindings(bindings()).unwrap();
    for id in ["claude", "codex"] {
        mgr.probe(id, false).await.unwrap();
    }
    let mut next = bindings();
    next.get_mut("claude").unwrap().route_id = "committed-route".into();
    let events = Arc::new(AtomicU32::new(0));
    mgr.subscribe({
        let mgr = Arc::downgrade(&mgr);
        let events = events.clone();
        let next = next.clone();
        Arc::new(move |event| {
            if matches!(event, AgentEvent::Providers) {
                let mgr = mgr.upgrade().unwrap();
                assert_eq!(mgr.shared.gateway.try_lock().expect("gateway unlocked before emit").bindings, next);
                assert!(mgr.shared.providers.try_write().is_some(), "providers unlocked before emit");
                let probes = mgr.shared.probes.try_lock().expect("probes unlocked before emit");
                assert!(!probes.contains_key("claude"));
                assert!(probes.contains_key("codex"));
                events.fetch_add(1, Ordering::Relaxed);
            }
        })
    });
    let prepared = mgr.prepare_gateway_bindings(next.clone()).unwrap();
    assert_eq!(events.load(Ordering::Relaxed), 0);
    assert!(mgr.shared.probes.lock().contains_key("claude"), "prepare does not invalidate probes");
    prepared.commit();
    assert_eq!(events.load(Ordering::Relaxed), 1);
    mgr.set_gateway_bindings(next).unwrap();
    assert_eq!(events.load(Ordering::Relaxed), 1, "an unchanged commit emits nothing");
}

#[tokio::test(flavor = "multi_thread")]
async fn prepared_gateway_deferred_notifications_allow_reentry_after_all_commits_and_host_unlock() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let managers = [
        Arc::new(manager(a.path(), &Arc::new(Agent::default()))),
        Arc::new(manager(b.path(), &Arc::new(Agent::default()))),
    ];
    for mgr in &managers {
        mgr.set_gateway_bindings(bindings()).unwrap();
        for id in ["claude", "codex"] {
            mgr.probe(id, false).await.unwrap();
        }
    }
    let gateway_control = Arc::new(Mutex::new(()));
    let events = Arc::new(AtomicU32::new(0));
    let mut next = bindings();
    next.get_mut("claude").unwrap().route_id = "deferred-route".into();
    for mgr in &managers {
        let managers = managers.each_ref().map(Arc::downgrade);
        let gateway_control = gateway_control.clone();
        let events = events.clone();
        let next = next.clone();
        mgr.subscribe(Arc::new(move |event| {
            if matches!(event, AgentEvent::Providers) {
                // Bounded lock attempts turn a regression into a test failure, not a hang.
                let _host = gateway_control.try_lock_for(Duration::from_secs(1)).expect("host unlocked before emit");
                for mgr in &managers {
                    let mgr = mgr.upgrade().unwrap();
                    assert_eq!(
                        mgr.shared.gateway.try_lock_for(Duration::from_secs(1)).expect("gateway unlocked").bindings,
                        next,
                        "every manager must be committed before the first notification",
                    );
                    assert!(mgr.shared.providers.try_write_for(Duration::from_secs(1)).is_some());
                    {
                        let probes = mgr.shared.probes.try_lock_for(Duration::from_secs(1)).expect("probes unlocked");
                        assert!(!probes.contains_key("claude"));
                        assert!(probes.contains_key("codex"));
                    }
                    // A real synchronous callback can re-enter the public manager API.
                    mgr.set_gateway_bindings(next.clone()).unwrap();
                }
                events.fetch_add(1, Ordering::Relaxed);
            }
        }));
    }
    let host = gateway_control.lock();
    let prepared =
        managers.iter().map(|mgr| mgr.prepare_gateway_bindings(next.clone())).collect::<IdeResult<Vec<_>>>().unwrap();
    let mut notifications = Vec::new();
    for guard in prepared {
        notifications.push(guard.commit_deferred());
        assert_eq!(events.load(Ordering::Relaxed), 0, "commit_deferred never invokes the subscriber");
    }
    for mgr in &managers {
        assert_eq!(mgr.shared.gateway.try_lock().expect("commit released the lock").bindings, next);
        assert!(!mgr.shared.probes.lock().contains_key("claude"), "cache invalidation is not deferred");
    }
    drop(host);
    for notify in notifications {
        notify();
    }
    assert_eq!(events.load(Ordering::Relaxed), 2);
}

#[tokio::test]
async fn prepared_gateway_dropping_notification_keeps_commit_and_unchanged_commit_is_silent() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager(tmp.path(), &Arc::new(Agent::default()));
    let events = Arc::new(AtomicU32::new(0));
    mgr.subscribe({
        let events = events.clone();
        Arc::new(move |event| {
            if matches!(event, AgentEvent::Providers) {
                events.fetch_add(1, Ordering::Relaxed);
            }
        })
    });
    let notify = mgr.prepare_gateway_bindings(bindings()).unwrap().commit_deferred();
    assert_eq!(events.load(Ordering::Relaxed), 0);
    drop(notify);
    assert_eq!(mgr.shared.gateway.lock().bindings, bindings(), "dropping a notification does not undo the commit");
    assert_eq!(events.load(Ordering::Relaxed), 0);
    mgr.prepare_gateway_bindings(bindings()).unwrap().commit_deferred()();
    assert_eq!(events.load(Ordering::Relaxed), 0, "unchanged bindings produce a no-op notification");
    let notify = mgr.prepare_gateway_bindings(HashMap::new()).unwrap().commit_deferred();
    assert!(mgr.shared.gateway.lock().bindings.is_empty());
    assert_eq!(events.load(Ordering::Relaxed), 0);
    notify();
    assert_eq!(events.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn gateway_rejects_invalid_bindings_and_incompatible_reloads_without_leaking_tokens() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager(tmp.path(), &Arc::new(Agent::default()));
    for id in ["claude-acp", "codex-acp", "other"] {
        assert!(mgr.set_gateway_bindings(HashMap::from([(id.into(), binding("route"))])).is_err());
    }
    for binding in [
        AgentGatewayBinding { base_url: "http://secret@localhost".into(), ..binding("route") },
        AgentGatewayBinding { token: "bad-secret\nheader".into(), ..binding("route") },
        binding(""),
    ] {
        let err = mgr.set_gateway_bindings(HashMap::from([("claude".into(), binding)])).unwrap_err();
        assert!(!format!("{err:?}").contains("secret"));
    }
    mgr.set_gateway_bindings(bindings()).unwrap();
    std::fs::create_dir(tmp.path().join("agents")).unwrap();
    std::fs::write(tmp.path().join("agents/claude.toml"), "command = 'acp-replacement'\n").unwrap();
    mgr.reload_providers();
    assert!(mgr.shared.spec("claude").is_none(), "do not route credentials to an ACP replacement");
    assert!(mgr.set_gateway_bindings(bindings()).is_err());
    mgr.set_gateway_bindings(HashMap::new()).unwrap();
    assert_eq!(mgr.shared.spec("claude").unwrap().driver, provider::Driver::Acp);
}

#[tokio::test(flavor = "multi_thread")]
async fn gateway_bound_thought_agent_refresh_models_persists_catalog() {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let body = serde_json::json!({
                "data": [
                    { "id": "Kiro55", "name": "Kiro55", "owned_by": "Gateway Route (bound)" },
                    { "id": "prov-1/claude-opus-4-6", "name": "claude-opus-4-6", "owned_by": "Provider 1" }
                ]
            })
            .to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });

    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager(tmp.path(), &Arc::new(Agent::default()));
    mgr.set_gateway_bindings(HashMap::from([(
        "thought-agent".into(),
        AgentGatewayBinding {
            base_url: format!("http://{addr}"),
            token: "gw-test-token".into(),
            route_id: "Kiro55".into(),
        },
    )]))
    .unwrap();

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    mgr.subscribe(Arc::new(move |event| {
        if let AgentEvent::ModelCatalog { catalog } = event
            && catalog.provider == "thought-agent"
            && !catalog.refreshing
        {
            let _ = tx.send(catalog);
        }
    }));

    let initial = mgr.refresh_models("thought-agent", true, None).unwrap();
    assert!(initial.refreshing);
    let completed = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("refresh timed out")
        .expect("channel closed");
    let model = completed
        .config
        .iter()
        .find(|o| o.category.as_deref() == Some("model"))
        .expect("discovered models must not be discarded when bound to gateway");
    assert_eq!(model.current.as_deref(), Some("Kiro55"));
    let ids: Vec<&str> = model.values.iter().map(|v| v.value.as_str()).collect();
    assert_eq!(ids, vec!["Kiro55", "prov-1/claude-opus-4-6"]);
    assert!(completed.refreshed_at_ms.is_some());
    let _ = server.join();
}
