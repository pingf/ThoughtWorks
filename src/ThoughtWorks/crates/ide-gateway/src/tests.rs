use crate::*;
use bytes::Bytes;
use futures::stream;
use parking_lot::Mutex;
use reqwest::{Client, header::HeaderMap};
use salvo::{
    Depot, FlowCtrl, Handler, Request, Response, Router, Server,
    conn::{Listener, TcpListener},
    http::StatusCode,
};
use serde_json::{Value, json};
use std::{collections::VecDeque, io, sync::Arc, time::Duration};
use tempfile::TempDir;
use tokio::task::JoinHandle;

fn temp() -> TempDir {
    ide_ssh::secrets::testing::use_memory_store();
    tempfile::Builder::new().prefix("gateway-test-").tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap()
}

struct FailingCredentialVault {
    inner: Arc<dyn ide_ssh::secrets::Vault>,
    reject_all: std::sync::atomic::AtomicBool,
}

impl ide_ssh::secrets::Vault for FailingCredentialVault {
    fn available(&self) -> bool {
        !self.reject_all.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn get(&self, service: &str, key: &str) -> ide_ssh::secrets::StoreResult<String> {
        if self.reject_all.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(ide_ssh::secrets::StoreError::NoDefaultStore);
        }
        self.inner.get(service, key)
    }
    fn set(&self, service: &str, key: &str, secret: &str) -> ide_ssh::secrets::StoreResult<()> {
        if self.reject_all.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(ide_ssh::secrets::StoreError::NoDefaultStore);
        }
        self.inner.set(service, key, secret)
    }
    fn delete(&self, service: &str, key: &str) -> ide_ssh::secrets::StoreResult<()> {
        if self.reject_all.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(ide_ssh::secrets::StoreError::NoDefaultStore);
        }
        self.inner.delete(service, key)
    }
}

#[test]
fn gateway_saves_and_reloads_secrets_locally_without_os_keychain() {
    let dir = temp();
    let vault = Arc::new(FailingCredentialVault {
        inner: ide_ssh::secrets::testing::memory_vault(),
        reject_all: std::sync::atomic::AtomicBool::new(true),
    });
    let storage = config::Storage::with_vault(dir.path().to_owned(), vault);
    let mut cfg = config(vec![provider("p", "https://example.com", ModelProtocol::OpenAi)]);
    cfg.revision = 1;
    storage
        .save(&cfg, &std::collections::BTreeMap::from([("p".into(), "local-gateway-secret".into())]), 0)
        .unwrap();
    let (loaded, secrets) = storage.load().unwrap();
    assert_eq!(loaded.revision, 1);
    assert!(loaded.providers[0].has_api_key);
    assert_eq!(secrets["p"], "local-gateway-secret");

    cfg.revision = 2;
    storage
        .save(&cfg, &std::collections::BTreeMap::from([("p".into(), "updated-local-secret".into())]), 1)
        .unwrap();
    let (reloaded, reloaded_secrets) = storage.load().unwrap();
    assert_eq!(reloaded.revision, 2);
    assert_eq!(reloaded_secrets["p"], "updated-local-secret");
}

#[test]
fn legacy_keychain_references_migrate_to_local_config_and_unreadable_refs_stay_editable() {
    let dir = temp();
    let root = dir.path().join("ide-gateway");
    let generation = uuid::Uuid::new_v4().to_string();
    let saved_dir = root.join(&generation);
    std::fs::create_dir_all(&saved_dir).unwrap();
    let mut cfg = config(vec![provider("p", "https://example.com", ModelProtocol::OpenAi)]);
    cfg.revision = 1;
    config::atomic_json(&saved_dir.join("config.json"), &cfg).unwrap();

    // Case 1: readable legacy keychain reference migrates into local 0600 secrets.json.
    let inner_vault = ide_ssh::secrets::testing::memory_vault();
    let vault = Arc::new(FailingCredentialVault {
        inner: inner_vault.clone(),
        reject_all: std::sync::atomic::AtomicBool::new(false),
    });
    let refs = ide_ssh::secrets::SecretReferences::with_vault(
        format!("gateway/{}", dir.path().display()),
        inner_vault.clone(),
    );
    let legacy_ref = refs.store("migrated-secret").unwrap();
    config::atomic_json(&saved_dir.join("secrets.json"), &json!({"p": legacy_ref.as_str()})).unwrap();
    config::atomic_json(&root.join("current.json"), &json!({"version": 1, "generation": generation})).unwrap();

    let storage = config::Storage::with_vault(dir.path().to_owned(), vault.clone());
    let (loaded, secrets) = storage.load().unwrap();
    assert!(loaded.providers[0].has_api_key);
    assert_eq!(secrets["p"], "migrated-secret");
    // Now disable keychain completely: subsequent loads still work from local secrets.json.
    vault.reject_all.store(true, std::sync::atomic::Ordering::SeqCst);
    let (reloaded, reloaded_secrets) = storage.load().unwrap();
    assert!(reloaded.providers[0].has_api_key);
    assert_eq!(reloaded_secrets["p"], "migrated-secret");

    // Case 2: unreadable legacy keychain reference does not brick loading or saving.
    let dir2 = temp();
    let root2 = dir2.path().join("ide-gateway");
    let gen2 = uuid::Uuid::new_v4().to_string();
    let saved_dir2 = root2.join(&gen2);
    std::fs::create_dir_all(&saved_dir2).unwrap();
    config::atomic_json(&saved_dir2.join("config.json"), &cfg).unwrap();
    config::atomic_json(
        &saved_dir2.join("secrets.json"),
        &json!({"p": format!("keychain:gateway/missing/{}", uuid::Uuid::new_v4())}),
    )
    .unwrap();
    config::atomic_json(&root2.join("current.json"), &json!({"version": 1, "generation": gen2})).unwrap();

    let storage2 = config::Storage::with_vault(dir2.path().to_owned(), vault);
    let (loaded2, secrets2) = storage2.load().unwrap();
    assert!(!loaded2.providers[0].has_api_key);
    assert!(secrets2.is_empty());
    let mut next_cfg = loaded2;
    next_cfg.revision = 2;
    storage2
        .save(&next_cfg, &std::collections::BTreeMap::from([("p".into(), "reentered-key".into())]), 1)
        .unwrap();
    let (after_save, after_secrets) = storage2.load().unwrap();
    assert!(after_save.providers[0].has_api_key);
    assert_eq!(after_secrets["p"], "reentered-key");
}
fn unused_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}
fn model(id: &str) -> GatewayModel {
    GatewayModel {
        id: id.into(),
        name: id.into(),
        input_price: Some(2.0),
        output_price: Some(4.0),
        cache_read_price: Some(0.5),
        cache_write_price: Some(3.0),
    }
}
fn provider(id: &str, url: &str, protocol: ModelProtocol) -> ModelProvider {
    ModelProvider {
        id: id.into(),
        name: id.into(),
        base_url: url.into(),
        protocol,
        enabled: true,
        models: vec![model("upstream-model")],
        has_api_key: false,
    }
}
fn config(providers: Vec<ModelProvider>) -> GatewayConfig {
    GatewayConfig {
        routes: vec![ModelRoute {
            id: "main".into(),
            name: "Main".into(),
            enabled: true,
            strategy: RouteStrategy::Priority,
            targets: providers
                .iter()
                .map(|p| RouteTarget { provider_id: p.id.clone(), model: p.models[0].id.clone(), weight: 1 })
                .collect(),
        }],
        providers,
        settings: GatewaySettings { port: unused_port(), timeout_seconds: 5, ..Default::default() },
        ..Default::default()
    }
}
fn service(dir: &TempDir) -> Arc<GatewayService> {
    Arc::new(GatewayService::new(dir.path().join("config"), dir.path().join("data")))
}
fn client() -> Client {
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap()
}

