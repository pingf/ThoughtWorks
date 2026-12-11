//! Host gateway integration through the standard JSON-RPC dispatcher and loopback HTTP.
//! All credentials, projects and agent command overrides belong to temporary directories.

use ide_agent::{AgentEvent, AgentGatewayBinding, AgentManager, AgentStatus};
use ide_core::{IdeError, IdeResult, NullSink, error::ErrorKind};
use ide_gateway::{
    AgentRouteBinding, GatewayConfig, GatewayModel, GatewayService, GatewaySettings, ModelProtocol, ModelProvider,
    ModelRoute, RouteStrategy, RouteTarget,
};
use ide_host::{
    Host, HostConfig, Project,
    rpc::{self, Dispatcher, Invoke},
};
use ide_jsonrpc::{NoopHandler, Peer};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    net::{Ipv4Addr, SocketAddr, TcpListener as StdListener},
    path::Path,
    sync::{Arc, OnceLock},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
    time::timeout,
};

const DEADLINE: Duration = Duration::from_secs(15);
const API_KEY: &str = "sk-host-integration-only";

struct RpcHost {
    host: Arc<Host>,
    peer: Peer,
    server_peer: Arc<OnceLock<Peer>>,
    server: JoinHandle<()>,
}

impl RpcHost {
    fn new(base: &Path) -> Self {
        let host = Arc::new(Host::new(HostConfig {
            config_dir: base.join("config"),
            data_dir: base.join("data"),
            local_data_dir: base.join("local"),
            languages: Arc::new(ide_language::LanguageRegistry::load(None).unwrap()),
            syntax: Arc::default(),
            sink_for: Box::new(|_| Arc::new(NullSink)),
            owner: |w| w,
            runtime: tokio::runtime::Handle::current(),
            project_environment: false,
        }));
        let server_peer = Arc::new(OnceLock::new());
        let (client, server) = tokio::io::duplex(1 << 20);
        let (reader, writer) = tokio::io::split(server);
        let server =
            tokio::spawn(rpc::serve(host.clone(), Dispatcher::standard(), server_peer.clone(), reader, writer));
        let (reader, writer) = tokio::io::split(client);
        Self { host, peer: Peer::connect(reader, writer, Arc::new(NoopHandler)), server_peer, server }
    }

    async fn invoke(&self, window: &str, cmd: &str, args: Value) -> IdeResult<Value> {
        timeout(
            DEADLINE,
            self.peer.request::<_, Value>("invoke", Invoke { window: window.into(), cmd: cmd.into(), args }, None),
        )
        .await
        .unwrap_or_else(|_| panic!("RPC {cmd} timed out"))
        .map_err(rpc::error_from_reply)
    }

    async fn gateway(&self, cmd: &str, args: Value) -> IdeResult<Value> {
        // The RPC authorizer currently requires a trusted project for gateway commands.
        self.invoke("main", cmd, args).await
    }

    async fn save(&self, config: &GatewayConfig, secrets: Value) -> IdeResult<Value> {
        self.gateway("gateway_save", json!({"config": config, "secrets": secrets})).await
    }

    async fn snapshot(&self) -> Value {
        self.gateway("gateway_snapshot", json!({})).await.unwrap()
    }

    async fn shutdown(&self) {
        timeout(DEADLINE, self.host.shutdown()).await.expect("Host shutdown timed out");
        self.peer.kill();
    }
}

impl Drop for RpcHost {
    fn drop(&mut self) {
        self.peer.kill();
        if let Some(peer) = self.server_peer.get() {
            peer.kill();
        }
        self.server.abort();
    }
}

struct HttpMessage {
    first_line: String,
    headers: HashMap<String, String>,
    body: Value,
}

