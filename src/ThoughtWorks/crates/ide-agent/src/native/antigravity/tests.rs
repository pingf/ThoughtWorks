use super::*;
use crate::native::antigravity::quota::{
    AutoFetchPlan, QUOTA_BACKOFF_STEPS, QUOTA_BLOCKED_COOLDOWN, QUOTA_CACHE_TTL, QuotaTracker,
    build_quota_command_with, failure_cooldown, is_blocked_error, limits_update_value, parse_rfc3339_ms,
    parse_usage_json,
};
use std::time::Instant;

#[test]
fn parses_rfc3339_timestamps_to_epoch_ms() {
    assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:00Z"), Some(0.0));
    assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:01.25Z"), Some(1250.0));
    assert_eq!(parse_rfc3339_ms("2026-11-20T10:35:39Z"), Some(1_795_170_939_000.0));
    assert_eq!(parse_rfc3339_ms("2026-11-20T18:35:39+08:00"), Some(1_795_170_939_000.0));
    assert_eq!(parse_rfc3339_ms("not-a-date"), None);
    assert_eq!(parse_rfc3339_ms("2026-02-30T00:00:00Z"), None);
}

#[test]
fn parses_agy_usage_json_buckets() {
    let raw = r#"
⠋ Fetching...
{"conversation_id":"","status":"SUCCESS","command":{"name":"usage","data":{"groups":[{"name":"Gemini Models","buckets":[{"id":"gemini-weekly","name":"Weekly Limit Remaining","window":"weekly","remaining_fraction":0.9376,"reset_time":"2026-11-25T00:42:15Z"},{"id":"gemini-5h","name":"Five Hour Limit Remaining","window":"5h","remaining_fraction":0.9573,"reset_time":"2026-11-20T10:35:39Z"}]},{"name":"Claude and GPT models","buckets":[{"id":"3p-weekly","name":"Weekly Limit Remaining","window":"weekly","remaining_fraction":1,"reset_time":"2026-11-27T07:53:56Z"},{"id":"3p-5h","name":"Five Hour Limit Remaining","window":"5h","remaining_fraction":0.25,"reset_time":"2026-11-20T12:53:56Z"}]}]}}}
"#;
    let limits = parse_usage_json(raw).unwrap();
    assert_eq!(limits.len(), 4);
    assert_eq!(limits[0].window, "antigravity_gemini_weekly");
    assert!((limits[0].used_percent - 6.24).abs() < 0.01);
    assert_eq!(limits[0].resets_ms, parse_rfc3339_ms("2026-11-25T00:42:15Z"));
    assert_eq!(limits[1].window, "antigravity_gemini_5h");
    assert!((limits[1].used_percent - 4.27).abs() < 0.01);
    assert_eq!(limits[2].window, "antigravity_3p_weekly");
    assert_eq!(limits[2].used_percent, 0.0);
    assert_eq!(limits[3].window, "antigravity_3p_5h");
    assert_eq!(limits[3].used_percent, 75.0);

    let update = limits_update_value(&limits);
    assert_eq!(update["sessionUpdate"], crate::LIMITS_UPDATE);
    assert_eq!(update["limits"].as_array().unwrap().len(), 4);
}

#[test]
fn enhances_initialize_system_prompt_capability() {
    let mut init = json!({
        "protocolVersion": 1,
        "agentCapabilities": {
            "sessionCapabilities": { "resume": {} },
            "_meta": { "antigravity": { "tier": true, "systemPrompt": { "append": true } } }
        }
    });
    enhance_initialize_capabilities(&mut init);
    assert!(init.pointer("/agentCapabilities/sessionCapabilities/systemPrompt").is_some());
}