#[derive(Clone)]
struct Reply {
    status: u16,
    content_type: &'static str,
    chunks: Vec<Vec<u8>>,
    delay: Duration,
    broken: bool,
    stall: bool,
    headers: Vec<(&'static str, &'static str)>,
}
impl Reply {
    fn json(status: u16, value: Value) -> Self {
        Self {
            status,
            content_type: "application/json",
            chunks: vec![serde_json::to_vec(&value).unwrap()],
            delay: Duration::ZERO,
            broken: false,
            stall: false,
            headers: vec![],
        }
    }
    fn sse(bytes: &[u8], width: usize) -> Self {
        Self {
            status: 200,
            content_type: "text/event-stream; charset=utf-8",
            chunks: bytes.chunks(width).map(|c| c.to_vec()).collect(),
            delay: Duration::ZERO,
            broken: false,
            stall: false,
            headers: vec![],
        }
    }
}
#[derive(Clone)]
struct Received {
    path: String,
    headers: HeaderMap,
    body: Value,
}
#[derive(Clone)]
struct MockHandler {
    replies: Arc<Mutex<VecDeque<Reply>>>,
    received: Arc<Mutex<Vec<Received>>>,
}
#[salvo::async_trait]
impl Handler for MockHandler {
    async fn handle(&self, req: &mut Request, _depot: &mut Depot, res: &mut Response, ctrl: &mut FlowCtrl) {
        ctrl.skip_rest();
        let payload = req.payload().await.unwrap().clone();
        self.received.lock().push(Received {
            path: req.uri().to_string(),
            headers: req.headers().clone(),
            body: serde_json::from_slice(&payload).unwrap_or(Value::Null),
        });
        let reply = self
            .replies
            .lock()
            .pop_front()
            .unwrap_or_else(|| Reply::json(500, json!({"error":"unexpected mock request"})));
        tokio::time::sleep(reply.delay).await;
        res.status_code(StatusCode::from_u16(reply.status).unwrap());
        res.add_header("content-type", reply.content_type, true).unwrap();
        for (name, value) in reply.headers {
            res.add_header(name, value, true).unwrap();
        }
        let mut chunks: VecDeque<Result<Bytes, io::Error>> =
            reply.chunks.into_iter().map(|c| Ok(Bytes::from(c))).collect();
        if reply.broken {
            chunks.push_back(Err(io::Error::other("mock stream interrupted")));
        }
        res.stream(stream::unfold((chunks, reply.stall), |(mut chunks, stall)| async move {
            // Separate writes exercise the HTTP chunk boundary independently of SSE frames.
            tokio::time::sleep(Duration::from_millis(2)).await;
            if chunks.is_empty() && stall {
                std::future::pending::<()>().await;
            }
            chunks.pop_front().map(|chunk| (chunk, (chunks, stall)))
        }));
    }
}
struct Mock {
    url: String,
    received: Arc<Mutex<Vec<Received>>>,
    task: JoinHandle<()>,
}
impl Mock {
    async fn start(replies: Vec<Reply>) -> Self {
        let acceptor = TcpListener::new("127.0.0.1:0").try_bind().await.unwrap();
        let url = format!("http://{}", acceptor.local_addr().unwrap());
        let received = Arc::new(Mutex::new(Vec::new()));
        let handler = MockHandler { received: received.clone(), replies: Arc::new(Mutex::new(replies.into())) };
        let router = Router::new().push(Router::with_path("{**path}").goal(handler));
        let task = tokio::spawn(async move {
            Server::new(acceptor).try_serve(router).await.unwrap();
        });
        Self { url, received, task }
    }
}
impl Drop for Mock {
    fn drop(&mut self) {
        self.task.abort();
    }
}
async fn launch(gateway: &Arc<GatewayService>, config: GatewayConfig) -> String {
    gateway.save(config, vec![]).unwrap();
    gateway.start().await.unwrap().base_url.unwrap()
}
async fn request(g: &GatewayService, base: &str, path: &str, body: Value) -> reqwest::Response {
    client().post(format!("{base}{path}")).bearer_auth(g.token().unwrap()).json(&body).send().await.unwrap()
}
fn success() -> Reply {
    Reply::json(
        200,
        json!({"choices":[{"message":{"content":"ok"}}],"usage":{"prompt_tokens":100,"completion_tokens":20,"prompt_tokens_details":{"cached_tokens":40}}}),
    )
}

#[test]
fn save_secrets_revisions_and_reload() {
    let dir = temp();
    let g = service(&dir);
    let initial = config(vec![provider("p", "https://example.com/v1", ModelProtocol::OpenAi)]);
    let secret = "sk-private-fixture";
    let snapshot = g
        .save(initial.clone(), vec![ProviderSecretUpdate { provider_id: "p".into(), api_key: secret.into() }])
        .unwrap();
    assert_eq!(snapshot.config.revision, 1);
    assert!(snapshot.config.providers[0].has_api_key);
    assert!(!serde_json::to_string(&snapshot).unwrap().contains(secret));
    let current = dir.path().join("config/ide-gateway/current.json");
    let manifest: Value = serde_json::from_slice(&std::fs::read(&current).unwrap()).unwrap();
    let generation = current.parent().unwrap().join(manifest["generation"].as_str().unwrap());
    assert!(!String::from_utf8(std::fs::read(generation.join("config.json")).unwrap()).unwrap().contains(secret));
    let stored_secrets: std::collections::BTreeMap<String, String> =
        serde_json::from_slice(&std::fs::read(generation.join("secrets.json")).unwrap()).unwrap();
    assert_eq!(stored_secrets.get("p").map(String::as_str), Some(secret));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(generation.join("secrets.json")).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(&generation).unwrap().permissions().mode() & 0o777, 0o700);
    }
    assert_eq!(g.save(initial, vec![]).unwrap_err().kind, ErrorKind::OutOfSync);
    let reloaded = service(&dir);
    assert!(reloaded.snapshot().unwrap().config.providers[0].has_api_key);
    let retained = g.save(snapshot.config, vec![]).unwrap();
    assert!(retained.config.providers[0].has_api_key);
    // A separate Host's stale memory cannot overwrite the committed generation.
    assert_eq!(reloaded.save(reloaded.snapshot().unwrap().config, vec![]).unwrap_err().kind, ErrorKind::OutOfSync);
    let removed = g
        .save(retained.config, vec![ProviderSecretUpdate { provider_id: "p".into(), api_key: String::new() }])
        .unwrap();
    assert!(!removed.config.providers[0].has_api_key);
    assert!(!service(&dir).snapshot().unwrap().config.providers[0].has_api_key);
    assert!(!generation.exists(), "old secret generations must be cleaned up");
}

#[tokio::test]
async fn corrupt_files_are_reported_and_preserved() {
    let dir = temp();
    let g = service(&dir);
    let snapshot = g.save(config(vec![provider("p", "https://example.com", ModelProtocol::OpenAi)]), vec![]).unwrap();
    let current = dir.path().join("config/ide-gateway/current.json");
    let broken = b"{\"version\":1,\"generation\":broken";
    std::fs::write(&current, broken).unwrap();
    let bad = service(&dir);
    assert!(bad.snapshot().unwrap().status.error.is_some());
    assert!(bad.save(GatewayConfig::default(), vec![]).is_err());
    assert!(bad.start().await.is_err());
    assert!(g.save(snapshot.config, vec![]).is_err());
    assert_eq!(std::fs::read(current).unwrap(), broken);
}

#[test]
fn corrupt_secret_and_failed_save_do_not_replace_committed_config() {
    let dir = temp();
    let g = service(&dir);
    let saved = g.save(config(vec![provider("p", "https://example.com", ModelProtocol::OpenAi)]), vec![]).unwrap();
    let root = dir.path().join("config/ide-gateway");
    let before = std::fs::read(root.join("current.json")).unwrap();
    let manifest: Value = serde_json::from_slice(&before).unwrap();
    let secrets = root.join(manifest["generation"].as_str().unwrap()).join("secrets.json");
    std::fs::write(&secrets, b"{corrupt-secret").unwrap();
    assert!(g.save(saved.config, vec![]).is_err());
    assert_eq!(std::fs::read(root.join("current.json")).unwrap(), before);
    let bad = service(&dir);
    assert!(bad.snapshot().unwrap().status.error.is_some());
    assert!(bad.save(bad.snapshot().unwrap().config, vec![]).is_err());
    assert_eq!(std::fs::read(secrets).unwrap(), b"{corrupt-secret");
}