async fn read_http(stream: &mut TcpStream) -> HttpMessage {
    let mut reader = BufReader::new(stream);
    let mut first_line = String::new();
    reader.read_line(&mut first_line).await.unwrap();
    assert!(!first_line.is_empty(), "HTTP peer closed before sending headers");
    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        assert!(reader.read_line(&mut line).await.unwrap() > 0, "incomplete HTTP headers");
        if line == "\r\n" {
            break;
        }
        let (name, value) = line.trim_end().split_once(':').expect("HTTP header");
        headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
        assert!(headers.len() < 100, "too many HTTP headers");
    }
    let mut body = Vec::new();
    if headers.get("transfer-encoding").is_some_and(|v| v.eq_ignore_ascii_case("chunked")) {
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            let size = usize::from_str_radix(line.trim().split(';').next().unwrap(), 16).unwrap();
            if size == 0 {
                break;
            }
            assert!(body.len() + size <= 1 << 20, "oversized HTTP fixture body");
            let start = body.len();
            body.resize(start + size, 0);
            reader.read_exact(&mut body[start..]).await.unwrap();
            let mut crlf = [0; 2];
            reader.read_exact(&mut crlf).await.unwrap();
            assert_eq!(&crlf, b"\r\n");
        }
    } else if let Some(length) = headers.get("content-length") {
        let length: usize = length.parse().unwrap();
        assert!(length <= 1 << 20, "oversized HTTP fixture body");
        body.resize(length, 0);
        reader.read_exact(&mut body).await.unwrap();
    } else if first_line.starts_with("HTTP/") {
        reader.take((1 << 20) + 1).read_to_end(&mut body).await.unwrap();
        assert!(body.len() <= 1 << 20, "oversized HTTP fixture body");
    }
    HttpMessage {
        first_line: first_line.trim_end().to_owned(),
        headers,
        body: if body.is_empty() { Value::Null } else { serde_json::from_slice(&body).expect("HTTP JSON body") },
    }
}

async fn http(port: u16, method: &str, path: &str, token: Option<&str>, body: Value) -> (u16, Value) {
    timeout(DEADLINE, async {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await.unwrap();
        let body = if body.is_null() { String::new() } else { body.to_string() };
        let auth = token.map(|t| format!("Authorization: Bearer {t}\r\n")).unwrap_or_default();
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len(),
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let response = read_http(&mut stream).await;
        let status = response.first_line.split_whitespace().nth(1).unwrap().parse().unwrap();
        (status, response.body)
    }).await.expect("loopback HTTP request timed out")
}

struct Upstream {
    address: SocketAddr,
    received: Arc<Mutex<Vec<HttpMessage>>>,
    task: JoinHandle<()>,
}

impl Upstream {
    async fn start(replies: Vec<Value>) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        let received = Arc::new(Mutex::new(Vec::new()));
        let requests = received.clone();
        let task = tokio::spawn(async move {
            for reply in replies {
                let (mut stream, _) =
                    timeout(DEADLINE, listener.accept()).await.expect("missing upstream request").unwrap();
                let request = timeout(DEADLINE, read_http(&mut stream)).await.expect("incomplete upstream request");
                requests.lock().push(request);
                let body = reply.to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len(),
                );
                stream.write_all(response.as_bytes()).await.unwrap();
                stream.shutdown().await.unwrap();
            }
        });
        Self { address, received, task }
    }
}

