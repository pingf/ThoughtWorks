use super::*;
use crate::usage::{Capture, ResponseKind};

fn event(value: Value) -> String {
    format!("data: {value}\n\n")
}
fn feed(capture: &mut Capture, value: Value) {
    capture.feed(event(value).as_bytes());
}

#[tokio::test]
async fn messages_beta_query_is_forwarded_but_credentials_and_unknown_queries_are_rejected() {
    let mock = Mock::start(vec![Reply::json(200, json!({"type":"message"})); 3]).await;
    let dir = temp();
    let g = service(&dir);
    let mut c = config(vec![provider("p", &mock.url, ModelProtocol::Anthropic)]);
    c.agent_bindings.push(AgentRouteBinding { agent_id: "claude".into(), route_id: "main".into() });
    let base = launch(&g, c).await;
    for path in ["/v1/messages?beta=true", "/agent/claude/v1/messages?beta=true", "/v1/messages?%62eta=tr%75e"] {
        let response = request(&g, &base, path, json!({"model":"main","messages":[]})).await;
        assert_eq!(response.status(), 200, "{path}");
        response.bytes().await.unwrap();
    }
    for received in mock.received.lock().iter() {
        assert!(received.path.ends_with("/v1/messages?beta=true"));
    }
    for query in [
        "beta=false",
        "beta=true&beta=true",
        "beta=true&other=1",
        "alt=sse",
        "key=secret",
        "api_key=secret",
        "access_token=secret",
        "beta=true&%6bey=secret",
    ] {
        assert_eq!(
            request(&g, &base, &format!("/v1/messages?{query}"), json!({"model":"main"})).await.status(),
            400,
            "{query}"
        );
    }
    assert_eq!(request(&g, &base, "/v1/responses?beta=true", json!({"model":"main"})).await.status(), 400);
    assert_eq!(
        client()
            .get(format!("{base}/v1/models?key=secret"))
            .bearer_auth(g.token().unwrap())
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(mock.received.lock().len(), 3);
    g.stop().await.unwrap();
}

#[tokio::test]
async fn google_auth_accepts_only_valid_values_in_every_header_instance() {
    let mock = Mock::start(vec![Reply::json(200, json!({"candidates":[]}))]).await;
    let dir = temp();
    let g = service(&dir);
    g.save(
        config(vec![provider("p", &mock.url, ModelProtocol::Gemini)]),
        vec![ProviderSecretUpdate { provider_id: "p".into(), api_key: "provider-google-secret".into() }],
    )
    .unwrap();
    let base = g.start().await.unwrap().base_url.unwrap();
    let url = format!("{base}/v1/models");
    let token = g.token().unwrap();
    for name in ["authorization", "x-api-key", "x-goog-api-key"] {
        let valid = if name == "authorization" { format!("Bearer {token}") } else { token.clone() };
        assert_eq!(client().get(&url).header(name, &valid).send().await.unwrap().status(), 200);
        assert_eq!(client().get(&url).header(name, &valid).header(name, &valid).send().await.unwrap().status(), 200);
        for (a, b) in [(&*valid, "wrong"), ("wrong", &*valid), (&*valid, "")] {
            assert_eq!(
                client().get(&url).header(name, a).header(name, b).send().await.unwrap().status(),
                401,
                "{name}"
            );
        }
    }
    assert_eq!(
        client()
            .get(&url)
            .bearer_auth(&token)
            .header("x-api-key", &token)
            .header("x-goog-api-key", &token)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    for name in ["authorization", "x-api-key", "x-goog-api-key"] {
        let mut headers = HeaderMap::new();
        headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
        headers.insert("x-api-key", token.parse().unwrap());
        headers.insert("x-goog-api-key", token.parse().unwrap());
        headers.insert(name, "invalid".parse().unwrap());
        assert_eq!(client().get(&url).headers(headers).send().await.unwrap().status(), 401, "{name}");
    }
    let response = client()
        .post(format!("{base}/v1beta/models/main:generateContent"))
        .header("x-goog-api-key", &token)
        .json(&json!({"contents":[]}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    response.bytes().await.unwrap();
    let received = mock.received.lock()[0].clone();
    assert_eq!(received.headers["x-goog-api-key"], "provider-google-secret");
    assert!(received.headers.get("authorization").is_none());
    assert!(received.headers.get("x-api-key").is_none());
    g.stop().await.unwrap();
}

#[tokio::test]
async fn anthropic_interruption_preserves_tokens_without_claiming_final_cost() {
    let start = event(
        json!({"type":"message_start","message":{"usage":{"input_tokens":10,"output_tokens":0,"cache_read_input_tokens":2,"cache_creation_input_tokens":3}}}),
    );
    let stop = event(json!({"type":"message_stop"}));
    let final_usage =
        event(json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":0}}));
    let mut broken = Reply::sse(start.as_bytes(), 64);
    broken.broken = true;
    let mock = Mock::start(vec![
        broken,
        Reply::sse(format!("{start}{stop}").as_bytes(), 64),
        Reply::sse(format!("{start}{final_usage}{stop}").as_bytes(), 64),
    ])
    .await;
    let dir = temp();
    let g = service(&dir);
    let base = launch(&g, config(vec![provider("p", &mock.url, ModelProtocol::Anthropic)])).await;
    let mut seen = std::collections::HashSet::new();
    for index in 0..3 {
        let response = request(&g, &base, "/v1/messages", json!({"model":"main","stream":true})).await;
        assert_eq!(response.status(), 200);
        let bytes = response.bytes().await;
        assert_eq!(bytes.is_err(), index == 0);
        let report = g.usage(UsageQuery::default()).unwrap();
        let row = report.records.iter().find(|r| !seen.contains(&r.id)).unwrap();
        seen.insert(row.id.clone());
        assert_eq!(row.input_tokens, Some(10));
        assert_eq!(row.output_tokens, Some(0));
        assert_eq!(row.cache_read_tokens, Some(2));
        assert_eq!(row.cache_write_tokens, Some(3));
        assert_eq!(row.success, index != 0);
        if index < 2 {
            assert_eq!(row.estimated_cost, None);
        } else {
            assert!((row.estimated_cost.unwrap() - 0.00003).abs() < 1e-12);
        }
    }
    assert_eq!(g.usage(UsageQuery::default()).unwrap().summary.unpriced_attempts, 2);
    g.stop().await.unwrap();
}

#[test]
fn completion_is_endpoint_specific_and_tracks_all_candidates() {
    let mut gemini = Capture::for_response(ResponseKind::Gemini, true, 1);
    feed(&mut gemini, json!({"usageMetadata":{"promptTokenCount":10,"candidatesTokenCount":2}}));
    feed(&mut gemini, json!({"type":"response.completed"}));
    gemini.feed(b"data: [DONE]\n\n");
    assert!(!gemini.stream_complete(), "usage and foreign terminal events do not complete Gemini");
    feed(&mut gemini, json!({"candidates":[{"index":0,"finishReason":"FINISH_REASON_UNSPECIFIED"}]}));
    assert!(!gemini.stream_complete());
    feed(&mut gemini, json!({"candidates":[{"index":0,"finishReason":"STOP"}]}));
    assert!(gemini.stream_complete());

    for kind in [ResponseKind::Chat, ResponseKind::Gemini] {
        let (field, finish) =
            if kind == ResponseKind::Chat { ("choices", "finish_reason") } else { ("candidates", "finishReason") };
        let mut capture = Capture::for_response(kind, true, 2);
        feed(&mut capture, json!({field:[{"index":0, finish:"STOP"}]}));
        assert!(!capture.stream_complete(), "the requested second candidate has not arrived");
        feed(&mut capture, json!({field:[{"index":1}]}));
        capture.feed(b"data: [DONE]\n\n");
        assert!(!capture.stream_complete(), "DONE cannot hide a known unfinished candidate");
        feed(&mut capture, json!({field:[{"index":1, finish:"STOP"}]}));
        assert!(capture.stream_complete());
        feed(&mut capture, json!({field:[{"index":2}]}));
        assert!(!capture.stream_complete(), "new observed candidates must also finish");
        feed(&mut capture, json!({field:[{"index":2, finish:"STOP"}]}));
        assert!(capture.stream_complete());

        let mut observed = Capture::for_response(kind, true, 1);
        feed(&mut observed, json!({field:[{"index":0, finish:"STOP"},{"index":1}]}));
        assert!(!observed.stream_complete(), "all observed candidates matter even without an explicit count");
    }
    let mut responses = Capture::for_response(ResponseKind::Responses, true, 1);
    responses.feed(b"data: [DONE]\n\n");
    feed(&mut responses, json!({"type":"message_stop","choices":[{"index":0,"finish_reason":"stop"}]}));
    assert!(!responses.stream_complete());
    responses.feed(b"event: response.completed\ndata: {\"response\":{\"status\":\"completed\"}}\n\n");
    assert!(responses.stream_complete());
    let mut messages = Capture::for_response(ResponseKind::Messages, true, 1);
    feed(&mut messages, json!({"type":"response.completed"}));
    assert!(!messages.stream_complete());
    messages.feed(b"event: message_stop\ndata: {}\n\n");
    assert!(messages.stream_complete());
}

#[tokio::test]
async fn candidate_count_and_finish_tracking_reach_the_ledger_without_retry() {
    for protocol in [ModelProtocol::OpenAi, ModelProtocol::Gemini] {
        let (path, body, field, finish) = if protocol == ModelProtocol::OpenAi {
            ("/v1/chat/completions", json!({"model":"main","stream":true,"n":2}), "choices", "finish_reason")
        } else {
            (
                "/v1beta/models/main:streamGenerateContent",
                json!({"contents":[],"generationConfig":{"candidateCount":2}}),
                "candidates",
                "finishReason",
            )
        };
        let first = event(json!({field:[{"index":0, finish:"STOP"}]}));
        let pending = event(json!({field:[{"index":1}]}));
        let finished = event(json!({field:[{"index":1, finish:"STOP"}]}));
        let bodies = [first.clone(), format!("{first}{pending}"), format!("{first}{pending}{finished}")];
        let mock = Mock::start(bodies.iter().map(|s| Reply::sse(s.as_bytes(), 17)).collect()).await;
        let backup = Mock::start(vec![success()]).await;
        let dir = temp();
        let g = service(&dir);
        let base =
            launch(&g, config(vec![provider("a", &mock.url, protocol), provider("b", &backup.url, protocol)])).await;
        let mut seen = std::collections::HashSet::new();
        for (index, bytes) in bodies.iter().enumerate() {
            let response = request(&g, &base, path, body.clone()).await;
            assert_eq!(response.status(), 200);
            assert_eq!(response.text().await.unwrap(), *bytes);
            let report = g.usage(UsageQuery::default()).unwrap();
            let row = report.records.iter().find(|r| !seen.contains(&r.id)).unwrap();
            seen.insert(row.id.clone());
            assert_eq!(row.success, index == 2);
            assert!(row.final_attempt);
        }
        assert!(backup.received.lock().is_empty());
        let report = g.usage(UsageQuery::default()).unwrap();
        assert_eq!(report.summary.attempts, 3);
        assert_eq!(report.summary.failures, 2);
        g.stop().await.unwrap();
    }
}

#[tokio::test]
async fn responses_http_200_failed_and_incomplete_match_sse_failure_accounting() {
    let mut replies = Vec::new();
    for status in ["incomplete", "failed"] {
        let response = json!({"id":"r","object":"response","status":status,"error":null,"output":[],"usage":{"input_tokens":10,"output_tokens":2}});
        replies.push(Reply::json(200, response.clone()));
        replies
            .push(Reply::sse(event(json!({"type":format!("response.{status}"),"response":response})).as_bytes(), 64));
    }
    let mock = Mock::start(replies).await;
    let backup = Mock::start(vec![success()]).await;
    let dir = temp();
    let g = service(&dir);
    let base = launch(
        &g,
        config(vec![
            provider("a", &mock.url, ModelProtocol::OpenAi),
            provider("b", &backup.url, ModelProtocol::OpenAi),
        ]),
    )
    .await;
    for stream in [false, true, false, true] {
        let response = request(&g, &base, "/v1/responses", json!({"model":"main","stream":stream})).await;
        assert_eq!(response.status(), 200);
        let body = response.text().await.unwrap();
        assert!(body.contains("incomplete") || body.contains("failed"));
    }
    let report = g.usage(UsageQuery::default()).unwrap();
    assert_eq!(report.summary.requests, 4);
    assert_eq!(report.summary.attempts, 4);
    assert_eq!(report.summary.failures, 4);
    assert!(report.records.iter().all(|r| r.status == 200 && !r.success && r.final_attempt));
    assert!(backup.received.lock().is_empty());
    g.stop().await.unwrap();
}

#[test]
fn anthropic_one_hour_cache_write_requires_an_independent_price() {
    for aggregate in [false, true] {
        for hour in [0, 7] {
            let mut u = json!({"input_tokens":10,"output_tokens":2,"cache_creation":{"ephemeral_5m_input_tokens":3,"ephemeral_1h_input_tokens":hour}});
            if aggregate {
                u["cache_creation_input_tokens"] = json!(3 + hour);
            }
            let mut capture = Capture::for_response(ResponseKind::Messages, false, 1);
            capture.feed(serde_json::to_string(&json!({"type":"message","usage":u})).unwrap().as_bytes());
            capture.finish();
            assert_eq!(capture.tokens.write, Some(3 + hour));
            assert_eq!(capture.cost(&model("m")).is_none(), hour > 0);
            if hour == 0 {
                assert!((capture.cost(&model("m")).unwrap() - 0.000037).abs() < 1e-12);
            }
        }
    }
    let mut capture = Capture::for_response(ResponseKind::Messages, true, 1);
    feed(
        &mut capture,
        json!({"type":"message_start","message":{"usage":{"input_tokens":10,"output_tokens":0,"cache_creation_input_tokens":5,"cache_creation":{"ephemeral_5m_input_tokens":3,"ephemeral_1h_input_tokens":2}}}}),
    );
    feed(&mut capture, json!({"type":"message_delta","usage":{"output_tokens":2}}));
    feed(&mut capture, json!({"type":"message_stop"}));
    assert!(capture.stream_complete());
    assert_eq!(capture.tokens.write, Some(5));
    assert_eq!(capture.cost(&model("m")), None);
}

#[tokio::test]
async fn one_hour_cache_write_is_unpriced_in_json_and_sse_ledgers() {
    let u = json!({"input_tokens":10,"output_tokens":2,"cache_creation_input_tokens":5,"cache_creation":{"ephemeral_5m_input_tokens":3,"ephemeral_1h_input_tokens":2}});
    let response = json!({"type":"message","usage":u});
    let sse = format!(
        "{}{}{}",
        event(json!({"type":"message_start","message":response})),
        event(json!({"type":"message_delta","usage":{"output_tokens":2}})),
        event(json!({"type":"message_stop"}))
    );
    let mock = Mock::start(vec![Reply::json(200, response), Reply::sse(sse.as_bytes(), 64)]).await;
    let dir = temp();
    let g = service(&dir);
    let base = launch(&g, config(vec![provider("p", &mock.url, ModelProtocol::Anthropic)])).await;
    for stream in [false, true] {
        request(&g, &base, "/v1/messages", json!({"model":"main","stream":stream})).await.bytes().await.unwrap();
    }
    let report = g.usage(UsageQuery::default()).unwrap();
    assert_eq!(report.summary.unpriced_attempts, 2);
    assert_eq!(report.summary.cache_write_tokens, 10);
    assert!(report.records.iter().all(|r| r.success && r.estimated_cost.is_none()));
    g.stop().await.unwrap();
}

#[test]
fn first_load_and_first_save_use_one_stable_lock() {
    let dir = temp();
    let g = service(&dir);
    let root = dir.path().join("config/ide-gateway");
    assert!(root.join("save.lock").exists(), "first load must establish the shared lock before scanning");
    assert!(!root.join("current.json").exists(), "loading must not create a default configuration");
    let lock = std::fs::OpenOptions::new().read(true).write(true).open(root.join("save.lock")).unwrap();
    lock.lock().unwrap();
    let generation = uuid::Uuid::new_v4().to_string();
    let staged = root.join(&generation);
    std::fs::create_dir(&staged).unwrap();
    let mut c = config(vec![provider("p", "https://example.com", ModelProtocol::OpenAi)]);
    c.revision = 1;
    config::atomic_json(&staged.join("config.json"), &c).unwrap();
    config::atomic_json(&staged.join("secrets.json"), &Secrets::new()).unwrap();
    let config_dir = dir.path().join("config");
    let data_dir = dir.path().join("data");
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (tx, rx) = std::sync::mpsc::channel();
    let loader = std::thread::spawn(move || {
        started_tx.send(()).unwrap();
        let service = GatewayService::new(config_dir, data_dir);
        tx.send(service.snapshot().unwrap()).unwrap();
    });
    started_rx.recv().unwrap();
    assert!(
        matches!(rx.recv_timeout(Duration::from_millis(50)), Err(std::sync::mpsc::RecvTimeoutError::Timeout)),
        "load must wait for the writer instead of latching a missing-manifest error"
    );
    config::atomic_json(&root.join("current.json"), &json!({"version":1,"generation":generation})).unwrap();
    drop(lock);
    let snapshot = rx.recv_timeout(Duration::from_secs(2)).unwrap();
    loader.join().unwrap();
    assert!(snapshot.status.error.is_none());
    assert_eq!(snapshot.config.revision, 1);
    drop(g);
}

#[test]
fn new_directory_load_and_save_race_never_latches_a_spurious_error() {
    let dir = temp();
    for iteration in 0..24 {
        let path = dir.path().join(iteration.to_string());
        let writer = config::Storage::new(path.clone());
        let reader = config::Storage::new(path);
        let barrier = Arc::new(std::sync::Barrier::new(3));
        let writer_barrier = barrier.clone();
        let reader_barrier = barrier.clone();
        let mut c = config(vec![provider("p", "https://example.com", ModelProtocol::OpenAi)]);
        c.revision = 1;
        let write = std::thread::spawn(move || {
            writer_barrier.wait();
            writer.save(&c, &Secrets::new(), 0)
        });
        let read = std::thread::spawn(move || {
            reader_barrier.wait();
            reader.load()
        });
        barrier.wait();
        write.join().unwrap().unwrap();
        let (loaded, _) = read.join().unwrap().unwrap();
        assert!(loaded.revision <= 1);
    }
}

#[test]
fn bindings_require_an_enabled_route_and_enabled_protocol_compatible_target() {
    let base = config(vec![
        provider("a", "https://example.com", ModelProtocol::Anthropic),
        provider("o", "https://example.com", ModelProtocol::OpenAi),
    ]);
    for (agent, compatible) in [("claude", 0), ("codex", 1)] {
        let dir = temp();
        let g = service(&dir);
        let mut c = base.clone();
        c.agent_bindings.push(AgentRouteBinding { agent_id: agent.into(), route_id: "main".into() });
        let c = g.save(c, vec![]).unwrap().config;
        for change in 0..3 {
            let mut invalid = c.clone();
            match change {
                0 => invalid.routes[0].enabled = false,
                1 => invalid.providers[compatible].enabled = false,
                _ => invalid.providers[compatible].protocol = ModelProtocol::Gemini,
            }
            let error = g.save(invalid, vec![]).unwrap_err();
            assert_eq!(error.kind, ErrorKind::InvalidInput);
            assert!(error.message.contains(agent) && error.message.contains("unbind"));
            assert_eq!(g.snapshot().unwrap().config.revision, c.revision);
        }
        let mut unbound = c;
        unbound.agent_bindings.clear();
        unbound.routes[0].enabled = false;
        unbound.providers[compatible].enabled = false;
        assert!(g.save(unbound, vec![]).is_ok(), "disabling after unbinding must remain possible");
    }
    let mut c = base.clone();
    c.agent_bindings = vec![
        AgentRouteBinding { agent_id: "claude".into(), route_id: "main".into() },
        AgentRouteBinding { agent_id: "codex".into(), route_id: "main".into() },
    ];
    assert!(config::validate(&c).is_ok(), "mixed routes may serve both bindings if each has an enabled target");
    c.providers[0].enabled = false;
    assert!(config::validate(&c).is_err());
    c.agent_bindings.retain(|b| b.agent_id == "codex");
    assert!(config::validate(&c).is_ok());
}