#[test]
fn configuration_validation_rejects_invalid_references_and_values() {
    let base = config(vec![provider("p", "https://example.com", ModelProtocol::OpenAi)]);
    let mut cases = Vec::new();
    let mut c = base.clone();
    c.settings.port = 0;
    cases.push(c);
    let mut c = base.clone();
    c.settings.timeout_seconds = 0;
    cases.push(c);
    let mut c = base.clone();
    c.providers[0].models[0].input_price = Some(f64::NAN);
    cases.push(c);
    let mut c = base.clone();
    c.providers[0].models[0].output_price = Some(-1.0);
    cases.push(c);
    let mut c = base.clone();
    c.routes[0].targets[0].weight = 0;
    cases.push(c);
    let mut c = base.clone();
    c.routes[0].targets[0].model = "unknown".into();
    cases.push(c);
    let mut c = base.clone();
    c.routes[0].targets[0].provider_id = "unknown".into();
    cases.push(c);
    let mut c = base.clone();
    c.providers.push(c.providers[0].clone());
    cases.push(c);
    let mut c = base.clone();
    c.routes.push(c.routes[0].clone());
    cases.push(c);
    let mut c = base.clone();
    c.agent_bindings.push(AgentRouteBinding { agent_id: "other".into(), route_id: "main".into() });
    cases.push(c);
    let mut c = base.clone();
    c.agent_bindings.push(AgentRouteBinding { agent_id: "claude".into(), route_id: "missing".into() });
    cases.push(c);
    for url in [
        "file:///tmp/x",
        "https://user:key@example.com",
        "https://example.com?key=secret",
        "https://example.com#f",
        "http://example.com:0",
    ] {
        let mut c = base.clone();
        c.providers[0].base_url = url.into();
        cases.push(c);
    }
    for c in cases {
        assert!(config::validate(&c).is_err());
    }
    assert!(config::validate(&base).is_ok());
}

#[test]
fn routing_priority_round_robin_weighted_and_protocols() {
    let mut c = config(vec![
        provider("a", "http://localhost", ModelProtocol::OpenAi),
        provider("b", "http://localhost", ModelProtocol::OpenAi),
    ]);
    let mut scheduler = Scheduler::default();
    let secrets = Secrets::new();
    assert_eq!(
        scheduler.plan(&c, &secrets, "main", None, ModelProtocol::OpenAi).unwrap().candidates[0].provider.id,
        "a"
    );
    c.routes[0].strategy = RouteStrategy::RoundRobin;
    let names: Vec<_> = (0..4)
        .map(|_| {
            scheduler.plan(&c, &secrets, "main", None, ModelProtocol::OpenAi).unwrap().candidates[0].provider.id.clone()
        })
        .collect();
    assert_eq!(names, ["a", "b", "a", "b"]);
    scheduler = Scheduler::default();
    c.routes[0].strategy = RouteStrategy::Weighted;
    c.routes[0].targets[0].weight = 3;
    let names: Vec<_> = (0..40)
        .map(|_| {
            scheduler.plan(&c, &secrets, "main", None, ModelProtocol::OpenAi).unwrap().candidates[0].provider.id.clone()
        })
        .collect();
    assert_eq!(names.iter().filter(|n| *n == "a").count(), 30);
    assert!(scheduler.plan(&c, &secrets, "a/upstream-model", None, ModelProtocol::Anthropic).is_err());
    assert!(scheduler.plan(&c, &secrets, "main", None, ModelProtocol::Gemini).is_err());
    c.providers[0].enabled = false;
    assert_eq!(scheduler.plan(&c, &secrets, "main", None, ModelProtocol::OpenAi).unwrap().candidates.len(), 1);
}