impl Drop for Upstream {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn reserve_port() -> StdListener {
    StdListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap()
}

fn config(port: u16, upstream: SocketAddr, protocol: ModelProtocol) -> GatewayConfig {
    GatewayConfig {
        settings: GatewaySettings { port, timeout_seconds: 5, ..Default::default() },
        providers: vec![ModelProvider {
            id: "local".into(),
            name: "Loopback fixture".into(),
            protocol,
            base_url: format!("http://{upstream}/v1"),
            enabled: true,
            has_api_key: false,
            models: vec![GatewayModel {
                id: "upstream-model".into(),
                name: "Fixture model".into(),
                input_price: Some(2.0),
                output_price: Some(4.0),
                cache_read_price: Some(0.5),
                cache_write_price: Some(3.0),
            }],
        }],
        routes: vec![ModelRoute {
            id: "main".into(),
            name: "Main route".into(),
            enabled: true,
            strategy: RouteStrategy::Priority,
            targets: vec![RouteTarget { provider_id: "local".into(), model: "upstream-model".into(), weight: 1 }],
        }],
        ..Default::default()
    }
}

fn secret(key: &str) -> Value {
    json!([{"providerId": "local", "apiKey": key}])
}

fn saved_config(snapshot: &Value) -> GatewayConfig {
    serde_json::from_value(snapshot["config"].clone()).unwrap()
}

fn bind(config: &mut GatewayConfig, agent: &str, route: &str) {
    config.agent_bindings = vec![AgentRouteBinding { agent_id: agent.into(), route_id: route.into() }];
}

fn open_trusted(rpc: &RpcHost, root: &Path) -> Arc<Project> {
    std::fs::create_dir_all(root).unwrap();
    rpc.host.trust.decide(root, true, false).unwrap();
    let project = rpc.host.open_project("main", root).unwrap();
    assert!(project.is_trusted());
    project
}

fn open_light(rpc: &RpcHost, root: &Path, window: &str) -> Arc<Project> {
    std::fs::create_dir_all(root).unwrap();
    let file = root.join("notes.txt");
    std::fs::write(&file, "gateway integration\n").unwrap();
    rpc.host.open_light(window, &file).unwrap()
}

/// Stores a custom definition of agent `id` (as Settings › Agents would), replacing any.
fn override_agent(base: &Path, id: &str, driver: &str) {
    let command = base.join(format!("missing-{id}-executable"));
    assert!(!command.exists());
    let args: &[&str] = if driver == "codex" { &["app-server"] } else { &[] };
    let mut agent = json!({ "command": command.to_string_lossy(), "args": args });
    if driver != "acp" {
        agent["driver"] = json!(driver);
    }
    ide_store::settings::ConfigRepo::new(ide_store::app_store(&base.join("config")))
        .put_doc("agent", id, None, Some(&agent))
        .unwrap();
}

type Events = Arc<Mutex<Vec<AgentEvent>>>;

fn observe(manager: &AgentManager) -> Events {
    let events: Events = Arc::default();
    let captured = events.clone();
    manager.subscribe(Arc::new(move |event| captured.lock().push(event)));
    events
}

fn provider_events(events: &Events) -> usize {
    events.lock().iter().filter(|e| matches!(e, AgentEvent::Providers)).count()
}

fn expected_bindings(host: &Host, config: &GatewayConfig) -> HashMap<String, AgentGatewayBinding> {
    config
        .agent_bindings
        .iter()
        .map(|b| {
            (
                b.agent_id.clone(),
                AgentGatewayBinding {
                    base_url: format!("http://127.0.0.1:{}", config.settings.port),
                    token: host.gateway.token().unwrap(),
                    route_id: b.route_id.clone(),
                },
            )
        })
        .collect()
}

fn assert_bindings(manager: &AgentManager, events: &Events, host: &Host, config: &GatewayConfig) {
    let count = provider_events(events);
    // Reapplying identical bindings is silent. A different binding would emit Providers,
    // making this an observable check through the public manager API without a test getter.
    manager.set_gateway_bindings(expected_bindings(host, config)).unwrap();
    assert_eq!(provider_events(events), count, "manager did not retain the expected bindings");
}

fn new_task(provider: &str) -> Value {
    json!({"request": {
        "provider": provider, "prompt": {"text": "fixture task", "files": [], "images": []},
        "config": [], "isolation": "local", "base": null,
    }})
}

fn prompt(task: &Value) -> Value {
    json!({"task": task["id"], "prompt": {"text": "fixture follow-up", "files": [], "images": []}, "now": false})
}

async fn failed_task(events: &Events, task: &Value, after: usize) {
    timeout(DEADLINE, async {
        loop {
            if events.lock().iter().skip(after).any(|e| {
                matches!(e,
                    AgentEvent::Task { task: current } if current.id == task["id"].as_str().unwrap()
                        && current.status == AgentStatus::Failed && current.error.is_some()
                )
            }) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("missing-command agent did not finish failing");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gateway_rpc_lifecycle_forwards_locally_and_accounts_usage_without_exposing_secrets() {
    let tmp = tempfile::tempdir().unwrap();
    let rpc = RpcHost::new(tmp.path());
    open_trusted(&rpc, &tmp.path().join("project"));
    let upstream = Upstream::start(vec![
        json!({"data": [{"id": "upstream-model"}]}),
        json!({
            "id": "chat-fixture", "object": "chat.completion", "model": "upstream-model",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "local reply"}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 100, "completion_tokens": 20, "prompt_tokens_details": {"cached_tokens": 40}},
        }),
    ]).await;
    let port_guard = reserve_port();
    let port = port_guard.local_addr().unwrap().port();
    let initial = rpc.snapshot().await;
    assert_eq!(initial["config"]["revision"], 0);
    assert_eq!(initial["status"]["running"], false);
    assert_eq!(rpc.host.projects().len(), 1);
    let mut config = config(port, upstream.address, ModelProtocol::OpenAi);
    bind(&mut config, "codex", "main");
    let saved = rpc.save(&config, secret(API_KEY)).await.unwrap();
    assert_eq!(saved["config"]["revision"], 1);
    assert_eq!(saved["config"]["providers"][0]["hasApiKey"], true);
    let token = rpc.gateway("gateway_token", json!({})).await.unwrap().as_str().unwrap().to_owned();
    assert!(!token.is_empty());
    assert_ne!(token, API_KEY);
    assert_eq!(token, rpc.host.gateway.token().unwrap());
    for snapshot in [&saved, &rpc.snapshot().await] {
        let text = snapshot.to_string();
        assert!(!text.contains(API_KEY));
        assert!(!text.contains(&token));
        assert!(snapshot["config"]["providers"][0].get("apiKey").is_none());
    }
    let probe = rpc.gateway("gateway_probe", json!({"id": "local"})).await.unwrap();
    assert_eq!(probe["models"], json!(["upstream-model"]));
    assert!(probe["latencyMs"].is_u64());
    assert_eq!(rpc.gateway("gateway_usage", json!({"query": {}})).await.unwrap()["summary"]["requests"], 0);

    drop(port_guard);
    let started = rpc.gateway("gateway_start", json!({})).await.unwrap();
    assert_eq!(started["running"], true);
    assert_eq!(started["baseUrl"], format!("http://127.0.0.1:{port}"));
    assert_eq!(rpc.gateway("gateway_start", json!({})).await.unwrap(), started);
    assert!(rpc.host.gateway.snapshot().unwrap().status.running);
    assert_eq!(http(port, "GET", "/v1/models", None, Value::Null).await.0, 401);
    let (status, models) = http(port, "GET", "/v1/models", Some(&token), Value::Null).await;
    assert_eq!(status, 200);
    assert_eq!(
        models["data"].as_array().unwrap().iter().map(|m| m["id"].as_str().unwrap()).collect::<Vec<_>>(),
        vec!["main", "local/upstream-model"]
    );
    let (status, models) = http(port, "GET", "/agent/codex/v1/models", Some(&token), Value::Null).await;
    assert_eq!(status, 200);
    assert_eq!(models["data"].as_array().unwrap().len(), 1);
    assert_eq!(models["data"][0]["id"], "main");
    let (status, response) = http(
        port,
        "POST",
        "/agent/codex/v1/chat/completions",
        Some(&token),
        json!({
            "model": "client-model-is-overridden", "messages": [{"role": "user", "content": "only loopback"}],
        }),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(response["choices"][0]["message"]["content"], "local reply");
    {
        let requests = upstream.received.lock();
        assert_eq!(requests.len(), 2, "models and unauthorized calls must not reach the upstream");
        assert_eq!(requests[0].first_line, "GET /v1/models HTTP/1.1");
        assert_eq!(requests[1].first_line, "POST /v1/chat/completions HTTP/1.1");
        for request in requests.iter() {
            assert_eq!(request.headers["authorization"], format!("Bearer {API_KEY}"));
            assert!(!request.headers.values().any(|v| v.contains(&token)));
        }
        assert_eq!(requests[1].body["model"], "upstream-model");
        assert_eq!(requests[1].body["messages"][0]["content"], "only loopback");
    }
    let usage = rpc
        .gateway("gateway_usage", json!({"query": {"providerId": "local", "agentId": "codex", "limit": 10}}))
        .await
        .unwrap();
    let summary = &usage["summary"];
    assert_eq!(summary["requests"], 1);
    assert_eq!(summary["attempts"], 1);
    assert_eq!(summary["failures"], 0);
    assert_eq!(summary["inputTokens"], 100);
    assert_eq!(summary["outputTokens"], 20);
    assert_eq!(summary["cacheReadTokens"], 40);
    assert_eq!(summary["unpricedAttempts"], 0);
    assert!((summary["estimatedCost"].as_f64().unwrap() - 0.00022).abs() < 1e-12);
    assert_eq!(usage["records"].as_array().unwrap().len(), 1);
    let record = &usage["records"][0];
    for (field, expected) in [
        ("agentId", "codex"),
        ("providerId", "local"),
        ("routeId", "main"),
        ("model", "upstream-model"),
        ("requestedModel", "client-model-is-overridden"),
    ] {
        assert_eq!(record[field], expected, "{field}");
    }
    assert_eq!(record["status"], 200);
    assert_eq!(record["success"], true);
    assert_eq!(record["finalAttempt"], true);
    assert!(!usage.to_string().contains(API_KEY));
    assert!(!usage.to_string().contains(&token));
    for query in [json!({"providerId": "other"}), json!({"agentId": "claude"})] {
        let filtered = rpc.gateway("gateway_usage", json!({"query": query})).await.unwrap();
        assert_eq!(filtered["summary"]["requests"], 0);
        assert_eq!(filtered["records"], json!([]));
    }
    assert_eq!(
        rpc.gateway("gateway_usage", json!({"query": {"sinceMs": 2, "untilMs": 1}})).await.unwrap_err().kind,
        ErrorKind::InvalidInput
    );
    let stopped = rpc.gateway("gateway_stop", json!({})).await.unwrap();
    assert_eq!(stopped["running"], false);
    assert!(stopped["baseUrl"].is_null());
    assert_eq!(rpc.gateway("gateway_stop", json!({})).await.unwrap(), stopped);
    assert!(timeout(DEADLINE, TcpStream::connect((Ipv4Addr::LOCALHOST, port))).await.unwrap().is_err());
    assert_eq!(rpc.gateway("gateway_token", json!({})).await.unwrap(), token);
    assert_eq!(rpc.snapshot().await["config"], saved["config"]);
    assert_eq!(rpc.gateway("gateway_usage", json!({"query": {}})).await.unwrap(), usage);
    rpc.shutdown().await;

    let reloaded = RpcHost::new(tmp.path());
    open_trusted(&reloaded, &tmp.path().join("project"));
    assert_eq!(reloaded.snapshot().await["config"], saved["config"]);
    assert_eq!(reloaded.gateway("gateway_usage", json!({"query": {}})).await.unwrap(), usage);
    reloaded.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gateway_save_is_atomic_across_two_project_managers_and_persistence_failures() {
    let tmp = tempfile::tempdir().unwrap();
    let rpc = RpcHost::new(tmp.path());
    let port = reserve_port();
    let first = open_trusted(&rpc, &tmp.path().join("first"));
    let first_events = observe(&first.agents);
    let mut config = config(port.local_addr().unwrap().port(), port.local_addr().unwrap(), ModelProtocol::Anthropic);
    bind(&mut config, "claude", "main");
    let initial = rpc.save(&config, secret(API_KEY)).await.unwrap();
    let config = saved_config(&initial);
    assert_eq!(provider_events(&first_events), 1);
    // Managers opened after a save must inherit the current bindings on registration.
    let second = open_light(&rpc, &tmp.path().join("second"), "second");
    let second_events = observe(&second.agents);
    for (project, events) in [(&first, &first_events), (&second, &second_events)] {
        assert_bindings(&project.agents, events, &rpc.host, &config);
    }
    let manifest = rpc.host.config_dir.join("ide-gateway/current.json");
    let before_disk = std::fs::read(&manifest).unwrap();
    let mut next = config.clone();
    let mut alternate = next.routes[0].clone();
    alternate.id = "alternate".into();
    next.routes.push(alternate);
    bind(&mut next, "claude", "alternate");

    // Only the later manager reloads this override, so the earlier guard is already
    // prepared when the later manager rejects the non-native driver.
    override_agent(tmp.path(), "claude", "acp");
    second.agents.reload_providers();
    let counts = [provider_events(&first_events), provider_events(&second_events)];
    let error = rpc.save(&next, secret("rejected-secret")).await.unwrap_err();
    assert_eq!(error.kind, ErrorKind::InvalidInput);
    assert!(error.message.contains("native driver"), "{error}");
    assert_eq!([provider_events(&first_events), provider_events(&second_events)], counts);
    assert_eq!(rpc.snapshot().await, initial);
    assert_eq!(std::fs::read(&manifest).unwrap(), before_disk);
    assert_bindings(&first.agents, &first_events, &rpc.host, &config);
    override_agent(tmp.path(), "claude", "claude");
    second.agents.reload_providers();
    assert_bindings(&second.agents, &second_events, &rpc.host, &config);

    let mut unknown_route = next.clone();
    unknown_route.agent_bindings[0].route_id = "missing-route".into();
    let mut bad_protocol = next.clone();
    bad_protocol.providers[0].protocol = ModelProtocol::OpenAi;
    let mut bad_port = next.clone();
    bad_port.settings.port = 0;
    let mut stale = next.clone();
    stale.revision -= 1;
    for (candidate, updates, kind) in [
        (unknown_route, secret("rejected-secret"), ErrorKind::InvalidInput),
        (bad_protocol, json!([]), ErrorKind::InvalidInput),
        (bad_port, json!([]), ErrorKind::InvalidInput),
        (next.clone(), secret("invalid\nkey"), ErrorKind::InvalidInput),
        (stale, json!([]), ErrorKind::OutOfSync),
    ] {
        let counts = [provider_events(&first_events), provider_events(&second_events)];
        assert_eq!(rpc.save(&candidate, updates).await.unwrap_err().kind, kind);
        assert_eq!(rpc.snapshot().await, initial);
        assert_eq!(std::fs::read(&manifest).unwrap(), before_disk);
        assert_eq!([provider_events(&first_events), provider_events(&second_events)], counts);
        for (project, events) in [(&first, &first_events), (&second, &second_events)] {
            assert_bindings(&project.agents, events, &rpc.host, &config);
        }
    }
    let counts = [provider_events(&first_events), provider_events(&second_events)];
    let committed = rpc.save(&next, json!([])).await.unwrap();
    assert_eq!(committed["config"]["revision"], 2);
    assert_eq!(committed["config"]["providers"][0]["hasApiKey"], true);
    assert_eq!([provider_events(&first_events), provider_events(&second_events)], counts.map(|n| n + 1));
    let committed_config = saved_config(&committed);
    for (project, events) in [(&first, &first_events), (&second, &second_events)] {
        assert_bindings(&project.agents, events, &rpc.host, &committed_config);
    }
    let counts = [provider_events(&first_events), provider_events(&second_events)];
    let unchanged = rpc.save(&committed_config, json!([])).await.unwrap();
    assert_eq!([provider_events(&first_events), provider_events(&second_events)], counts);

    // A competing service advances disk revision without changing this Host's memory.
    // Its save failure occurs after both managers have successfully prepared guards.
    let competing = GatewayService::new(rpc.host.config_dir.clone(), rpc.host.data_dir.clone());
    let mut external_config = saved_config(&unchanged);
    external_config.routes[0].name = "Saved by another Host".into();
    let external = competing.save(external_config, vec![]).unwrap();
    let external_disk = std::fs::read(&manifest).unwrap();
    let mut rejected = saved_config(&unchanged);
    bind(&mut rejected, "claude", "main");
    assert_eq!(rpc.save(&rejected, secret("rejected-secret")).await.unwrap_err().kind, ErrorKind::OutOfSync);
    assert_eq!(rpc.snapshot().await, unchanged);
    assert_eq!(std::fs::read(&manifest).unwrap(), external_disk);
    assert_eq!([provider_events(&first_events), provider_events(&second_events)], counts);
    for (project, events) in [(&first, &first_events), (&second, &second_events)] {
        assert_bindings(&project.agents, events, &rpc.host, &committed_config);
    }
    let persisted = GatewayService::new(rpc.host.config_dir.clone(), rpc.host.data_dir.clone());
    assert_eq!(
        serde_json::to_value(persisted.snapshot().unwrap().config).unwrap(),
        serde_json::to_value(external.config).unwrap()
    );
    let manifest_value: Value = serde_json::from_slice(&external_disk).unwrap();
    let secrets: Value = serde_json::from_slice(
        &std::fs::read(
            manifest.parent().unwrap().join(manifest_value["generation"].as_str().unwrap()).join("secrets.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(secrets, json!({"local": API_KEY}));

    let weak = Arc::downgrade(&second.agents);
    rpc.host.close_project("second");
    drop(second);
    assert!(weak.upgrade().is_none(), "gateway registration must not retain closed managers");
    rpc.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stopped_gateway_rejects_bound_agent_create_prompt_and_probe_without_affecting_unbound_agents() {
    for (agent, protocol) in [("claude", ModelProtocol::Anthropic), ("codex", ModelProtocol::OpenAi)] {
        let tmp = tempfile::tempdir().unwrap();
        override_agent(tmp.path(), agent, "acp");
        override_agent(tmp.path(), "offline", "acp");
        let rpc = RpcHost::new(tmp.path());
        let project = open_trusted(&rpc, &tmp.path().join("project"));
        let events = observe(&project.agents);
        let task = rpc.invoke("main", "agent_create", new_task(agent)).await.unwrap();
        failed_task(&events, &task, 0).await;
        let offline_probe =
            rpc.invoke("main", "agent_probe", json!({"provider": "offline", "refresh": true})).await.unwrap();
        assert!(offline_probe["error"].as_str().unwrap().contains("missing-offline-executable"));

        override_agent(tmp.path(), agent, agent);
        project.agents.reload_providers();
        let port = reserve_port();
        let mut config = config(port.local_addr().unwrap().port(), port.local_addr().unwrap(), protocol);
        bind(&mut config, agent, "main");
        let saved = rpc.save(&config, json!([])).await.unwrap();
        let mut port_guard = Some(port);
        for stopped_after_start in [false, true] {
            if stopped_after_start {
                // Release only immediately before starting; no supplier connection is made.
                drop(port_guard.take());
                let status = rpc.gateway("gateway_start", json!({})).await.unwrap();
                assert_eq!(status["running"], true);
                rpc.gateway("gateway_stop", json!({})).await.unwrap();
            }
            let before = events.lock().len();
            for (cmd, args) in [
                ("agent_create", new_task(agent)),
                ("agent_prompt", prompt(&task)),
                ("agent_probe", json!({"provider": agent, "refresh": true})),
                ("agent_commands", json!({"provider": agent, "task": null})),
            ] {
                let error = rpc.invoke("main", cmd, args).await.unwrap_err();
                assert_eq!(error.kind, ErrorKind::Unavailable, "{agent} {cmd}: {error}");
                assert!(error.message.contains("Start the Model Gateway"), "{error}");
                assert!(error.message.contains("Settings > Tools > Model Gateway"), "{error}");
            }
            assert_eq!(events.lock().len(), before, "rejected operations must not create tasks or queue prompts");
            assert_eq!(
                rpc.invoke("main", "agent_probe", json!({"provider": "offline", "refresh": true})).await.unwrap(),
                offline_probe
            );
        }
        let offline = rpc.invoke("main", "agent_create", new_task("offline")).await.unwrap();
        failed_task(&events, &offline, 0).await;
        let before = events.lock().len();
        rpc.invoke("main", "agent_prompt", prompt(&offline)).await.unwrap();
        failed_task(&events, &offline, before).await;

        let mut unbound = saved_config(&saved);
        unbound.agent_bindings.clear();
        rpc.save(&unbound, json!([])).await.unwrap();
        override_agent(tmp.path(), agent, "acp");
        project.agents.reload_providers();
        let probe = rpc.invoke("main", "agent_probe", json!({"provider": agent, "refresh": true})).await.unwrap();
        assert!(probe["error"].as_str().unwrap().contains(&format!("missing-{agent}-executable")));
        let before = events.lock().len();
        rpc.invoke("main", "agent_prompt", prompt(&task)).await.unwrap();
        failed_task(&events, &task, before).await;
        rpc.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn agent_command_discovery_requires_trust_even_without_the_rpc_authorizer() {
    let tmp = tempfile::tempdir().unwrap();
    let rpc = RpcHost::new(tmp.path());
    let root = tmp.path().join("untrusted");
    std::fs::create_dir_all(&root).unwrap();
    rpc.host.trust.decide(&root, false, false).unwrap();
    let project = rpc.host.open_project("main", &root).unwrap();
    assert!(!project.is_trusted());
    let expected = rpc.host.require_trust("main").unwrap_err();
    let error = ide_host::ops::agent::agent_commands(&rpc.host, "main", "claude".into(), None).await.unwrap_err();
    assert_eq!(error.kind, expected.kind);
    assert_eq!(error.message, expected.message);
    rpc.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn corrupt_gateway_state_is_preserved_and_blocks_native_agent_launches_through_rpc() {
    let tmp = tempfile::tempdir().unwrap();
    override_agent(tmp.path(), "codex", "acp");
    override_agent(tmp.path(), "offline", "acp");
    let rpc = RpcHost::new(tmp.path());
    let root = tmp.path().join("project");
    let project = open_trusted(&rpc, &root);
    let events = observe(&project.agents);
    let task = rpc.invoke("main", "agent_create", new_task("codex")).await.unwrap();
    failed_task(&events, &task, 0).await;
    let manifest = rpc.host.config_dir.join("ide-gateway/current.json");
    rpc.shutdown().await;
    drop(project);
    drop(rpc);
    let broken = b"{\"version\":1,\"generation\":broken";
    std::fs::write(&manifest, broken).unwrap();
    override_agent(tmp.path(), "codex", "codex");
    let rpc = RpcHost::new(tmp.path());
    let project = rpc.host.open_project("main", &root).unwrap();
    assert_eq!(project.agents.task_provider(task["id"].as_str().unwrap()).unwrap(), "codex");
    let events = observe(&project.agents);
    let snapshot = rpc.snapshot().await;
    assert_eq!(snapshot["status"]["running"], false);
    assert!(snapshot["status"]["error"].as_str().unwrap().contains("file preserved"));
    for (cmd, args) in [
        ("gateway_start", json!({})),
        ("gateway_save", json!({"config": GatewayConfig::default(), "secrets": []})),
        ("gateway_probe", json!({"id": "local"})),
        ("agent_create", new_task("codex")),
        ("agent_prompt", prompt(&task)),
        ("agent_probe", json!({"provider": "codex", "refresh": true})),
        ("agent_commands", json!({"provider": "codex", "task": null})),
    ] {
        let error: IdeError = rpc.invoke("main", cmd, args).await.unwrap_err();
        assert_eq!(error.kind, ErrorKind::InvalidInput, "{cmd}: {error}");
        assert!(error.message.contains("file preserved"), "{cmd}: {error}");
    }
    assert!(events.lock().is_empty(), "corrupt configuration must fail before agent work starts");
    assert_eq!(std::fs::read(&manifest).unwrap(), broken);
    assert_eq!(rpc.snapshot().await, snapshot);
    let probe = rpc.invoke("main", "agent_probe", json!({"provider": "offline", "refresh": true})).await.unwrap();
    assert!(probe["error"].as_str().unwrap().contains("missing-offline-executable"));
    rpc.shutdown().await;
}