#[test]
fn parses_auth_methods_from_initialize() {
    let init = json!({
        "authMethods": [
            { "id": "oauth-personal", "name": "Log in with Google", "description": "Google account" },
            { "id": "gemini-api-key", "name": "Gemini API key" }
        ]
    });
    let methods = parse_auth_methods(&init);
    assert_eq!(methods.len(), 2);
    assert_eq!(methods[0].id, "oauth-personal");
    assert_eq!(methods[0].name, "Log in with Google");
    assert_eq!(methods[0].description.as_deref(), Some("Google account"));
    assert_eq!(methods[1].id, "gemini-api-key");
}

#[tokio::test]
#[ignore = "requires a locally installed and authenticated `agy` CLI"]
async fn live_agy_cli_auth_status_and_quota() {
    let spec = crate::provider::builtin_spec("antigravity").expect("antigravity built-in provider");
    let cwd = std::env::current_dir().unwrap();
    let status = auth_status(&spec, &cwd).await.expect("live auth_status");
    assert_eq!(status.provider, "antigravity");
    assert!(status.authenticated, "expected local agy CLI to be authenticated: {status:?}");
    assert!(status.version.is_some(), "expected agy version");
    assert!(status.methods.iter().any(|m| m.id == "oauth-personal"), "expected oauth-personal auth method");
    let limits = refresh_quota(&spec, &cwd).await.expect("live refresh_quota");
    assert!(!limits.is_empty(), "expected live quota limits from agy --print /usage");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires a locally installed and authenticated `agy` CLI"]
async fn live_agy_shim_prompt_completes_cleanly() {
    let spec = crate::provider::builtin_spec("antigravity")
        .expect("antigravity built-in provider")
        .resolve_for_launch(&std::env::current_dir().unwrap());
    let cwd = std::env::current_dir().unwrap();
    let updates: Arc<Mutex<Vec<String>>> = Arc::default();
    struct Collector(Arc<Mutex<Vec<String>>>);
    impl Handler for Collector {
        fn on_notification(&self, method: &str, params: Value) {
            if method == "session/update" {
                let kind = params
                    .pointer("/update/sessionUpdate")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_owned();
                self.0.lock().push(kind);
            }
        }
        fn on_request(&self, method: &str, _: Value) -> Result<Value, (i64, String)> {
            Err((codes::METHOD_NOT_FOUND, format!("unexpected request {method}")))
        }
    }
    let peer = connect(&spec, &cwd, Arc::new(Collector(updates.clone())), Box::new(|_| {})).expect("connect");
    let _init: Value = peer
        .request("initialize", crate::acp::initialize_params(&crate::client_info()), None)
        .await
        .expect("initialize");
    let created: Value = peer
        .request("session/new", json!({ "cwd": cwd.to_string_lossy(), "mcpServers": [] }), None)
        .await
        .expect("session/new");
    let sid = created["sessionId"].as_str().expect("sessionId").to_owned();
    let res: Value = tokio::time::timeout(
        Duration::from_secs(30),
        peer.request(
            "session/prompt",
            json!({ "sessionId": sid, "prompt": [{ "type": "text", "text": "Reply with just OK" }] }),
            None,
        ),
    )
    .await
    .expect("session/prompt timed out")
    .expect("session/prompt failed");
    assert_eq!(res.get("stopReason").and_then(Value::as_str), Some("end_turn"));
    peer.kill();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires a locally installed and authenticated `agy` CLI"]
async fn live_agy_shim_permission_and_prompt_completes() {
    let spec = crate::provider::builtin_spec("antigravity")
        .expect("antigravity built-in provider")
        .resolve_for_launch(&std::env::current_dir().unwrap());
    let cwd = std::env::temp_dir();
    struct AutoAllow;
    impl Handler for AutoAllow {
        fn on_notification(&self, _method: &str, _params: Value) {}
        fn on_request(&self, method: &str, params: Value) -> Result<Value, (i64, String)> {
            if method == "session/request_permission" {
                let opt = params
                    .get("options")
                    .and_then(Value::as_array)
                    .and_then(|arr| arr.iter().find(|o| o.get("kind").and_then(Value::as_str).is_some_and(|k| k.contains("allow"))).or_else(|| arr.first()))
                    .and_then(|o| o.get("optionId"))
                    .and_then(Value::as_str)
                    .unwrap_or("allow")
                    .to_owned();
                return Ok(json!({ "outcome": { "outcome": "selected", "optionId": opt } }));
            }
            Err((codes::METHOD_NOT_FOUND, format!("unexpected request {method}")))
        }
    }
    let peer = connect(&spec, &cwd, Arc::new(AutoAllow), Box::new(|_| {})).expect("connect");
    let _init: Value = peer
        .request("initialize", crate::acp::initialize_params(&crate::client_info()), None)
        .await
        .expect("initialize");
    let created: Value = peer
        .request("session/new", json!({ "cwd": cwd.to_string_lossy(), "mcpServers": [] }), None)
        .await
        .expect("session/new");
    let sid = created["sessionId"].as_str().expect("sessionId").to_owned();
    let res: Value = tokio::time::timeout(
        Duration::from_secs(45),
        peer.request(
            "session/prompt",
            json!({ "sessionId": sid, "prompt": [{ "type": "text", "text": "Run the shell command `echo shim_perm_ok` and tell me the output." }] }),
            None,
        ),
    )
    .await
    .expect("session/prompt timed out")
    .expect("session/prompt failed");
    assert_eq!(res.get("stopReason").and_then(Value::as_str), Some("end_turn"));
    peer.kill();
}

#[test]
fn inject_allow_all_adds_and_updates_without_duplicating() {
    let mut opts = vec![json!({
        "id": "mode",
        "name": "Mode",
        "category": "mode",
        "currentValue": "code",
        "options": [{ "value": "code", "name": "Code" }]
    })];
    inject_allow_all_option(&mut opts, false);
    assert_eq!(opts.len(), 2);
    assert_eq!(opts[1]["id"], "allow_all");
    assert_eq!(opts[1]["category"], "permissions");
    assert_eq!(opts[1]["currentValue"], "off");

    inject_allow_all_option(&mut opts, true);
    assert_eq!(opts.len(), 2);
    assert_eq!(opts[1]["currentValue"], "on");
}

#[test]
fn pick_allow_option_id_prefers_allow_always_then_allow_once() {
    let both = json!({
        "options": [
            { "optionId": "reject", "kind": "reject_once" },
            { "optionId": "once", "kind": "allow_once" },
            { "optionId": "always", "kind": "allow_always" }
        ]
    });
    assert_eq!(pick_allow_option_id(&both).as_deref(), Some("always"));

    let once_only = json!({
        "options": [
            { "optionId": "reject", "kind": "reject_once" },
            { "optionId": "once", "kind": "allow_once" }
        ]
    });
    assert_eq!(pick_allow_option_id(&once_only).as_deref(), Some("once"));
}

#[tokio::test]
async fn shim_current_env_reads_live_proxy_updates() {
    let dynamic_env = Arc::new(Mutex::new(vec![(
        crate::AGENT_PROXY_ENV.to_owned(),
        "http://127.0.0.1:7890".to_owned(),
    )]));
    let reader = dynamic_env.clone();
    let shim = AntigravityShim {
        runtime: tokio::runtime::Handle::current(),
        program: "agy".into(),
        env: vec![(crate::AGENT_PROXY_ENV.to_owned(), "http://stale:1111".to_owned())],
        live_env: Some(Arc::new(move || reader.lock().clone())),
        cwd: PathBuf::from("."),
        child: OnceLock::new(),
        client: OnceLock::new(),
        allow_all: Mutex::new(HashMap::new()),
        last_config_options: Mutex::new(HashMap::new()),
        active_session_id: Mutex::new(None),
    };
    assert_eq!(
        shim.current_env(),
        vec![(crate::AGENT_PROXY_ENV.to_owned(), "http://127.0.0.1:7890".to_owned())]
    );
    *dynamic_env.lock() = vec![(crate::AGENT_PROXY_ENV.to_owned(), "socks5h://127.0.0.1:23897".to_owned())];
    assert_eq!(
        shim.current_env(),
        vec![(crate::AGENT_PROXY_ENV.to_owned(), "socks5h://127.0.0.1:23897".to_owned())]
    );
}

#[test]
fn quota_tracker_caches_success_and_dedups_in_flight() {
    let mut tracker = QuotaTracker::default();
    let key = ("agy".to_owned(), "inherit".to_owned());
    let t0 = Instant::now();

    let generation = match tracker.plan_auto_fetch(key.clone(), t0) {
        AutoFetchPlan::Fetch(g) => g,
        other => panic!("expected Fetch, got {other:?}"),
    };
    // Concurrent auto fetch for same key is deduplicated.
    assert_eq!(tracker.plan_auto_fetch(key.clone(), t0), AutoFetchPlan::SkipInFlight);

    let sample = vec![AgentLimit {
        window: "antigravity_gemini_5h".into(),
        used_percent: 12.5,
        resets_ms: None,
    }];
    tracker.record_result(generation, t0, &Ok(sample.clone()));
    assert_eq!(tracker.cached_limits(&key), sample);

    // Within TTL, auto fetch returns cached limits without spawning a child process.
    assert_eq!(
        tracker.plan_auto_fetch(key.clone(), t0 + Duration::from_secs(60)),
        AutoFetchPlan::UseCached(sample)
    );

    // Once TTL expires, auto fetch proceeds again.
    assert!(matches!(
        tracker.plan_auto_fetch(key, t0 + QUOTA_CACHE_TTL + Duration::from_secs(1)),
        AutoFetchPlan::Fetch(_)
    ));
}

#[test]
fn quota_tracker_backs_off_transient_errors_and_circuit_breaks_eligibility_blocks() {
    assert!(is_blocked_error(
        "Eligibility check failed: Your current account is not eligible for Antigravity, because it is not currently available in your location."
    ));
    assert!(!is_blocked_error("Timed out fetching Antigravity usage quota"));
    assert_eq!(failure_cooldown("Eligibility check failed", 1), QUOTA_BLOCKED_COOLDOWN);
    assert_eq!(failure_cooldown("timeout", 1), QUOTA_BACKOFF_STEPS[0]);
    assert_eq!(failure_cooldown("timeout", 2), QUOTA_BACKOFF_STEPS[1]);
    assert_eq!(failure_cooldown("timeout", 3), QUOTA_BACKOFF_STEPS[2]);
    assert_eq!(failure_cooldown("timeout", 9), QUOTA_BACKOFF_STEPS[2]);

    let mut tracker = QuotaTracker::default();
    let key = ("agy".to_owned(), "custom:http://127.0.0.1:23897|localhost".to_owned());
    let t0 = Instant::now();

    let g1 = match tracker.plan_auto_fetch(key.clone(), t0) {
        AutoFetchPlan::Fetch(g) => g,
        other => panic!("expected Fetch, got {other:?}"),
    };
    tracker.record_result(
        g1,
        t0,
        &Err("Eligibility check failed: not currently available in your location.".into()),
    );

    // Auto fetch is suppressed during the 10-minute blocked cooldown.
    assert!(matches!(
        tracker.plan_auto_fetch(key.clone(), t0 + Duration::from_secs(300)),
        AutoFetchPlan::SkipCooldown { .. }
    ));

    // Manual refresh always bypasses cooldown.
    let g_manual = tracker.begin_manual_fetch(key.clone());
    assert_eq!(g_manual, g1);

    // Clearing in-flight (e.g. cancelled manual fetch) unlocks subsequent plans.
    tracker.clear_in_flight(g_manual);
    assert!(matches!(tracker.plan_auto_fetch(key.clone(), t0 + Duration::from_secs(301)), AutoFetchPlan::Fetch(_)));

    // Changing proxy fingerprint immediately resets cache and cooldown.
    let new_key = ("agy".to_owned(), "custom:http://127.0.0.1:7890|localhost".to_owned());
    let g_new = match tracker.plan_auto_fetch(new_key.clone(), t0 + Duration::from_secs(302)) {
        AutoFetchPlan::Fetch(g) => g,
        other => panic!("expected Fetch after proxy change, got {other:?}"),
    };
    assert_ne!(g_new, g1);
    // Stale result from old generation is ignored and does not poison the new key.
    tracker.record_result(g1, t0 + Duration::from_secs(303), &Err("stale failure".into()));
    tracker.clear_in_flight(g_new);
    assert!(matches!(
        tracker.plan_auto_fetch(new_key, t0 + Duration::from_secs(304)),
        AutoFetchPlan::Fetch(_)
    ));
}

#[test]
fn parses_antigravity_stderr_api_errors_into_retry_updates() {
    let eof_line = r#"API error (attempt 1): request failed: Post "https://daily-cloudcode-pa.googleapis.com/v1internal:streamGenerateContent?alt=sse": EOF"#;
    let parsed = parse_retry_from_stderr(eof_line).expect("API error EOF should parse");
    assert_eq!(parsed["sessionUpdate"], crate::RETRY_UPDATE);
    assert_eq!(parsed["attempt"], 1);
    assert_eq!(parsed["retryDelayMs"], 0);
    assert_eq!(parsed["error"], "EOF");

    let backoff_line = "API error (attempt 2/5): 503 Service Unavailable, retrying in 4s";
    let parsed = parse_retry_from_stderr(backoff_line).expect("retry backoff should parse");
    assert_eq!(parsed["attempt"], 2);
    assert_eq!(parsed["maxRetries"], 5);
    assert_eq!(parsed["retryDelayMs"], 4000);

    let ms_line = "Upstream stream dropped, retrying in 1500ms (attempt 3 of 10)";
    let parsed = parse_retry_from_stderr(ms_line).expect("ms backoff should parse");
    assert_eq!(parsed["attempt"], 3);
    assert_eq!(parsed["maxRetries"], 10);
    assert_eq!(parsed["retryDelayMs"], 1500);

    assert!(parse_retry_from_stderr("normal startup info: listening on stdio").is_none());
}

#[test]
fn quota_command_injects_inline_proxy_vars_when_proxy_is_configured() {
    use ide_core::proxy_settings::{ProxyKind, ProxyMode, ProxySettings, ScopedProxySettings};
    use std::ffi::OsStr;

    let cwd = Path::new(".");
    let cmd_args = |cmd: &std::process::Command| -> Vec<String> {
        cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect()
    };
    let cmd_envs = |cmd: &std::process::Command| -> HashMap<String, Option<String>> {
        cmd.get_envs()
            .filter_map(|(k, v)| Some((k.to_str()?.to_owned(), v.and_then(OsStr::to_str).map(str::to_owned))))
            .collect()
    };

    // 1. Per-agent proxy (with credentials): injected ahead of `agy` and redacted in display_command.
    let agent_env = vec![(crate::AGENT_PROXY_ENV.into(), "http://user:secret@127.0.0.1:7890".into())];
    let built = build_quota_command_with("agy", &agent_env, &[], false, cwd, &ProxySettings::default()).unwrap();
    assert_eq!(
        built.display_command,
        "ALL_PROXY=http://127.0.0.1:7890 HTTPS_PROXY=http://127.0.0.1:7890 HTTP_PROXY=http://127.0.0.1:7890 GRPC_PROXY=http://127.0.0.1:7890 agy --print /usage --output-format json --print-timeout 15s"
    );
    assert!(!built.display_command.contains("secret"));
    #[cfg(unix)]
    assert_eq!(
        cmd_args(&built.command),
        vec![
            "ALL_PROXY=http://user:secret@127.0.0.1:7890",
            "HTTPS_PROXY=http://user:secret@127.0.0.1:7890",
            "HTTP_PROXY=http://user:secret@127.0.0.1:7890",
            "GRPC_PROXY=http://user:secret@127.0.0.1:7890",
            "agy",
            "--print",
            "/usage",
            "--output-format",
            "json",
            "--print-timeout",
            "15s",
        ]
    );
    let envs = cmd_envs(&built.command);
    for key in ["ALL_PROXY", "HTTPS_PROXY", "HTTP_PROXY", "GRPC_PROXY"] {
        assert_eq!(envs.get(key), Some(&Some("http://user:secret@127.0.0.1:7890".into())));
    }

    // 2. IDE Settings Agent-scope manual proxy: injects all four proxy vars ahead of `agy`.
    let mut settings = ProxySettings::default();
    settings.agent = ScopedProxySettings {
        use_global: false,
        mode: ProxyMode::Manual,
        kind: ProxyKind::Socks,
        host: "127.0.0.1".into(),
        port: 10808,
        ..Default::default()
    };
    let scoped = build_quota_command_with("agy", &[], &[], false, cwd, &settings).unwrap();
    assert_eq!(
        scoped.display_command,
        "ALL_PROXY=socks5h://127.0.0.1:10808 HTTPS_PROXY=socks5h://127.0.0.1:10808 HTTP_PROXY=socks5h://127.0.0.1:10808 GRPC_PROXY=socks5h://127.0.0.1:10808 agy --print /usage --output-format json --print-timeout 15s"
    );
    #[cfg(unix)]
    assert_eq!(
        cmd_args(&scoped.command)[..5],
        [
            "ALL_PROXY=socks5h://127.0.0.1:10808",
            "HTTPS_PROXY=socks5h://127.0.0.1:10808",
            "HTTP_PROXY=socks5h://127.0.0.1:10808",
            "GRPC_PROXY=socks5h://127.0.0.1:10808",
            "agy",
        ]
    );

    // 3. Single explicit HTTPS_PROXY in agent env under Auto mode: promotes to all four proxy vars.
    let single_env = vec![("HTTPS_PROXY".into(), "http://127.0.0.1:23897".into())];
    let promoted = build_quota_command_with("agy", &single_env, &[], false, cwd, &ProxySettings::default()).unwrap();
    #[cfg(unix)]
    assert_eq!(
        cmd_args(&promoted.command)[..5],
        [
            "ALL_PROXY=http://127.0.0.1:23897",
            "HTTPS_PROXY=http://127.0.0.1:23897",
            "HTTP_PROXY=http://127.0.0.1:23897",
            "GRPC_PROXY=http://127.0.0.1:23897",
            "agy",
        ]
    );
    let penvs = cmd_envs(&promoted.command);
    assert_eq!(penvs.get("GRPC_PROXY"), Some(&Some("http://127.0.0.1:23897".into())));
    assert_eq!(penvs.get("ALL_PROXY"), Some(&Some("http://127.0.0.1:23897".into())));

    // 4. Direct / no proxy: runs `agy` directly without env wrapper.
    let direct_env = vec![(crate::AGENT_PROXY_ENV.into(), "direct".into())];
    let direct = build_quota_command_with("agy", &direct_env, &[], false, cwd, &settings).unwrap();
    assert_eq!(direct.command.get_program(), OsStr::new("agy"));
    assert_eq!(cmd_args(&direct.command), vec!["--print", "/usage", "--output-format", "json", "--print-timeout", "15s"]);
    assert_eq!(direct.display_command, "agy --print /usage --output-format json --print-timeout 15s");

    // 5. Invalid proxy fails closed.
    let invalid = ProxySettings { mode: ProxyMode::Manual, host: "   ".into(), port: 8080, ..Default::default() };
    assert!(build_quota_command_with("agy", &[], &[], false, cwd, &invalid).is_err());
}