#[tokio::test]
async fn authentication_cors_and_model_listing() {
    let dir = temp();
    let g = service(&dir);
    let base = launch(&g, config(vec![provider("p", "http://127.0.0.1:9", ModelProtocol::OpenAi)])).await;
    let client = client();
    let url = format!("{base}/v1/models");
    assert_eq!(client.get(&url).send().await.unwrap().status(), 401);
    assert_eq!(client.get(&url).bearer_auth("wrong").send().await.unwrap().status(), 401);
    let response = client.get(&url).header("x-api-key", g.token().unwrap()).send().await.unwrap();
    assert_eq!(response.status(), 200);
    assert!(response.headers().get("access-control-allow-origin").is_none());
    let v: Value = response.json().await.unwrap();
    assert_eq!(v["data"][0]["id"], "main");
    assert_eq!(v["data"][1]["id"], "p/upstream-model");
    assert_eq!(
        client
            .get(&url)
            .bearer_auth(g.token().unwrap())
            .header("origin", "https://example.com")
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(client.request(reqwest::Method::OPTIONS, &url).send().await.unwrap().status(), 403);
    assert_eq!(
        client.get(&url).bearer_auth(g.token().unwrap()).header("x-api-key", "wrong").send().await.unwrap().status(),
        401
    );
    assert_eq!(
        client
            .get(&url)
            .header("x-api-key", g.token().unwrap())
            .header("x-api-key", g.token().unwrap())
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert!(!g.stop().await.unwrap().running);
}

#[tokio::test]
async fn fallback_all_retryable_statuses_and_usage_counts_once() {
    let statuses = [401, 403, 408, 429, 500, 502, 503];
    let first = Mock::start(statuses.iter().map(|s| Reply::json(*s, json!({"error":"retry"}))).collect()).await;
    let second = Mock::start(statuses.iter().map(|_| success()).collect()).await;
    let dir = temp();
    let g = service(&dir);
    let base = launch(
        &g,
        config(vec![
            provider("a", &first.url, ModelProtocol::OpenAi),
            provider("b", &second.url, ModelProtocol::OpenAi),
        ]),
    )
    .await;
    for _ in statuses {
        let response = request(&g, &base, "/v1/chat/completions", json!({"model":"main","messages":[]})).await;
        assert_eq!(response.status(), 200);
        assert_eq!(response.json::<Value>().await.unwrap()["choices"][0]["message"]["content"], "ok");
    }
    let report = g.usage(UsageQuery { limit: Some(1), ..Default::default() }).unwrap();
    assert_eq!(report.records.len(), 1);
    assert_eq!(report.summary.requests, 7);
    assert_eq!(report.summary.attempts, 14);
    assert_eq!(report.summary.failures, 0);
    assert_eq!(report.summary.input_tokens, 700);
    assert_eq!(report.summary.cache_read_tokens, 280);
    assert_eq!(report.summary.unpriced_attempts, 7);
    assert!((report.summary.estimated_cost - 7.0 * 0.00022).abs() < 1e-12);
    assert_eq!(
        g.usage(UsageQuery { provider_id: Some("a".into()), ..Default::default() }).unwrap().summary.requests,
        7
    );
    assert_eq!(
        g.usage(UsageQuery { provider_id: Some("a".into()), ..Default::default() }).unwrap().summary.failures,
        0
    );
    g.stop().await.unwrap();
    assert_eq!(service(&dir).usage(UsageQuery::default()).unwrap().summary.attempts, 14);
}

#[tokio::test]
async fn bad_request_and_redirect_do_not_fallback() {
    let mut redirect = Reply::json(307, json!({}));
    redirect.headers.push(("location", "http://127.0.0.1:9/steal"));
    let first = Mock::start(vec![Reply::json(400, json!({"error":"invalid tool"})), redirect]).await;
    let second = Mock::start(vec![success()]).await;
    let dir = temp();
    let g = service(&dir);
    let base = launch(
        &g,
        config(vec![
            provider("a", &first.url, ModelProtocol::OpenAi),
            provider("b", &second.url, ModelProtocol::OpenAi),
        ]),
    )
    .await;
    assert_eq!(request(&g, &base, "/v1/responses", json!({"model":"main","input":[]})).await.status(), 400);
    let response = request(&g, &base, "/v1/responses", json!({"model":"main","input":[]})).await;
    assert_eq!(response.status(), 502);
    assert!(response.headers().get("location").is_none());
    assert_eq!(second.received.lock().len(), 0);
    let report = g.usage(UsageQuery::default()).unwrap();
    assert_eq!(report.summary.attempts, 2);
    assert_eq!(report.summary.failures, 2);
    g.stop().await.unwrap();
}

#[tokio::test]
async fn network_and_timeout_fallback_share_a_deadline() {
    let mut slow = success();
    slow.delay = Duration::from_millis(800);
    let first = Mock::start(vec![slow]).await;
    let second = Mock::start(vec![success(), success()]).await;
    let dir = temp();
    let g = service(&dir);
    let mut c = config(vec![
        provider("a", &first.url, ModelProtocol::OpenAi),
        provider("b", &second.url, ModelProtocol::OpenAi),
    ]);
    c.settings.timeout_seconds = 1;
    let base = launch(&g, c).await;
    assert_eq!(request(&g, &base, "/v1/responses", json!({"model":"main"})).await.status(), 200);
    let mut c = g.snapshot().unwrap().config;
    c.providers[0].base_url = format!("http://127.0.0.1:{}", unused_port());
    g.save(c, vec![]).unwrap();
    assert_eq!(request(&g, &base, "/v1/responses", json!({"model":"main"})).await.status(), 200);
    let report = g.usage(UsageQuery::default()).unwrap();
    assert_eq!(report.summary.requests, 2);
    assert_eq!(report.summary.attempts, 4);
    assert!(report.records.iter().any(|r| r.status == 504 && !r.final_attempt));
    g.stop().await.unwrap();
}

#[tokio::test]
async fn agent_binding_rewrites_only_model_and_keeps_tools_and_multimodal() {
    let mock = Mock::start(vec![success()]).await;
    let dir = temp();
    let g = service(&dir);
    let mut c = config(vec![provider("p", &format!("{}/proxy/v1", mock.url), ModelProtocol::OpenAi)]);
    c.agent_bindings.push(AgentRouteBinding { agent_id: "codex".into(), route_id: "main".into() });
    let saved =
        g.save(c, vec![ProviderSecretUpdate { provider_id: "p".into(), api_key: "upstream-secret".into() }]).unwrap();
    assert!(saved.config.providers[0].has_api_key);
    let base = g.start().await.unwrap().base_url.unwrap();
    let body = json!({"model":"unconfigured-ignored-model","input":[{"role":"user","content":[{"type":"input_image","image_url":"data:image/png;base64,AA=="}]}],"tools":[{"type":"function","name":"read","parameters":{"type":"object"}}],"metadata":{"custom":true}});
    assert_eq!(request(&g, &base, "/agent/codex/v1/responses", body.clone()).await.status(), 200);
    let received = mock.received.lock()[0].clone();
    assert!(received.path.ends_with("/proxy/v1/responses"));
    assert_eq!(received.headers["authorization"], "Bearer upstream-secret");
    assert!(received.headers.get("x-api-key").is_none());
    assert_eq!(received.body["model"], "upstream-model");
    for name in ["tools", "input", "metadata"] {
        assert_eq!(received.body[name], body[name]);
    }
    let report = g.usage(UsageQuery { agent_id: Some("codex".into()), ..Default::default() }).unwrap();
    assert_eq!(report.summary.requests, 1);
    assert_eq!(report.records[0].route_id.as_deref(), Some("main"));
    assert_eq!(report.records[0].requested_model, "unconfigured-ignored-model");
    assert_eq!(request(&g, &base, "/agent/claude/v1/messages", json!({"model":"main"})).await.status(), 400);
    assert_eq!(request(&g, &base, "/v1/messages", json!({"model":"p/upstream-model"})).await.status(), 400);
    g.stop().await.unwrap();
}

#[tokio::test]
async fn sse_bytes_preserved_across_chunks_and_usage_not_duplicated() {
    let data = "event: response.output_item.added\r\ndata: {\"type\":\"response.output_item.added\",\"item\":{\"type\":\"function_call\",\"name\":\"工具\",\"arguments\":\"{}\"}}\r\n\r\ndata: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":100,\"output_tokens\":10,\"input_tokens_details\":{\"cached_tokens\":20}}}}\n\ndata: {\"usage\":{\"input_tokens\":100,\"output_tokens\":10,\"input_tokens_details\":{\"cached_tokens\":20}}}\n\ndata: [DONE]\n\n";
    let mock = Mock::start(vec![Reply::sse(data.as_bytes(), 7)]).await;
    let dir = temp();
    let g = service(&dir);
    let base = launch(&g, config(vec![provider("p", &mock.url, ModelProtocol::OpenAi)])).await;
    let response = request(&g, &base, "/v1/responses", json!({"model":"main","stream":true})).await;
    assert_eq!(response.status(), 200);
    assert_eq!(response.bytes().await.unwrap().as_ref(), data.as_bytes());
    let report = g.usage(UsageQuery::default()).unwrap();
    assert_eq!(report.summary.requests, 1);
    assert_eq!(report.summary.input_tokens, 100);
    assert_eq!(report.summary.output_tokens, 10);
    assert_eq!(report.summary.cache_read_tokens, 20);
    assert!(report.records[0].success);
    g.stop().await.unwrap();
}

#[tokio::test]
async fn committed_stream_never_retries_on_disconnect_or_error_event() {
    let mut broken = Reply::sse(b"data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\n", 128);
    broken.broken = true;
    let error = Reply::sse(b"event: error\ndata: {\"type\":\"error\",\"error\":{\"message\":\"failed\"}}\n\n", 128);
    let first = Mock::start(vec![broken, error]).await;
    let second = Mock::start(vec![success()]).await;
    let dir = temp();
    let g = service(&dir);
    let base = launch(
        &g,
        config(vec![
            provider("a", &first.url, ModelProtocol::OpenAi),
            provider("b", &second.url, ModelProtocol::OpenAi),
        ]),
    )
    .await;
    let response = request(&g, &base, "/v1/chat/completions", json!({"model":"main","stream":true})).await;
    assert_eq!(response.status(), 200);
    assert!(response.bytes().await.is_err());
    let response = request(&g, &base, "/v1/chat/completions", json!({"model":"main","stream":true})).await;
    assert!(response.text().await.unwrap().contains("event: error"));
    assert!(second.received.lock().is_empty());
    let report = g.usage(UsageQuery::default()).unwrap();
    assert_eq!(report.summary.attempts, 2);
    assert_eq!(report.summary.failures, 2);
    assert!(report.records.iter().all(|r| r.final_attempt));
    g.stop().await.unwrap();
}

#[tokio::test]
async fn anthropic_and_gemini_passthrough_cache_accounting() {
    let anthropic = b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":10,\"output_tokens\":0,\"cache_read_input_tokens\":20,\"cache_creation_input_tokens\":5}}}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{}\"}}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":7}}\n\n";
    let gemini = json!({"candidates":[{"index":0,"finishReason":"STOP","content":{"parts":[{"functionCall":{"name":"f","args":{}}},{"inlineData":{"mimeType":"image/png","data":"AA=="}}]}}],"usageMetadata":{"promptTokenCount":40,"candidatesTokenCount":5,"thoughtsTokenCount":2,"cachedContentTokenCount":10}});
    let gemini_sse = format!("data: {gemini}\n\n");
    let anthropic = [anthropic.as_slice(), b"event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"].concat();
    let a = Mock::start(vec![Reply::sse(&anthropic, 13)]).await;
    let b = Mock::start(vec![Reply::json(200, gemini.clone()), Reply::sse(gemini_sse.as_bytes(), 11)]).await;
    let dir = temp();
    let g = service(&dir);
    let mut c =
        config(vec![provider("a", &a.url, ModelProtocol::Anthropic), provider("b", &b.url, ModelProtocol::Gemini)]);
    c.agent_bindings.push(AgentRouteBinding { agent_id: "claude".into(), route_id: "main".into() });
    g.save(
        c,
        vec![
            ProviderSecretUpdate { provider_id: "a".into(), api_key: "anthropic-key".into() },
            ProviderSecretUpdate { provider_id: "b".into(), api_key: "gemini-key".into() },
        ],
    )
    .unwrap();
    let base = g.start().await.unwrap().base_url.unwrap();
    let response =
        request(&g, &base, "/agent/claude/v1/messages", json!({"model":"ignored","messages":[],"stream":true})).await;
    assert_eq!(response.bytes().await.unwrap().as_ref(), anthropic.as_slice());
    let response =
        request(&g, &base, "/v1beta/models/main:generateContent", json!({"contents":[{"parts":[{"text":"hello"}]}]}))
            .await;
    assert_eq!(response.json::<Value>().await.unwrap(), gemini);
    let response =
        request(&g, &base, "/v1beta/models/b/upstream-model:streamGenerateContent?alt=sse", json!({"contents":[]}))
            .await;
    assert_eq!(response.text().await.unwrap(), gemini_sse);
    let a_req = a.received.lock()[0].clone();
    assert_eq!(a_req.headers["x-api-key"], "anthropic-key");
    assert_eq!(a_req.headers["anthropic-version"], "2023-06-01");
    let b_req = b.received.lock()[1].clone();
    assert!(b_req.path.ends_with("/v1beta/models/upstream-model:streamGenerateContent?alt=sse"));
    assert_eq!(b_req.headers["x-goog-api-key"], "gemini-key");
    assert!(b_req.body.get("model").is_none());
    let report = g.usage(UsageQuery::default()).unwrap();
    assert_eq!(report.summary.attempts, 3);
    assert_eq!(report.summary.failures, 0);
    assert_eq!(report.summary.input_tokens, 90);
    assert_eq!(report.summary.output_tokens, 21);
    assert_eq!(report.summary.cache_read_tokens, 40);
    assert_eq!(report.summary.cache_write_tokens, 5);
    assert!(
        (report.records.iter().find(|r| r.provider_id == "a").unwrap().estimated_cost.unwrap() - 0.000073).abs()
            < 1e-12
    );
    g.stop().await.unwrap();
}

#[tokio::test]
async fn probe_lists_models_and_forbids_redirects() {
    let mut redirect = Reply::json(302, json!({}));
    redirect.headers.push(("location", "http://127.0.0.1:9/no"));
    let a = Mock::start(vec![Reply::json(200, json!({"data":[{"id":"m1"},{"id":"m2"}]})), redirect]).await;
    let b = Mock::start(vec![
        Reply::json(200, json!({"models":[{"name":"models/g1"}],"nextPageToken":"next"})),
        Reply::json(200, json!({"models":[{"name":"models/g2"}]})),
    ])
    .await;
    let dir = temp();
    let g = service(&dir);
    g.save(
        config(vec![provider("a", &a.url, ModelProtocol::OpenAi), provider("b", &b.url, ModelProtocol::Gemini)]),
        vec![],
    )
    .unwrap();
    assert_eq!(g.probe("a").await.unwrap().models, ["m1", "m2"]);
    assert!(g.probe("a").await.is_err());
    assert_eq!(g.probe("b").await.unwrap().models, ["g1", "g2"]);
    assert!(b.received.lock()[1].path.ends_with("/v1beta/models?pageToken=next"));
    assert_eq!(g.usage(UsageQuery::default()).unwrap().summary.requests, 0);
}

#[tokio::test]
async fn lifecycle_bind_conflict_restart_concurrent_stop_and_drop() {
    let dir = temp();
    let g = service(&dir);
    let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = occupied.local_addr().unwrap().port();
    let mut c = config(vec![provider("p", "https://example.com", ModelProtocol::OpenAi)]);
    c.settings.port = port;
    g.save(c, vec![]).unwrap();
    assert!(g.start().await.is_err());
    assert!(g.snapshot().unwrap().status.error.is_some());
    drop(occupied);
    let (a, b) = tokio::join!(g.start(), g.start());
    assert_eq!(a.unwrap().base_url, b.unwrap().base_url);
    let mut c = g.snapshot().unwrap().config;
    c.settings.port = unused_port();
    assert!(g.save(c, vec![]).is_err());
    let (a, b) = tokio::join!(g.stop(), g.stop());
    assert!(!a.unwrap().running);
    assert!(!b.unwrap().running);
    assert!(std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).is_ok());
    g.start().await.unwrap();
    let weak = Arc::downgrade(&g);
    drop(g);
    assert!(weak.upgrade().is_none());
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).is_ok() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn stop_cancels_inflight_request_and_records_once() {
    let mut slow = success();
    slow.delay = Duration::from_secs(30);
    let mock = Mock::start(vec![slow]).await;
    let dir = temp();
    let g = service(&dir);
    let base = launch(&g, config(vec![provider("p", &mock.url, ModelProtocol::OpenAi)])).await;
    let token = g.token().unwrap();
    let call = tokio::spawn(async move {
        client().post(format!("{base}/v1/responses")).bearer_auth(token).json(&json!({"model":"main"})).send().await
    });
    tokio::time::timeout(Duration::from_secs(2), async {
        while mock.received.lock().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert!(!g.stop().await.unwrap().running);
    let _ = call.await.unwrap();
    let report = g.usage(UsageQuery::default()).unwrap();
    assert_eq!(report.summary.requests, 1);
    assert_eq!(report.summary.attempts, 1);
    assert_eq!(report.summary.failures, 1);
}

#[test]
fn capture_split_multiline_oversized_events_and_unknown_cost() {
    let mut capture = usage::Capture::new(ModelProtocol::OpenAi, true);
    let event = b"data: {\"usage\":\r\ndata: {\"input_tokens\":15,\"output_tokens\":2}}\r\n\r\n";
    for byte in event {
        capture.feed(&[*byte]);
    }
    capture.finish();
    assert_eq!(capture.tokens.input, Some(15));
    let mut m = model("m");
    m.output_price = None;
    assert_eq!(capture.tokens.cost(&m, ModelProtocol::OpenAi), None);
    let mut capture = usage::Capture::new(ModelProtocol::OpenAi, true);
    capture.feed(b"data: ");
    capture.feed(&vec![b'x'; 1024 * 1024 + 1]);
    capture.feed(b"\n\n");
    capture.feed(event);
    capture.finish();
    assert_eq!(capture.tokens.input, Some(15));
    let tokens = usage::Tokens { input: Some(10), output: Some(2), read: Some(20), ..Default::default() };
    assert_eq!(tokens.cost(&model("m"), ModelProtocol::OpenAi), None);
}

#[tokio::test]
async fn stream_deadline_disconnect_and_premature_eof_are_final() {
    let mut stalled = Reply::sse(b"data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n", 128);
    stalled.stall = true;
    let first = Mock::start(vec![stalled.clone(), stalled, Reply::sse(b"data: {\"choices\":[]}\n\n", 128)]).await;
    let second = Mock::start(vec![success()]).await;
    let dir = temp();
    let g = service(&dir);
    let mut c = config(vec![
        provider("a", &first.url, ModelProtocol::OpenAi),
        provider("b", &second.url, ModelProtocol::OpenAi),
    ]);
    c.settings.timeout_seconds = 1;
    let base = launch(&g, c).await;
    let started = tokio::time::Instant::now();
    let response = request(&g, &base, "/v1/chat/completions", json!({"model":"main","stream":true})).await;
    assert_eq!(response.status(), 200);
    assert!(response.bytes().await.is_err());
    assert!(started.elapsed() < Duration::from_secs(3));
    let mut response = request(&g, &base, "/v1/chat/completions", json!({"model":"main","stream":true})).await;
    assert!(response.chunk().await.unwrap().is_some());
    drop(response);
    let response = request(&g, &base, "/v1/chat/completions", json!({"model":"main","stream":true})).await;
    assert!(response.bytes().await.is_ok(), "a normal HTTP EOF can still be an incomplete model stream");
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if g.usage(UsageQuery::default()).unwrap().summary.attempts == 3 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let report = g.usage(UsageQuery::default()).unwrap();
    assert_eq!(report.summary.requests, 3);
    assert_eq!(report.summary.failures, 3);
    assert!(report.records.iter().all(|r| r.final_attempt));
    assert!(second.received.lock().is_empty());
    g.stop().await.unwrap();
}

#[tokio::test]
async fn stalled_downstream_is_closed_even_without_polling_the_body() {
    use tokio::io::AsyncWriteExt;
    let mut reply = Reply::sse(&vec![b'x'; 16 * 1024 * 1024], 64 * 1024);
    reply.stall = true;
    let mock = Mock::start(vec![reply]).await;
    let dir = temp();
    let g = service(&dir);
    let mut c = config(vec![provider("p", &mock.url, ModelProtocol::OpenAi)]);
    c.settings.timeout_seconds = 1;
    let port = c.settings.port;
    launch(&g, c).await;
    let mut socket = tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port)).await.unwrap();
    let body = r#"{"model":"main","stream":true}"#;
    socket.write_all(format!("POST /v1/chat/completions HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", g.token().unwrap(), body.len()).as_bytes()).await.unwrap();
    // Intentionally never read the socket: transport backpressure must not defeat the deadline.
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if g.usage(UsageQuery::default()).unwrap().summary.attempts == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(g.usage(UsageQuery::default()).unwrap().summary.failures, 1);
    drop(socket);
    g.stop().await.unwrap();
}

#[tokio::test]
async fn usage_time_filters_and_unknown_cost() {
    let mock = Mock::start(vec![success(), success()]).await;
    let dir = temp();
    let g = service(&dir);
    let mut c = config(vec![provider("p", &mock.url, ModelProtocol::OpenAi)]);
    c.providers[0].models[0].cache_read_price = None;
    let base = launch(&g, c).await;
    let response = request(&g, &base, "/v1/responses", json!({"model":"main"})).await;
    response.bytes().await.unwrap();
    let report = g.usage(UsageQuery::default()).unwrap();
    assert_eq!(report.records[0].estimated_cost, None);
    assert_eq!(report.summary.unpriced_attempts, 1);
    let time = report.records[0].time_ms;
    assert_eq!(
        g.usage(UsageQuery { since_ms: Some(time), until_ms: Some(time), limit: Some(0), ..Default::default() })
            .unwrap()
            .summary
            .requests,
        1
    );
    assert_eq!(g.usage(UsageQuery { since_ms: Some(time + 1), ..Default::default() }).unwrap().summary.requests, 0);
    assert_eq!(g.usage(UsageQuery { until_ms: Some(time - 1), ..Default::default() }).unwrap().summary.requests, 0);
    assert!(g.usage(UsageQuery { since_ms: Some(2), until_ms: Some(1), ..Default::default() }).is_err());
    g.stop().await.unwrap();
    // The records survive a restart (they are in the app database).
    let reopened = service(&dir);
    assert_eq!(reopened.usage(UsageQuery::default()).unwrap().summary.requests, 1);
}

#[test]
fn usage_files_of_an_earlier_version_are_imported_once() {
    let dir = temp();
    let files = dir.path().join("data/ide-gateway/usage");
    std::fs::create_dir_all(&files).unwrap();
    let record = |id: &str, request: &str, time: i64, success: bool| {
        json!({"id": id, "requestId": request, "timeMs": time, "agentId": null, "routeId": null, "providerId": "p",
               "requestedModel": "main", "model": "m", "status": if success { 200 } else { 500 }, "success": success,
               "finalAttempt": true, "latencyMs": 5, "inputTokens": 10, "outputTokens": 2, "cacheReadTokens": null,
               "cacheWriteTokens": null, "estimatedCost": 0.5, "error": null})
    };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    for (id, req, time, ok) in [("a", "r1", 100, true), ("b", "r2", 200, false)] {
        std::fs::write(files.join(format!("{id}.json")), record(id, req, now - 1000 + time, ok).to_string()).unwrap();
    }
    std::fs::write(files.join("broken.json"), "{").unwrap();
    let g = service(&dir);
    let report = g.usage(UsageQuery::default()).unwrap();
    assert_eq!((report.summary.requests, report.summary.failures, report.summary.input_tokens), (2, 1, 20));
    assert_eq!(report.records.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["b", "a"]);
    assert!(!files.exists() && dir.path().join("data/legacy/ide-gateway-usage/a.json").is_file());
    assert_eq!(service(&dir).usage(UsageQuery::default()).unwrap().summary.attempts, 2, "imported once");
}

#[tokio::test]
async fn tool_numeric_precision_and_upstream_headers_are_preserved_safely() {
    let mut reply = success();
    reply.headers = vec![
        ("access-control-allow-origin", "*"),
        ("set-cookie", "secret=bad"),
        ("x-request-id", "provider-trace"),
        ("x-ratelimit-remaining-tokens", "50"),
    ];
    let mock = Mock::start(vec![reply]).await;
    let dir = temp();
    let g = service(&dir);
    let base = launch(&g, config(vec![provider("p", &mock.url, ModelProtocol::OpenAi)])).await;
    let raw = r#"{"model":"p/upstream-model","input":[{"type":"function_call_output","call_id":"1","output":{"number":123456789012345678901234567890}}],"tools":[]}"#;
    let response = client()
        .post(format!("{base}/v1/responses"))
        .bearer_auth(g.token().unwrap())
        .header("content-type", "application/json")
        .body(raw)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["x-request-id"], "provider-trace");
    assert_eq!(response.headers()["x-ratelimit-remaining-tokens"], "50");
    assert!(response.headers().get("access-control-allow-origin").is_none());
    assert!(response.headers().get("set-cookie").is_none());
    assert_eq!(
        mock.received.lock()[0].body["input"][0]["output"]["number"].to_string(),
        "123456789012345678901234567890"
    );
    g.stop().await.unwrap();
}

#[test]
fn concurrent_saves_commit_exactly_one_revision() {
    let dir = temp();
    let a = service(&dir);
    let b = service(&dir);
    let c = config(vec![provider("p", "https://example.com", ModelProtocol::OpenAi)]);
    let barrier = Arc::new(std::sync::Barrier::new(3));
    let jobs: Vec<_> = [a, b]
        .into_iter()
        .map(|g| {
            let barrier = barrier.clone();
            let c = c.clone();
            std::thread::spawn(move || {
                barrier.wait();
                g.save(c, vec![])
            })
        })
        .collect();
    barrier.wait();
    let results: Vec<_> = jobs.into_iter().map(|j| j.join().unwrap()).collect();
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    assert_eq!(results.iter().filter_map(|r| r.as_ref().err()).next().unwrap().kind, ErrorKind::OutOfSync);
    assert_eq!(service(&dir).snapshot().unwrap().config.revision, 1);
}

#[test]
fn missing_manifest_cannot_discard_existing_generations() {
    let dir = temp();
    let g = service(&dir);
    g.save(config(vec![provider("p", "https://example.com", ModelProtocol::OpenAi)]), vec![]).unwrap();
    let root = dir.path().join("config/ide-gateway");
    let before = std::fs::read(root.join("current.json")).unwrap();
    let manifest: Value = serde_json::from_slice(&before).unwrap();
    let generation = root.join(manifest["generation"].as_str().unwrap());
    std::fs::remove_file(root.join("current.json")).unwrap();
    let loaded = service(&dir);
    assert!(loaded.snapshot().unwrap().status.error.unwrap().contains("manifest is missing"));
    assert!(loaded.save(GatewayConfig::default(), vec![]).is_err());
    assert!(generation.join("config.json").exists());
}

#[tokio::test]
async fn cancelled_stop_can_be_restarted_and_stream_records_are_drained() {
    use futures::FutureExt;
    let mut stalled = Reply::sse(b"data: {\"choices\":[]}\n\n", 128);
    stalled.stall = true;
    let mock = Mock::start(vec![stalled]).await;
    let dir = temp();
    let g = service(&dir);
    let base = launch(&g, config(vec![provider("p", &mock.url, ModelProtocol::OpenAi)])).await;
    let mut response = request(&g, &base, "/v1/chat/completions", json!({"model":"main","stream":true})).await;
    assert!(response.chunk().await.unwrap().is_some());
    // Poll once to issue shutdown, then cancel the Host's stop future.
    assert!(g.stop().now_or_never().is_none());
    let restarted = g.start().await.unwrap();
    assert!(restarted.running);
    assert_eq!(restarted.base_url.as_deref(), Some(base.as_str()));
    assert_eq!(g.usage(UsageQuery::default()).unwrap().summary.attempts, 1);
    assert_eq!(g.usage(UsageQuery::default()).unwrap().summary.failures, 1);
    assert_eq!(
        client().get(format!("{base}/v1/models")).bearer_auth(g.token().unwrap()).send().await.unwrap().status(),
        200
    );
    let stopped = g.stop().await.unwrap();
    assert!(!stopped.running);
    assert!(stopped.base_url.is_none());
    assert!(stopped.error.is_none());
}

#[tokio::test]
async fn upstream_calls_follow_the_ide_http_proxy_setting() {
    use ide_core::proxy_settings::{ProxyMode, ProxySettings};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = proxy.local_addr().unwrap().port();
    let seen = tokio::spawn(async move {
        let (mut socket, _) = proxy.accept().await.unwrap();
        let mut head = vec![0; 1024];
        let n = socket.read(&mut head).await.unwrap();
        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok").await.unwrap();
        String::from_utf8_lossy(&head[..n]).into_owned()
    });
    let manual = ProxySettings { mode: ProxyMode::Manual, host: "127.0.0.1".into(), port, ..Default::default() };
    let upstream = build_client(&manual).unwrap();
    let body = upstream.get("http://provider.invalid/v1/models").send().await.unwrap().text().await.unwrap();
    assert_eq!(body, "ok");
    assert!(seen.await.unwrap().starts_with("GET http://provider.invalid/v1/models HTTP/1.1"));
    // Loopback providers (local model servers) still connect directly through a manual proxy.
    let local = Mock::start(vec![success()]).await;
    let response = upstream.post(format!("{}/v1/chat/completions", local.url)).json(&json!({})).send().await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(local.received.lock().len(), 1);
}

#[path = "review_tests.rs"]
mod review;

fn embedding_settings() -> EmbeddingSettings {
    EmbeddingSettings {
        provider_id: "p".into(),
        model: "upstream-model".into(),
        dimensions: 3,
        consent: true,
        local_only: true,
    }
}

#[tokio::test]
async fn embeddings_map_provider_and_record_input_only_usage() {
    let upstream = Mock::start(vec![Reply::json(
        200,
        json!({"object":"list", "data":[{"index":0,"embedding":[1.0,0.0,0.0]}],
        "usage":{"prompt_tokens":12,"total_tokens":12}}),
    )])
    .await;
    let dir = temp();
    let gateway = service(&dir);
    let base = launch(&gateway, config(vec![provider("p", &upstream.url, ModelProtocol::OpenAi)])).await;
    let response = request(
        &gateway,
        &base,
        "/v1/embeddings",
        json!({"model":"p/upstream-model","input":["Wiki text"],"dimensions":3}),
    )
    .await;
    assert_eq!(response.status(), 200);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["data"][0]["embedding"], json!([1.0, 0.0, 0.0]));
    {
        let received = upstream.received.lock();
        assert_eq!(received[0].path, "/v1/embeddings");
        assert_eq!(received[0].body["model"], "upstream-model");
    }
    let usage = gateway.usage(UsageQuery::default()).unwrap();
    assert_eq!(usage.records[0].kind, "embedding");
    assert_eq!(usage.records[0].input_tokens, Some(12));
    assert_eq!(usage.records[0].output_tokens, Some(0));
    assert!(usage.records[0].estimated_cost.is_some());
    gateway.stop().await.unwrap();
}

#[tokio::test]
async fn embedding_failures_and_model_switch_discard_batches() {
    let upstream = Mock::start(vec![
        Reply::json(503, json!({"error":"offline"})),
        Reply::json(200, json!({"data":[{"index":0,"embedding":[1.0,0.0]}]})),
        Reply::json(200, json!({"data":[{"index":0,"embedding":[1.0,0.0,0.0]}],"usage":{"prompt_tokens":4}})),
    ])
    .await;
    let dir = temp();
    let gateway = service(&dir);
    let mut cfg = config(vec![provider("p", &upstream.url, ModelProtocol::OpenAi)]);
    let settings = embedding_settings();
    cfg.embedding = Some(settings.clone());
    gateway.save(cfg, vec![]).unwrap();
    assert!(gateway.embed(&settings, &["text".into()]).await.is_err());
    assert!(gateway.embed(&settings, &["text".into()]).await.is_err());
    assert_eq!(gateway.embed(&settings, &["text".into()]).await.unwrap(), vec![vec![1.0, 0.0, 0.0]]);
    let mut cfg = gateway.snapshot().unwrap().config;
    cfg.embedding.as_mut().unwrap().dimensions = 2;
    gateway.save(cfg, vec![]).unwrap();
    assert!(gateway.embed(&settings, &["text".into()]).await.is_err());
    assert_eq!(upstream.received.lock().len(), 3, "stale snapshots must not send text");
    let usage = gateway.usage(UsageQuery::default()).unwrap();
    assert_eq!(usage.summary.failures, 2);
    assert!(usage.records.iter().all(|r| r.kind == "embedding"));
}

#[test]
fn embedding_consent_and_local_only_are_enforced() {
    let mut cfg = config(vec![provider("p", "https://example.com/v1", ModelProtocol::OpenAi)]);
    cfg.embedding = Some(embedding_settings());
    assert!(config::validate(&cfg).is_err(), "local-only refuses remote host");
    cfg.providers[0].base_url = "http://127.0.0.1:11434/v1".into();
    assert!(config::validate(&cfg).is_ok());
    cfg.embedding.as_mut().unwrap().consent = false;
    assert!(config::validate(&cfg).is_err());
    cfg.embedding = None;
    assert!(config::validate(&cfg).is_ok());
}

#[tokio::test]
async fn embedding_model_change_discards_inflight_response() {
    let mut reply =
        Reply::json(200, json!({"data":[{"index":0,"embedding":[1.0,0.0,0.0]}],"usage":{"prompt_tokens":1}}));
    reply.delay = Duration::from_millis(100);
    let upstream = Mock::start(vec![reply]).await;
    let dir = temp();
    let gateway = service(&dir);
    let mut cfg = config(vec![provider("p", &upstream.url, ModelProtocol::OpenAi)]);
    let settings = embedding_settings();
    cfg.embedding = Some(settings.clone());
    gateway.save(cfg, vec![]).unwrap();
    let service = gateway.clone();
    let request = tokio::spawn(async move { service.embed(&settings, &["text".into()]).await });
    tokio::time::timeout(Duration::from_secs(2), async {
        while upstream.received.lock().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let mut cfg = gateway.snapshot().unwrap().config;
    cfg.embedding = None;
    gateway.save(cfg, vec![]).unwrap();
    assert!(request.await.unwrap().is_err(), "revoked consent discards an in-flight vector batch");
}

#[test]
fn legacy_multi_cursor_providers_are_migrated_on_load_and_secrets_cleaned_up() {
    let dir = temp();
    let root = dir.path().join("config/ide-gateway");
    let legacy_gen = uuid::Uuid::new_v4().to_string();
    let saved_dir = root.join(&legacy_gen);
    std::fs::create_dir_all(&saved_dir).unwrap();

    let esc = provider("esc", "https://example.com/v1", ModelProtocol::OpenAi);
    let c1 = provider("c1", cursor::CURSOR_BASE_URL, ModelProtocol::OpenAi);
    let c9 = provider("cursor-9", cursor::CURSOR_BASE_URL, ModelProtocol::OpenAi);
    let c29 = provider("cursor-29", cursor::CURSOR_BASE_URL, ModelProtocol::OpenAi);
    let cfg = GatewayConfig {
        revision: 25,
        providers: vec![esc, c1, c9, c29],
        routes: vec![
            ModelRoute {
                id: "balanced-cursor".into(),
                name: "Balanced Cursor".into(),
                enabled: true,
                strategy: RouteStrategy::RoundRobin,
                targets: vec![
                    RouteTarget { provider_id: "cursor-29".into(), model: "upstream-model".into(), weight: 1 },
                    RouteTarget { provider_id: "cursor-9".into(), model: "upstream-model".into(), weight: 1 },
                ],
            },
            ModelRoute {
                id: "cursor-only-c1".into(),
                name: "Old C1 Route".into(),
                enabled: true,
                strategy: RouteStrategy::Priority,
                targets: vec![RouteTarget { provider_id: "c1".into(), model: "upstream-model".into(), weight: 1 }],
            },
        ],
        agent_bindings: vec![
            AgentRouteBinding { agent_id: "thought-agent".into(), route_id: "balanced-cursor".into() },
            AgentRouteBinding { agent_id: "codex".into(), route_id: "cursor-only-c1".into() },
        ],
        settings: GatewaySettings { port: unused_port(), timeout_seconds: 30, ..Default::default() },
        embedding: Some(EmbeddingSettings {
            provider_id: "c1".into(),
            model: "upstream-model".into(),
            dimensions: 3,
            local_only: false,
            consent: true,
        }),
    };
    config::atomic_json(&saved_dir.join("config.json"), &cfg).unwrap();
    config::atomic_json(
        &saved_dir.join("secrets.json"),
        &json!({
            "esc": "esc-key",
            "c1": "cursor-token-1",
            "cursor-9": "cursor-token-9",
            "cursor-29": "cursor-token-29",
        }),
    )
    .unwrap();
    config::atomic_json(&root.join("current.json"), &json!({"version": 1, "generation": legacy_gen})).unwrap();

    let gateway = service(&dir);
    let snap = gateway.snapshot().unwrap();
    assert!(snap.status.error.is_none(), "expected clean migration, got {:?}", snap.status.error);
    assert_eq!(snap.config.revision, 25);

    let provider_ids: Vec<&str> = snap.config.providers.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(provider_ids, vec!["esc", "cursor-29"]);
    assert!(snap.config.providers.iter().all(|p| p.has_api_key));

    assert_eq!(snap.config.routes.len(), 1);
    assert_eq!(snap.config.routes[0].id, "balanced-cursor");
    assert_eq!(snap.config.routes[0].targets.len(), 1);
    assert_eq!(snap.config.routes[0].targets[0].provider_id, "cursor-29");

    assert_eq!(snap.config.agent_bindings.len(), 1);
    assert_eq!(snap.config.agent_bindings[0].agent_id, "thought-agent");
    assert_eq!(snap.config.agent_bindings[0].route_id, "balanced-cursor");
    assert!(snap.config.embedding.is_none());

    // The migrated generation was committed to disk and the old multi-cursor generation removed.
    let manifest: Value = config::read_json(&root.join("current.json")).unwrap();
    assert_ne!(manifest["generation"].as_str().unwrap(), legacy_gen);
    assert!(!saved_dir.exists());

    // Attempting to save two Cursor providers is still strictly rejected.
    let mut invalid = snap.config.clone();
    invalid.providers.push(provider("cursor-extra", cursor::CURSOR_BASE_URL, ModelProtocol::OpenAi));
    let err = gateway.save(invalid, vec![]).unwrap_err();
    assert!(err.message.contains("only one Cursor provider"), "unexpected error: {}", err.message);

    // Unbinding the remaining Cursor provider succeeds and allows binding a fresh Cursor account.
    let mut unbound = snap.config.clone();
    unbound.agent_bindings.clear();
    unbound.routes.clear();
    unbound.providers.retain(|p| p.id != "cursor-29");
    let after_unbind = gateway.save(unbound, vec![]).unwrap();
    assert_eq!(after_unbind.config.revision, 26);
    assert_eq!(after_unbind.config.providers.len(), 1);
    let started = gateway.cursor_login_start(false).unwrap();
    gateway.cursor_login_cancel(&started.session_id);
}

#[test]
fn legacy_multi_kiro_providers_are_migrated_on_load() {
    let dir = temp();
    let root = dir.path().join("config/ide-gateway");
    let legacy_gen = uuid::Uuid::new_v4().to_string();
    let saved_dir = root.join(&legacy_gen);
    std::fs::create_dir_all(&saved_dir).unwrap();

    let mut k1 = provider("k1", kiro::KIRO_BASE_URL, ModelProtocol::OpenAi);
    k1.enabled = false;
    let k2 = provider("k2", kiro::KIRO_BASE_URL, ModelProtocol::OpenAi);
    let cfg = GatewayConfig {
        revision: 4,
        providers: vec![k1, k2],
        settings: GatewaySettings { port: unused_port(), timeout_seconds: 30, ..Default::default() },
        ..Default::default()
    };
    config::atomic_json(&saved_dir.join("config.json"), &cfg).unwrap();
    config::atomic_json(&saved_dir.join("secrets.json"), &json!({})).unwrap();
    config::atomic_json(&root.join("current.json"), &json!({"version": 1, "generation": legacy_gen})).unwrap();

    let gateway = service(&dir);
    let snap = gateway.snapshot().unwrap();
    assert!(snap.status.error.is_none(), "expected clean migration, got {:?}", snap.status.error);
    let provider_ids: Vec<&str> = snap.config.providers.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(provider_ids, vec!["k2"]);
    assert!(!saved_dir.exists());
}

#[test]
fn gateway_independent_proxy_validates_normalizes_persists_and_rebuilds_client() {
    let dir = TempDir::new().unwrap();
    let gateway = service(&dir);
    let mut cfg = gateway.snapshot().unwrap().config;

    // Empty custom proxy URL is rejected.
    cfg.settings.proxy = GatewayProxyConfig {
        mode: GatewayProxyMode::Custom,
        url: "   ".into(),
        no_proxy: String::new(),
    };
    assert!(gateway.save(cfg.clone(), vec![]).is_err());

    // Scheme-less custom proxy URL is normalized to http:// and persisted trimmed.
    cfg.settings.proxy = GatewayProxyConfig {
        mode: GatewayProxyMode::Custom,
        url: "  127.0.0.1:7890  ".into(),
        no_proxy: " localhost, .corp.internal ".into(),
    };
    assert_eq!(cfg.settings.proxy.normalized_url().unwrap(), "http://127.0.0.1:7890");
    let saved = gateway.save(cfg, vec![]).unwrap();
    assert_eq!(saved.config.settings.proxy.mode, GatewayProxyMode::Custom);
    assert_eq!(saved.config.settings.proxy.url, "127.0.0.1:7890");
    assert_eq!(saved.config.settings.proxy.no_proxy, "localhost, .corp.internal");
    assert!(gateway.client().is_ok());

    // Direct override bypasses Gateway's custom proxy without error.
    let direct = GatewayProxyConfig { mode: GatewayProxyMode::Direct, ..Default::default() };
    assert!(gateway.client_for(Some(&direct)).is_ok());

    // Reloaded service retains saved proxy settings.
    let reloaded = service(&dir);
    let snap = reloaded.snapshot().unwrap();
    assert_eq!(snap.config.settings.proxy.mode, GatewayProxyMode::Custom);
    assert_eq!(snap.config.settings.proxy.url, "127.0.0.1:7890");
}

#[tokio::test]
async fn start_internal_binds_ephemeral_port_without_exposing_base_url() {
    let dir = TempDir::new().unwrap();
    let gateway = service(&dir);
    let status = gateway.start_internal().await.unwrap();
    assert!(status.running);
    assert!(status.base_url.is_none(), "internal start must not expose base_url in status");
    let internal = gateway.internal_base_url().expect("internal_base_url must be available for bound agents");
    assert!(internal.starts_with("http://127.0.0.1:"));
    let port: u16 = internal.strip_prefix("http://127.0.0.1:").unwrap().parse().unwrap();
    assert!(port > 0);
    let stopped = gateway.stop().await.unwrap();
    assert!(!stopped.running);
    assert!(gateway.internal_base_url().is_none());
}

