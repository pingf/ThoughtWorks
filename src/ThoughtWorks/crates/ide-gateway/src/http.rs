use std::{
    io,
    sync::{Arc, Weak},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use bytes::Bytes;
use futures::stream;
use ide_core::{IdeError, IdeResult, error::ErrorKind};
use parking_lot::Mutex;
use reqwest::{
    Client, Url,
    header::{HeaderMap, HeaderValue},
};
use salvo::{
    Depot, FlowCtrl, Handler, Request, Response, Router,
    http::{Method, StatusCode},
    writing::Json,
};
use serde_json::{Value, json};
use tokio::time::{Instant, timeout_at};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    routing::{Candidate, retry_status},
    usage::{Capture, ResponseKind, UsageStore},
    *,
};

const MAX_BODY: usize = 32 * 1024 * 1024;
const MAX_RESPONSE: usize = 32 * 1024 * 1024;
const MAX_STREAM_BYTES: usize = 256 * 1024 * 1024;

#[derive(Clone)]
struct GatewayHandler {
    service: Weak<GatewayService>,
    cancel: CancellationToken,
    active: tokio::sync::watch::Sender<usize>,
}

pub(crate) fn router(
    service: Weak<GatewayService>,
    cancel: CancellationToken,
    active: tokio::sync::watch::Sender<usize>,
) -> Router {
    let handler = GatewayHandler { service, cancel, active };
    Router::new().goal(handler.clone()).push(Router::with_path("{**path}").goal(handler))
}

#[salvo::async_trait]
impl Handler for GatewayHandler {
    async fn handle(&self, req: &mut Request, _depot: &mut Depot, res: &mut Response, ctrl: &mut FlowCtrl) {
        ctrl.skip_rest();
        let Some(service) = self.service.upgrade() else {
            fail(res, 503, "gateway is stopping");
            return;
        };
        if self.cancel.is_cancelled() {
            fail(res, 503, "gateway is stopping");
            return;
        }
        let flight = InFlight::new(self.active.clone());
        if req.headers().contains_key("origin") || req.method() == Method::OPTIONS {
            fail(res, 403, "browser cross-origin access is disabled");
            return;
        }
        if !authenticated(req.headers(), &service.local_token) {
            fail(res, 401, "gateway authentication required");
            return;
        }
        let raw_path = req.uri().path();
        let path = match percent_encoding::percent_decode_str(raw_path).decode_utf8() {
            Ok(p) => p.into_owned(),
            Err(_) => {
                fail(res, 400, "invalid URL path");
                return;
            }
        };
        let (agent, path) = if let Some(rest) = path.strip_prefix("/agent/") {
            let Some((agent, path)) = rest.split_once('/') else {
                fail(res, 404, "unknown endpoint");
                return;
            };
            if !matches!(agent, "claude" | "codex" | "thought-agent") {
                fail(res, 400, "unsupported agent");
                return;
            }
            (Some(agent.to_owned()), format!("/{path}"))
        } else {
            (None, path)
        };
        if path == "/v1/models" && req.method() == Method::GET {
            if let Err(e) = Endpoint::Models.query(req.uri().query()) {
                fail(res, 400, &e.message);
                return;
            }
            let state = service.state.lock();
            if let Err(e) = state.ready() {
                fail(res, 503, &e.message);
                return;
            }
            let forced = if let Some(agent) = agent.as_deref() {
                match state.config.agent_bindings.iter().find(|b| b.agent_id == agent) {
                    Some(b) => Some(b.route_id.as_str()),
                    None => {
                        fail(res, 400, "agent has no route binding");
                        return;
                    }
                }
            } else {
                None
            };
            let mut models = Vec::new();
            if let Some(agent_id) = agent.as_deref() {
                let bound_id = forced.unwrap_or_default();
                let protocol = if agent_id == "claude" { ModelProtocol::Anthropic } else { ModelProtocol::OpenAi };
                let has_compatible_target = |r: &ModelRoute| {
                    r.targets.iter().any(|t| {
                        state
                            .config
                            .providers
                            .iter()
                            .any(|p| p.id == t.provider_id && p.enabled && p.protocol == protocol)
                    })
                };
                if bound_id != DYNAMIC_GATEWAY_BINDING
                    && let Some(r) = state.config.routes.iter().find(|r| r.enabled && r.id == bound_id)
                {
                    models.push(json!({
                        "id": r.id,
                        "name": r.name,
                        "object": "model",
                        "created": 0,
                        "owned_by": "Gateway Route (bound)"
                    }));
                }
                for r in &state.config.routes {
                    if r.enabled && r.id != bound_id && has_compatible_target(r) {
                        models.push(json!({
                            "id": r.id,
                            "name": r.name,
                            "object": "model",
                            "created": 0,
                            "owned_by": "Gateway Route"
                        }));
                    }
                }
                for p in state.config.providers.iter().filter(|p| p.enabled && p.protocol == protocol) {
                    for m in &p.models {
                        let display = if m.name.is_empty() { m.id.as_str() } else { m.name.as_str() };
                        models.push(json!({
                            "id": format!("{}/{}", p.id, m.id),
                            "name": display,
                            "object": "model",
                            "created": 0,
                            "owned_by": p.name
                        }));
                    }
                }
            } else {
                for r in &state.config.routes {
                    if r.enabled {
                        models.push(json!({"id": r.id, "object":"model", "created":0, "owned_by":"ide-gateway"}));
                    }
                }
                for p in state.config.providers.iter().filter(|p| p.enabled) {
                    for m in &p.models {
                        models.push(
                            json!({"id":format!("{}/{}",p.id,m.id), "object":"model", "created":0, "owned_by":p.id}),
                        );
                    }
                }
            }
            res.render(Json(json!({"object":"list", "data":models})));
            return;
        }
        if req.method() != Method::POST {
            fail(res, 405, "method is not supported");
            return;
        }
        let (endpoint, path_model) = match Endpoint::parse(&path) {
            Some(v) => v,
            None => {
                fail(res, 404, "unknown endpoint");
                return;
            }
        };
        let query = match endpoint.query(req.uri().query()) {
            Ok(query) => query,
            Err(e) => {
                fail(res, 400, &e.message);
                return;
            }
        };
        if req.headers().get("content-encoding").is_some_and(|v| v != "identity") {
            fail(res, 415, "compressed request bodies are unsupported");
            return;
        }
        let seconds = {
            let state = service.state.lock();
            if let Err(e) = state.ready() {
                fail(res, 503, &e.message);
                return;
            }
            state.config.settings.timeout_seconds
        };
        let state_handle = service.state.clone();
        let usage_store = service.usage_store.clone();
        let client = match service.client() {
            Ok(c) => c,
            Err(_) => {
                fail(res, 503, "HTTP client unavailable");
                return;
            }
        };
        drop(service);
        let deadline = Instant::now() + Duration::from_secs(u64::from(seconds));
        let payload = tokio::select! {
            _ = self.cancel.cancelled() => { fail(res, 503, "gateway is stopping"); return; },
            value = timeout_at(deadline, req.payload_with_max_size(MAX_BODY)) => match value {
                Ok(Ok(v)) => v.clone(),
                Ok(Err(_)) => { fail(res, 413, "invalid or oversized request body (maximum 32 MiB)"); return; },
                Err(_) => { fail(res, 408, "request body timed out"); return; },
            }
        };
        let mut body: Value = match serde_json::from_slice(&payload) {
            Ok(Value::Object(map)) => Value::Object(map),
            _ => {
                fail(res, 400, "request body must be a JSON object");
                return;
            }
        };
        if matches!(endpoint, Endpoint::Embeddings)
            && (body.get("input").is_none() || body.get("stream").and_then(Value::as_bool) == Some(true))
        {
            fail(res, 400, "embeddings require input and do not support streaming");
            return;
        }
        let requested = match path_model.or_else(|| body.get("model").and_then(Value::as_str).map(str::to_owned)) {
            Some(m) if !m.is_empty() && m.len() <= 1024 => m,
            _ => {
                fail(res, 400, "model is required");
                return;
            }
        };
        let plan = {
            let mut state = state_handle.lock();
            let config = state.config.clone();
            let secrets = state.secrets.clone();
            match state.scheduler.plan(&config, &secrets, &requested, agent.as_deref(), endpoint.protocol()) {
                Ok(p) => p,
                Err(e) => {
                    fail(
                        res,
                        match e.kind {
                            ErrorKind::NotFound => 404,
                            ErrorKind::Unavailable => 503,
                            _ => 400,
                        },
                        &e.message,
                    );
                    return;
                }
            }
        };
        let request_id = Uuid::new_v4().to_string();
        let count = plan.candidates.len();
        for (index, candidate) in plan.candidates.into_iter().enumerate() {
            let mut attempt = Attempt::new(
                usage_store.clone(),
                &candidate,
                &request_id,
                &requested,
                agent.clone(),
                plan.route_id.clone(),
            );
            if matches!(endpoint, Endpoint::Embeddings) {
                attempt.record.kind = "embedding".into();
            }
            if self.cancel.is_cancelled() {
                attempt.finish(503, false, true, Some("gateway stopped"));
                fail(res, 503, "gateway stopped");
                return;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                attempt.finish(504, false, true, Some("request deadline exceeded"));
                fail(res, 504, "request deadline exceeded");
                return;
            }
            let attempt_deadline = Instant::now() + remaining / (count - index) as u32;
            if crate::cursor::is_cursor_provider(&candidate.provider) {
                let Some(key) = candidate.key.as_deref().filter(|k| !k.is_empty()) else {
                    let retry = index + 1 < count && Instant::now() < deadline;
                    attempt.finish(401, false, !retry, Some("Cursor provider has no saved authorization key"));
                    if retry {
                        continue;
                    }
                    fail(res, 401, "Cursor provider has no saved authorization key");
                    return;
                };
                if matches!(endpoint, Endpoint::Embeddings) {
                    attempt.finish(400, false, true, Some("Cursor providers do not support embeddings"));
                    fail(res, 400, "Cursor providers do not support embeddings");
                    return;
                }
                let bundle = match crate::cursor::prompt_bundle_from_request(endpoint.protocol(), &body) {
                    Ok(p) => p,
                    Err(e) => {
                        attempt.finish(400, false, true, Some(&e.message));
                        fail(res, 400, &e.message);
                        return;
                    }
                };
                match crate::cursor::run_completion(
                    key,
                    &candidate.model.id,
                    &bundle.prompt,
                    &bundle.images,
                    attempt_deadline,
                    &self.cancel,
                )
                    .await
                {
                    Ok(completion) => {
                        let stream = body.get("stream").and_then(Value::as_bool) == Some(true);
                        let kind = match endpoint {
                            Endpoint::Messages => "messages",
                            Endpoint::Responses => "responses",
                            _ => "chat",
                        };
                        let (content_type, bytes) = crate::cursor::format_completion_response(
                            kind,
                            &candidate.model.id,
                            stream,
                            &completion,
                            &bundle.allowed_tools,
                        );
                        attempt.capture.tokens.input = completion.input_tokens;
                        attempt.capture.tokens.output = completion.output_tokens;
                        attempt.finish(200, true, true, None);
                        res.status_code(StatusCode::OK);
                        res.headers_mut().insert("content-type", HeaderValue::from_static(content_type));
                        if stream {
                            res.headers_mut().insert("cache-control", HeaderValue::from_static("no-store"));
                            res.headers_mut().insert("x-accel-buffering", HeaderValue::from_static("no"));
                        }
                        res.body(bytes);
                        return;
                    }
                    Err(err) => {
                        let retry = retry_status(err.status) && index + 1 < count && Instant::now() < deadline;
                        attempt.finish(err.status, false, !retry, Some(&err.message));
                        if retry {
                            continue;
                        }
                        fail(res, err.status, &err.message);
                        return;
                    }
                }
            }
            if crate::kiro::is_kiro_provider(&candidate.provider) {
                if matches!(endpoint, Endpoint::Embeddings) {
                    attempt.finish(400, false, true, Some("Kiro providers do not support embeddings"));
                    fail(res, 400, "Kiro providers do not support embeddings");
                    return;
                }
                let bundle = match crate::cursor::prompt_bundle_from_request(endpoint.protocol(), &body) {
                    Ok(p) => p,
                    Err(e) => {
                        attempt.finish(400, false, true, Some(&e.message));
                        fail(res, 400, &e.message);
                        return;
                    }
                };
                match crate::kiro::run_completion(
                    &candidate.model.id,
                    &bundle.prompt,
                    &bundle.images,
                    attempt_deadline,
                    &self.cancel,
                )
                .await
                {
                    Ok(completion) => {
                        let stream = body.get("stream").and_then(Value::as_bool) == Some(true);
                        let kind = match endpoint {
                            Endpoint::Messages => "messages",
                            Endpoint::Responses => "responses",
                            _ => "chat",
                        };
                        let (content_type, bytes) = crate::cursor::format_completion_response(
                            kind,
                            &candidate.model.id,
                            stream,
                            &completion,
                            &bundle.allowed_tools,
                        );
                        attempt.capture.tokens.input = completion.input_tokens;
                        attempt.capture.tokens.output = completion.output_tokens;
                        attempt.finish(200, true, true, None);
                        res.status_code(StatusCode::OK);
                        res.headers_mut().insert("content-type", HeaderValue::from_static(content_type));
                        if stream {
                            res.headers_mut().insert("cache-control", HeaderValue::from_static("no-store"));
                            res.headers_mut().insert("x-accel-buffering", HeaderValue::from_static("no"));
                        }
                        res.body(bytes);
                        return;
                    }
                    Err(err) => {
                        let retry = retry_status(err.status) && index + 1 < count && Instant::now() < deadline;
                        attempt.finish(err.status, false, !retry, Some(&err.message));
                        if retry {
                            continue;
                        }
                        fail(res, err.status, &err.message);
                        return;
                    }
                }
            }
            if !matches!(endpoint, Endpoint::Gemini { .. }) {
                body["model"] = Value::String(candidate.model.id.clone());
            }
            let mut url = match endpoint.url(&candidate.provider, Some(&candidate.model.id)) {
                Ok(url) => url,
                Err(_) => {
                    attempt.finish(502, false, true, Some("invalid upstream URL"));
                    fail(res, 502, "invalid upstream URL");
                    return;
                }
            };
            if let Some(query) = query {
                url.set_query(Some(query));
            }
            let mut headers = upstream_headers(&candidate.provider, candidate.key.as_deref());
            for name in ["anthropic-version", "anthropic-beta", "openai-beta"] {
                if let Some(value) = req.headers().get(name) {
                    headers.insert(name, value.clone());
                }
            }
            let send = client.post(url).headers(headers).json(&body).send();
            let upstream = tokio::select! {
                _ = self.cancel.cancelled() => Err(TransferError::Cancelled),
                result = timeout_at(attempt_deadline, send) => match result {
                    Ok(Ok(r)) => Ok(r), Ok(Err(e)) if e.is_timeout() => Err(TransferError::Timeout),
                    Ok(Err(_)) => Err(TransferError::Network), Err(_) => Err(TransferError::Timeout),
                }
            };
            let mut upstream = match upstream {
                Ok(r) => r,
                Err(e) => {
                    let retry = index + 1 < count && e.retryable() && Instant::now() < deadline;
                    attempt.finish(e.status(), false, !retry, Some(e.message()));
                    if retry {
                        continue;
                    }
                    fail(res, e.status(), e.message());
                    return;
                }
            };
            let status = upstream.status().as_u16();
            if upstream.status().is_redirection() {
                attempt.finish(status, false, true, Some("upstream redirects are forbidden"));
                fail(res, 502, "upstream redirects are forbidden");
                return;
            }
            let headers = upstream.headers().clone();
            let sse = headers
                .get("content-type")
                .and_then(|h| h.to_str().ok())
                .is_some_and(|v| v.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case("text/event-stream"));
            attempt.capture = Capture::for_response(endpoint.response_kind(), sse, endpoint.expected_candidates(&body));
            if sse && upstream.status().is_success() {
                attempt.record.status = status;
                copy_headers(&headers, res);
                res.status_code(StatusCode::from_u16(status).unwrap_or(StatusCode::OK));
                res.headers_mut().insert("cache-control", HeaderValue::from_static("no-store"));
                res.headers_mut().insert("x-accel-buffering", HeaderValue::from_static("no"));
                let watchdog = StreamDeadline::new(req, deadline, self.cancel.clone());
                let state = Relay {
                    _watchdog: watchdog,
                    upstream,
                    attempt: Some(attempt),
                    deadline,
                    cancel: self.cancel.clone(),
                    bytes: 0,
                    ended: false,
                    _flight: flight,
                };
                // Pull-based forwarding provides backpressure without a producer task or queue.
                res.stream(stream::unfold(state, |mut state| async move {
                    if state.ended {
                        return None;
                    }
                    match chunk(&mut state.upstream, state.deadline, &state.cancel).await {
                        Ok(Some(bytes)) if state.bytes + bytes.len() <= MAX_STREAM_BYTES => {
                            state.bytes += bytes.len();
                            if let Some(attempt) = &mut state.attempt {
                                attempt.capture.feed(&bytes);
                            }
                            Some((Ok::<Bytes, io::Error>(bytes), state))
                        }
                        Ok(None) => {
                            if let Some(mut attempt) = state.attempt.take() {
                                attempt.capture.finish();
                                let success = attempt.capture.stream_complete();
                                attempt.finish(
                                    attempt.record.status,
                                    success,
                                    true,
                                    (!success).then_some("upstream stream failed or ended without a completion event"),
                                );
                            }
                            None
                        }
                        result => {
                            let e = match result {
                                Err(e) => e,
                                _ => TransferError::TooLarge,
                            };
                            if let Some(mut attempt) = state.attempt.take() {
                                attempt.finish(attempt.record.status, false, true, Some(e.message()));
                            }
                            state.ended = true;
                            Some((Err(io::Error::other(e.message())), state))
                        }
                    }
                }));
                return;
            }
            let bytes =
                read_bounded(&mut upstream, attempt_deadline, &self.cancel, MAX_RESPONSE, &mut attempt.capture).await;
            let bytes = match bytes {
                Ok(bytes) => bytes,
                Err(e) => {
                    let retry = index + 1 < count
                        && e.retryable()
                        && Instant::now() < deadline
                        && (upstream.status().is_success() || retry_status(status));
                    attempt.finish(status, false, !retry, Some(e.message()));
                    if retry {
                        continue;
                    }
                    fail(res, e.status(), e.message());
                    return;
                }
            };
            let retry = retry_status(status) && index + 1 < count && Instant::now() < deadline;
            let success = upstream.status().is_success() && !attempt.capture.failed;
            attempt.finish(status, success, !retry, (!success).then_some("upstream request failed"));
            if retry {
                continue;
            }
            copy_headers(&headers, res);
            res.status_code(StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY));
            res.body(bytes);
            return;
        }
    }
}

fn authenticated(headers: &HeaderMap, token: &str) -> bool {
    fn equal(a: &str, b: &str) -> bool {
        let mut diff = a.len() ^ b.len();
        for (i, byte) in b.bytes().enumerate() {
            diff |= usize::from(a.as_bytes().get(i).copied().unwrap_or(0) ^ byte);
        }
        diff == 0
    }
    let mut present = false;
    for name in ["authorization", "x-api-key", "x-goog-api-key"] {
        for value in headers.get_all(name) {
            present = true;
            let value = value.to_str().ok();
            let key = if name == "authorization" {
                value
                    .and_then(|s| s.split_once(' '))
                    .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
                    .map(|(_, key)| key)
            } else {
                value
            };
            if key.is_none_or(|key| !equal(key, token)) {
                return false;
            }
        }
    }
    present
}

fn fail(res: &mut Response, status: u16, message: &str) {
    res.status_code(StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR));
    res.render(Json(json!({"error":{"type":"gateway_error","message":message}})));
}

#[derive(Clone)]
enum Endpoint {
    Chat,
    Responses,
    Messages,
    Models,
    Embeddings,
    Gemini { version: String, stream: bool },
}
impl Endpoint {
    fn parse(path: &str) -> Option<(Self, Option<String>)> {
        match path {
            "/v1/chat/completions" => Some((Self::Chat, None)),
            "/v1/responses" => Some((Self::Responses, None)),
            "/v1/messages" => Some((Self::Messages, None)),
            "/v1/embeddings" => Some((Self::Embeddings, None)),
            _ => {
                for version in ["v1", "v1beta"] {
                    if let Some(rest) = path.strip_prefix(&format!("/{version}/models/")) {
                        for (action, stream) in [(":generateContent", false), (":streamGenerateContent", true)] {
                            if let Some(model) = rest.strip_suffix(action) {
                                return Some((Self::Gemini { version: version.into(), stream }, Some(model.into())));
                            }
                        }
                    }
                }
                None
            }
        }
    }
    fn protocol(&self) -> ModelProtocol {
        self.response_kind().protocol()
    }
    fn response_kind(&self) -> ResponseKind {
        match self {
            Self::Messages => ResponseKind::Messages,
            Self::Gemini { .. } => ResponseKind::Gemini,
            Self::Responses => ResponseKind::Responses,
            Self::Embeddings => ResponseKind::Embedding,
            _ => ResponseKind::Chat,
        }
    }
    fn expected_candidates(&self, body: &Value) -> u64 {
        match self {
            Self::Chat => body.get("n"),
            Self::Gemini { .. } => body.pointer("/generationConfig/candidateCount"),
            _ => None,
        }
        .and_then(Value::as_u64)
        .unwrap_or(1)
        .max(1)
    }
    fn query(&self, query: Option<&str>) -> IdeResult<Option<&'static str>> {
        let Some(query) = query.filter(|q| !q.is_empty()) else {
            return Ok(None);
        };
        let mut url = Url::parse("http://localhost/").expect("static URL");
        url.set_query(Some(query));
        let mut accepted = None;
        for (name, value) in url.query_pairs() {
            let allowed = match (self, name.as_ref(), value.as_ref()) {
                (Self::Messages, "beta", "true") => "beta=true",
                (Self::Gemini { stream: true, .. }, "alt", "sse") => "alt=sse",
                _ => return Err(IdeError::invalid("unsupported query parameter; credentials must use headers")),
            };
            if accepted.replace(allowed).is_some() {
                return Err(IdeError::invalid("duplicate query parameter"));
            }
        }
        Ok(accepted)
    }
    fn url(&self, provider: &ModelProvider, model: Option<&str>) -> IdeResult<Url> {
        let mut url = Url::parse(&provider.base_url).map_err(|_| IdeError::invalid("invalid provider URL"))?;
        let last = url.path().trim_end_matches('/').rsplit('/').next().unwrap_or("").to_owned();
        let gemini = provider.protocol == ModelProtocol::Gemini;
        let version = match self {
            Self::Gemini { version, .. } => version.as_str(),
            _ if gemini => "v1beta",
            _ => "v1",
        };
        {
            let mut path = url.path_segments_mut().map_err(|_| IdeError::invalid("invalid provider URL"))?;
            path.pop_if_empty();
            if !(last == "v1" || gemini && last == "v1beta") {
                path.push(version);
            }
            match self {
                Self::Chat => {
                    path.push("chat").push("completions");
                }
                Self::Responses => {
                    path.push("responses");
                }
                Self::Messages => {
                    path.push("messages");
                }
                Self::Embeddings => {
                    path.push("embeddings");
                }
                Self::Models => {
                    path.push("models");
                }
                Self::Gemini { stream, .. } => {
                    path.push("models");
                    let name = model.unwrap_or("").strip_prefix("models/").unwrap_or(model.unwrap_or(""));
                    let mut segments = name.split('/').peekable();
                    while let Some(segment) = segments.next() {
                        if segments.peek().is_none() {
                            path.push(&format!(
                                "{segment}:{}",
                                if *stream { "streamGenerateContent" } else { "generateContent" }
                            ));
                        } else {
                            path.push(segment);
                        }
                    }
                }
            }
        }
        if matches!(self, Self::Gemini { stream: true, .. }) {
            url.set_query(Some("alt=sse"));
        }
        Ok(url)
    }
}

fn upstream_headers(provider: &ModelProvider, key: Option<&str>) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert("content-type", HeaderValue::from_static("application/json"));
    headers.insert("accept-encoding", HeaderValue::from_static("identity"));
    if provider.protocol == ModelProtocol::Anthropic {
        headers.insert("anthropic-version", HeaderValue::from_static("2023-06-01"));
    }
    if let Some(key) = key {
        let (name, value) = match provider.protocol {
            ModelProtocol::OpenAi => ("authorization", format!("Bearer {key}")),
            ModelProtocol::Anthropic => ("x-api-key", key.to_owned()),
            ModelProtocol::Gemini => ("x-goog-api-key", key.to_owned()),
        };
        if let Ok(mut value) = HeaderValue::from_str(&value) {
            value.set_sensitive(true);
            headers.insert(name, value);
        }
    }
    headers
}

fn copy_headers(headers: &HeaderMap, res: &mut Response) {
    for (name, value) in headers {
        let name_str = name.as_str();
        if matches!(name_str, "content-type" | "content-encoding" | "retry-after" | "request-id" | "x-request-id")
            || name_str.starts_with("x-ratelimit-")
            || name_str.starts_with("anthropic-ratelimit-")
        {
            res.headers_mut().insert(name.clone(), value.clone());
        }
    }
}

#[derive(Clone, Copy)]
enum TransferError {
    Network,
    Timeout,
    Cancelled,
    TooLarge,
}
impl TransferError {
    fn status(self) -> u16 {
        match self {
            Self::Timeout => 504,
            Self::Cancelled => 503,
            _ => 502,
        }
    }
    fn message(self) -> &'static str {
        match self {
            Self::Network => "upstream connection failed",
            Self::Timeout => "upstream deadline exceeded",
            Self::Cancelled => "gateway stopped",
            Self::TooLarge => "upstream response exceeds size limit",
        }
    }
    fn retryable(self) -> bool {
        matches!(self, Self::Network | Self::Timeout)
    }
}
async fn chunk(
    upstream: &mut reqwest::Response,
    deadline: Instant,
    cancel: &CancellationToken,
) -> Result<Option<Bytes>, TransferError> {
    tokio::select! {
        _ = cancel.cancelled() => Err(TransferError::Cancelled),
        result = timeout_at(deadline, upstream.chunk()) => match result {
            Ok(Ok(bytes)) => Ok(bytes), Ok(Err(_)) => Err(TransferError::Network), Err(_) => Err(TransferError::Timeout),
        }
    }
}
async fn read_bounded(
    upstream: &mut reqwest::Response,
    deadline: Instant,
    cancel: &CancellationToken,
    limit: usize,
    capture: &mut Capture,
) -> Result<Bytes, TransferError> {
    let mut bytes = Vec::new();
    while let Some(chunk) = chunk(upstream, deadline, cancel).await? {
        if bytes.len() + chunk.len() > limit {
            return Err(TransferError::TooLarge);
        }
        capture.feed(&chunk);
        bytes.extend_from_slice(&chunk);
    }
    capture.finish();
    Ok(Bytes::from(bytes))
}

// A body stream is not polled while a client stops reading. This independent
// timer closes the transport even under backpressure, and is aborted with the body.
struct StreamDeadline(Option<tokio::task::AbortHandle>);
impl StreamDeadline {
    fn new(req: &Request, deadline: Instant, cancel: CancellationToken) -> Self {
        let task = req.extensions().get::<salvo::ConnCtrl>().cloned().map(|connection| {
            tokio::spawn(async move {
                tokio::select! {
                    _ = tokio::time::sleep_until(deadline) => {},
                    _ = cancel.cancelled() => {},
                }
                connection.abort();
            })
            .abort_handle()
        });
        Self(task)
    }
}
impl Drop for StreamDeadline {
    fn drop(&mut self) {
        if let Some(task) = &self.0 {
            task.abort();
        }
    }
}

struct InFlight(tokio::sync::watch::Sender<usize>);
impl InFlight {
    fn new(active: tokio::sync::watch::Sender<usize>) -> Self {
        active.send_modify(|count| *count += 1);
        Self(active)
    }
}
impl Drop for InFlight {
    fn drop(&mut self) {
        self.0.send_modify(|count| *count -= 1);
    }
}

struct Relay {
    _watchdog: StreamDeadline,
    upstream: reqwest::Response,
    attempt: Option<Attempt>,
    deadline: Instant,
    cancel: CancellationToken,
    bytes: usize,
    ended: bool,
    // Declared last so Attempt persists its record before stop sees zero active requests.
    _flight: InFlight,
}

struct Attempt {
    store: Arc<Mutex<UsageStore>>,
    record: GatewayUsageRecord,
    model: GatewayModel,
    capture: Capture,
    started: Instant,
    recorded: bool,
}
impl Attempt {
    fn new(
        store: Arc<Mutex<UsageStore>>,
        c: &Candidate,
        request: &str,
        requested: &str,
        agent: Option<String>,
        route: Option<String>,
    ) -> Self {
        Self {
            store,
            model: c.model.clone(),
            capture: Capture::new(c.provider.protocol, false),
            started: Instant::now(),
            recorded: false,
            record: GatewayUsageRecord {
                kind: "chat".into(),
                id: Uuid::new_v4().to_string(),
                request_id: request.into(),
                time_ms: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis()
                    .min(i64::MAX as u128) as i64,
                agent_id: agent,
                route_id: route,
                provider_id: c.provider.id.clone(),
                requested_model: requested.into(),
                model: c.model.id.clone(),
                status: 499,
                success: false,
                final_attempt: true,
                latency_ms: 0,
                input_tokens: None,
                output_tokens: None,
                cache_read_tokens: None,
                cache_write_tokens: None,
                estimated_cost: None,
                error: None,
            },
        }
    }
    fn finish(&mut self, status: u16, success: bool, final_attempt: bool, error: Option<&str>) {
        if self.recorded {
            return;
        }
        self.capture.finish();
        self.record.status = status;
        self.record.success = success;
        self.record.final_attempt = final_attempt;
        self.record.error = error.map(str::to_owned);
        self.record.latency_ms = self.started.elapsed().as_millis().min(u64::MAX as u128) as u64;
        self.record.input_tokens = self.capture.tokens.input;
        self.record.output_tokens = self.capture.tokens.output;
        self.record.cache_read_tokens = self.capture.tokens.read;
        self.record.cache_write_tokens = self.capture.tokens.write;
        self.record.estimated_cost = self.capture.cost(&self.model);
        self.store.lock().append(&self.record);
        self.recorded = true;
    }
}
impl Drop for Attempt {
    fn drop(&mut self) {
        if !self.recorded {
            self.finish(self.record.status, false, true, Some("client disconnected or request cancelled"));
        }
    }
}

pub(crate) async fn probe(
    client: &Client,
    provider: ModelProvider,
    key: Option<String>,
    timeout: Duration,
) -> IdeResult<ProviderProbe> {
    if crate::cursor::is_cursor_provider(&provider) {
        let Some(key) = key.as_deref().filter(|k| !k.is_empty()) else {
            return Err(IdeError::new(
                ErrorKind::Protocol,
                "Cursor provider has no saved authorization key; sign in with a Cursor account first",
            ));
        };
        return crate::cursor::probe_models_with_key(key, timeout).await;
    }
    if crate::kiro::is_kiro_provider(&provider) {
        return crate::kiro::probe_models(timeout).await;
    }
    let started = Instant::now();
    let deadline = started + timeout;
    let mut url = Endpoint::Models.url(&provider, None)?;
    let mut models = std::collections::BTreeSet::new();
    let mut seen = std::collections::HashSet::new();
    for _ in 0..32 {
        let mut response =
            timeout_at(deadline, client.get(url.clone()).headers(upstream_headers(&provider, key.as_deref())).send())
                .await
                .map_err(|_| IdeError::new(ErrorKind::TimedOut, "provider probe timed out"))?
                .map_err(|_| IdeError::unavailable("provider probe connection failed"))?;
        if !response.status().is_success() {
            return Err(IdeError::new(
                ErrorKind::Protocol,
                format!("provider probe returned HTTP {} (redirects disabled)", response.status().as_u16()),
            ));
        }
        let mut capture = Capture::new(provider.protocol, false);
        let bytes = read_bounded(&mut response, deadline, &CancellationToken::new(), 4 * 1024 * 1024, &mut capture)
            .await
            .map_err(|e| IdeError::unavailable(e.message()))?;
        let value: Value = serde_json::from_slice(&bytes)
            .map_err(|_| IdeError::new(ErrorKind::Protocol, "invalid provider model list"))?;
        let entries = value
            .get(if provider.protocol == ModelProtocol::Gemini { "models" } else { "data" })
            .and_then(Value::as_array)
            .ok_or_else(|| IdeError::new(ErrorKind::Protocol, "provider model list is missing entries"))?;
        for entry in entries {
            if let Some(id) = entry
                .get(if provider.protocol == ModelProtocol::Gemini { "name" } else { "id" })
                .and_then(Value::as_str)
            {
                if id.len() > 512 || models.len() >= 10_000 {
                    return Err(IdeError::new(ErrorKind::Protocol, "provider model list exceeds limits"));
                }
                models.insert(
                    if provider.protocol == ModelProtocol::Gemini {
                        id.strip_prefix("models/").unwrap_or(id)
                    } else {
                        id
                    }
                    .to_owned(),
                );
            }
        }
        let next = if provider.protocol == ModelProtocol::Gemini {
            value
                .get("nextPageToken")
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty())
                .map(|v| ("pageToken", v.to_owned()))
        } else if provider.protocol == ModelProtocol::Anthropic
            && value.get("has_more").and_then(Value::as_bool) == Some(true)
        {
            Some((
                "after_id",
                value
                    .get("last_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| IdeError::new(ErrorKind::Protocol, "missing model pagination cursor"))?
                    .to_owned(),
            ))
        } else {
            None
        };
        if let Some((name, cursor)) = next {
            if cursor.len() > 4096 || !seen.insert(cursor.clone()) {
                return Err(IdeError::new(ErrorKind::Protocol, "invalid model pagination cursor"));
            }
            url.set_query(None);
            url.query_pairs_mut().append_pair(name, &cursor);
        } else {
            return Ok(ProviderProbe {
                models: models.into_iter().collect(),
                latency_ms: started.elapsed().as_millis() as u64,
            });
        }
    }
    Err(IdeError::new(ErrorKind::Protocol, "provider model list exceeds page limit"))
}

impl GatewayService {
    pub fn embedding_settings(&self) -> IdeResult<Option<EmbeddingSettings>> {
        let state = self.state.lock();
        state.ready()?;
        Ok(state.config.embedding.clone())
    }

    /// Encodes a batch using a settings snapshot; changes cannot mix vector spaces.
    pub async fn embed(&self, settings: &EmbeddingSettings, texts: &[String]) -> IdeResult<Vec<Vec<f32>>> {
        if texts.is_empty() || texts.len() > 64 {
            return Err(IdeError::invalid("embedding batches require 1 to 64 texts"));
        }
        let (candidate, seconds) = {
            let state = self.state.lock();
            state.ready()?;
            if state.config.embedding.as_ref() != Some(settings) {
                return Err(IdeError::invalid("embedding settings changed"));
            }
            config::validate_embedding(&state.config, settings)?;
            let provider = state.config.providers.iter().find(|p| p.id == settings.provider_id).unwrap().clone();
            let model = provider.models.iter().find(|m| m.id == settings.model).unwrap().clone();
            let key = state.secrets.get(&provider.id).cloned();
            (Candidate { provider, model, key, weight: 1 }, state.config.settings.timeout_seconds)
        };
        let mut attempt = Attempt::new(
            self.usage_store.clone(),
            &candidate,
            &Uuid::new_v4().to_string(),
            &settings.index_model(),
            None,
            None,
        );
        attempt.record.kind = "embedding".into();
        attempt.capture = Capture::for_response(ResponseKind::Embedding, false, 1);
        let client = if settings.local_only {
            Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|_| IdeError::invalid("cannot create local embedding client"))?
        } else {
            self.client()?
        };
        let deadline = Instant::now() + Duration::from_secs(seconds.into());
        let result = timeout_at(deadline, client.post(Endpoint::Embeddings.url(&candidate.provider, None)?)
            .headers(upstream_headers(&candidate.provider, candidate.key.as_deref()))
            .json(&json!({"model":settings.model,"input":texts,"dimensions":settings.dimensions,"encoding_format":"float"})).send()).await;
        let mut response = match result {
            Ok(Ok(response)) => response,
            _ => {
                attempt.finish(503, false, true, Some("embedding service unavailable"));
                return Err(IdeError::invalid("embedding service unavailable"));
            }
        };
        let status = response.status().as_u16();
        let cancel = CancellationToken::new();
        let bytes = match read_bounded(&mut response, deadline, &cancel, MAX_RESPONSE, &mut attempt.capture).await {
            Ok(bytes) => bytes,
            Err(_) => {
                attempt.finish(status, false, true, Some("embedding response interrupted"));
                return Err(IdeError::invalid("embedding response interrupted"));
            }
        };
        let vectors = if response.status().is_success() {
            decode_embeddings(&bytes, texts.len(), settings.dimensions as usize)
        } else {
            Err(IdeError::invalid(format!("embedding service returned {status}")))
        };
        attempt.finish(status, vectors.is_ok(), true, vectors.as_ref().err().map(|e| e.message.as_str()));
        if self.embedding_settings()?.as_ref() != Some(settings) {
            return Err(IdeError::invalid("embedding settings changed"));
        }
        vectors
    }

    /// Runs a single-turn in-process chat completion through a configured Gateway route,
    /// `provider/model`, or auto-selected enabled model (supporting OpenAI, Anthropic, and Gemini).
    /// Records usage in the gateway's `usage_store` under `agent_id`.
    #[allow(clippy::too_many_arguments)]
    pub async fn complete_chat(
        &self,
        target: &str,
        system_prompt: &str,
        user_prompt: &str,
        temperature: f32,
        max_tokens: u32,
        agent_id: &str,
        cancel: &CancellationToken,
    ) -> IdeResult<GatewayChatResponse> {
        self.complete_chat_with_reasoning(
            target,
            system_prompt,
            user_prompt,
            temperature,
            max_tokens,
            None,
            agent_id,
            cancel,
        )
        .await
    }

    /// Runs a single-turn in-process chat completion with optional reasoning compute controls.
    #[allow(clippy::too_many_arguments)]
    pub async fn complete_chat_with_reasoning(
        &self,
        target: &str,
        system_prompt: &str,
        user_prompt: &str,
        temperature: f32,
        max_tokens: u32,
        reasoning: Option<&crate::ChatReasoningOptions>,
        agent_id: &str,
        cancel: &CancellationToken,
    ) -> IdeResult<GatewayChatResponse> {
        self.complete_chat_with_reasoning_and_proxy(
            target,
            system_prompt,
            user_prompt,
            temperature,
            max_tokens,
            reasoning,
            None,
            agent_id,
            cancel,
        )
        .await
    }

    /// Runs a single-turn in-process chat completion with optional reasoning controls and an
    /// optional caller-specific proxy override (used by ThoughtReverie).
    #[allow(clippy::too_many_arguments)]
    pub async fn complete_chat_with_reasoning_and_proxy(
        &self,
        target: &str,
        system_prompt: &str,
        user_prompt: &str,
        temperature: f32,
        max_tokens: u32,
        reasoning: Option<&crate::ChatReasoningOptions>,
        proxy_override: Option<&GatewayProxyConfig>,
        agent_id: &str,
        cancel: &CancellationToken,
    ) -> IdeResult<GatewayChatResponse> {
        let (route_id, candidates, seconds) = {
            let mut state = self.state.lock();
            state.ready()?;
            let config = state.config.clone();
            let secrets = state.secrets.clone();
            let seconds = config.settings.timeout_seconds;
            let (route_id, candidates) = resolve_chat_candidates(&mut state.scheduler, &config, &secrets, target)?;
            (route_id, candidates, seconds)
        };
        let client = self.client_for(proxy_override)?;
        let request_id = Uuid::new_v4().to_string();
        let total = candidates.len();
        let mut last_err = IdeError::unavailable("no gateway targets available");

        for (idx, candidate) in candidates.into_iter().enumerate() {
            if cancel.is_cancelled() {
                return Err(IdeError::new(ErrorKind::Cancelled, "meditation cancelled"));
            }
            let is_last = idx + 1 == total;
            let requested_label = route_id
                .clone()
                .unwrap_or_else(|| format!("{}/{}", candidate.provider.id, candidate.model.id));
            let mut attempt = Attempt::new(
                self.usage_store.clone(),
                &candidate,
                &request_id,
                &requested_label,
                Some(agent_id.to_owned()),
                route_id.clone(),
            );
            attempt.record.kind = "chat".into();
            attempt.capture = Capture::new(candidate.provider.protocol, false);
            let started = Instant::now();
            let deadline = started + Duration::from_secs(u64::from(seconds.max(30)));
            let result = send_protocol_chat(
                &client,
                &candidate.provider,
                &candidate.model.id,
                candidate.key.as_deref(),
                system_prompt,
                user_prompt,
                temperature,
                max_tokens,
                reasoning,
                deadline,
                cancel,
                &mut attempt.capture,
            )
            .await;
            match result {
                Ok((status, text, input_tokens, output_tokens)) => {
                    attempt.finish(status, true, true, None);
                    return Ok(GatewayChatResponse {
                        text,
                        model_used: format!("{}/{}", candidate.provider.id, candidate.model.id),
                        provider_id: Some(candidate.provider.id),
                        route_id,
                        input_tokens,
                        output_tokens,
                        latency_ms: started.elapsed().as_millis() as u64,
                    });
                }
                Err((status, retryable, err)) => {
                    let final_attempt = is_last || !retryable;
                    attempt.finish(status, false, final_attempt, Some(&err.message));
                    last_err = err;
                    if final_attempt {
                        return Err(last_err);
                    }
                }
            }
        }
        Err(last_err)
    }

    /// Runs a single-turn chat completion against an independent user-configured model endpoint
    /// (OpenAI-compatible, Anthropic, or Gemini) reusing the IDE's proxy & protocol adapters.
    #[allow(clippy::too_many_arguments)]
    pub async fn complete_chat_direct(
        &self,
        endpoint: &DirectChatEndpoint,
        system_prompt: &str,
        user_prompt: &str,
        temperature: f32,
        max_tokens: u32,
        cancel: &CancellationToken,
    ) -> IdeResult<GatewayChatResponse> {
        self.complete_chat_direct_with_reasoning(endpoint, system_prompt, user_prompt, temperature, max_tokens, None, cancel)
            .await
    }

    /// Runs a single-turn chat completion against an independent endpoint with optional reasoning compute controls.
    #[allow(clippy::too_many_arguments)]
    pub async fn complete_chat_direct_with_reasoning(
        &self,
        endpoint: &DirectChatEndpoint,
        system_prompt: &str,
        user_prompt: &str,
        temperature: f32,
        max_tokens: u32,
        reasoning: Option<&crate::ChatReasoningOptions>,
        cancel: &CancellationToken,
    ) -> IdeResult<GatewayChatResponse> {
        let base_url = endpoint.base_url.trim();
        let model = endpoint.model.trim();
        if base_url.is_empty() {
            return Err(IdeError::invalid("base URL is required"));
        }
        if model.is_empty() {
            return Err(IdeError::invalid("model ID is required"));
        }
        let is_loopback = reqwest::Url::parse(base_url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_owned))
            .is_some_and(|h| {
                h.eq_ignore_ascii_case("localhost")
                    || h.trim_matches(['[', ']'])
                        .parse::<std::net::IpAddr>()
                        .is_ok_and(|ip| ip.is_loopback())
            });
        let client = if is_loopback {
            Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(10))
                .build()
                .map_err(|_| IdeError::unavailable("cannot initialize local HTTP client"))?
        } else {
            self.client_for(Some(&endpoint.proxy))?
        };
        let provider = ModelProvider {
            id: "custom".into(),
            name: "Custom".into(),
            protocol: endpoint.protocol,
            base_url: base_url.to_owned(),
            enabled: true,
            models: vec![],
            has_api_key: endpoint.api_key.as_deref().is_some_and(|k| !k.is_empty()),
        };
        let started = Instant::now();
        let deadline = started + Duration::from_secs(u64::from(endpoint.timeout_seconds.max(30)));
        let mut capture = Capture::new(endpoint.protocol, false);
        let (_, text, input_tokens, output_tokens) = send_protocol_chat(
            &client,
            &provider,
            model,
            endpoint.api_key.as_deref().filter(|k| !k.trim().is_empty()),
            system_prompt,
            user_prompt,
            temperature,
            max_tokens,
            reasoning,
            deadline,
            cancel,
            &mut capture,
        )
        .await
        .map_err(|(_, _, err)| err)?;
        Ok(GatewayChatResponse {
            text,
            model_used: model.to_owned(),
            provider_id: None,
            route_id: None,
            input_tokens,
            output_tokens,
            latency_ms: started.elapsed().as_millis() as u64,
        })
    }
}

fn resolve_chat_candidates(
    scheduler: &mut crate::routing::Scheduler,
    config: &GatewayConfig,
    secrets: &crate::config::Secrets,
    target: &str,
) -> IdeResult<(Option<String>, Vec<Candidate>)> {
    let trimmed = target.trim();
    let route_name = trimmed.strip_prefix("route:").unwrap_or(trimmed);

    // 1. Explicit or matched route id (may contain mixed protocols — all supported!).
    if !route_name.is_empty()
        && let Some(route) = config.routes.iter().find(|r| r.id == route_name)
    {
        if !route.enabled {
            return Err(IdeError::unavailable(format!("gateway route '{}' is disabled", route.name)));
        }
        let mut candidates = Vec::new();
        for t in &route.targets {
            let Some(p) = config.providers.iter().find(|p| p.id == t.provider_id && p.enabled) else {
                continue;
            };
            let Some(m) = p.models.iter().find(|m| m.id == t.model) else {
                continue;
            };
            candidates.push(Candidate {
                provider: p.clone(),
                model: m.clone(),
                key: secrets.get(&p.id).cloned(),
                weight: t.weight,
            });
        }
        if candidates.is_empty() {
            return Err(IdeError::unavailable(format!(
                "gateway route '{}' has no enabled provider targets",
                route.name
            )));
        }
        return Ok((Some(route.id.clone()), candidates));
    }

    // 2. Explicit `provider_id/model_id`.
    if let Some((provider_id, model_id)) = trimmed.split_once('/') {
        let provider = config
            .providers
            .iter()
            .find(|p| p.id == provider_id && p.enabled)
            .ok_or_else(|| IdeError::not_found(format!("gateway provider '{provider_id}' is unavailable or disabled")))?;
        let model = provider
            .models
            .iter()
            .find(|m| m.id == model_id)
            .ok_or_else(|| IdeError::not_found(format!("model '{model_id}' is not configured on provider '{}'", provider.name)))?;
        return Ok((
            None,
            vec![Candidate {
                provider: provider.clone(),
                model: model.clone(),
                key: secrets.get(&provider.id).cloned(),
                weight: 1,
            }],
        ));
    }

    // 3. Auto-select when target is empty: try first enabled route, else first enabled provider model.
    if trimmed.is_empty() {
        for route in config.routes.iter().filter(|r| r.enabled) {
            for proto in [ModelProtocol::OpenAi, ModelProtocol::Anthropic, ModelProtocol::Gemini] {
                if let Ok(plan) = scheduler.plan(config, secrets, &route.id, None, proto)
                    && !plan.candidates.is_empty()
                {
                    return Ok((plan.route_id, plan.candidates));
                }
            }
        }
        if let Some((provider, model)) = config
            .providers
            .iter()
            .filter(|p| p.enabled)
            .find_map(|p| p.models.first().map(|m| (p, m)))
        {
            return Ok((
                None,
                vec![Candidate {
                    provider: provider.clone(),
                    model: model.clone(),
                    key: secrets.get(&provider.id).cloned(),
                    weight: 1,
                }],
            ));
        }
        return Err(IdeError::unavailable(
            "No enabled Model Gateway route or provider model found. Configure a provider in Settings › Agents › Model Gateway or switch ThoughtReverie to Independent Model.",
        ));
    }

    Err(IdeError::not_found(format!("unknown gateway target '{trimmed}'")))
}

#[allow(clippy::too_many_arguments)]
async fn send_protocol_chat(
    client: &Client,
    provider: &ModelProvider,
    model_id: &str,
    api_key: Option<&str>,
    system_prompt: &str,
    user_prompt: &str,
    temperature: f32,
    max_tokens: u32,
    reasoning: Option<&crate::ChatReasoningOptions>,
    deadline: Instant,
    cancel: &CancellationToken,
    capture: &mut Capture,
) -> Result<(u16, String, Option<u64>, Option<u64>), (u16, bool, IdeError)> {
    let temp = f64::from(temperature.clamp(0.0, 2.0));
    let max_tok = max_tokens.clamp(64, 32_768);
    let effort = reasoning
        .and_then(|r| r.effort.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"));
    let budget = reasoning.and_then(|r| r.thinking_budget_tokens).filter(|&b| b >= 1024);

    let (endpoint, mut payload) = match provider.protocol {
        ModelProtocol::OpenAi => {
            let mut body = json!({
                "model": model_id,
                "messages": [
                    { "role": "system", "content": system_prompt },
                    { "role": "user", "content": user_prompt }
                ],
                "temperature": temp,
                "max_tokens": max_tok,
                "stream": false
            });
            if let Some(eff) = effort {
                body["reasoning_effort"] = json!(eff);
            }
            (Endpoint::Chat, body)
        }
        ModelProtocol::Anthropic => {
            let mut body = json!({
                "model": model_id,
                "system": system_prompt,
                "messages": [
                    { "role": "user", "content": user_prompt }
                ],
                "temperature": temp,
                "max_tokens": max_tok,
                "stream": false
            });
            if let Some(b) = budget {
                let effective_budget = b.min(max_tok.saturating_sub(256).max(1024));
                if max_tok > effective_budget {
                    body["thinking"] = json!({ "type": "enabled", "budget_tokens": effective_budget });
                    body["temperature"] = json!(1.0);
                }
            }
            (Endpoint::Messages, body)
        }
        ModelProtocol::Gemini => {
            let mut gen_cfg = json!({
                "temperature": temp,
                "maxOutputTokens": max_tok
            });
            if let Some(b) = budget {
                gen_cfg["thinkingConfig"] = json!({ "thinkingBudget": b });
            }
            (
                Endpoint::Gemini { version: "v1beta".into(), stream: false },
                json!({
                    "systemInstruction": {
                        "parts": [{ "text": system_prompt }]
                    },
                    "contents": [
                        { "role": "user", "parts": [{ "text": user_prompt }] }
                    ],
                    "generationConfig": gen_cfg
                }),
            )
        }
    };
    let had_reasoning = effort.is_some() || budget.is_some();
    let url = endpoint.url(provider, Some(model_id)).map_err(|e| (400, false, e))?;
    let mut response = send_chat_attempt(client, &url, provider, api_key, &payload, deadline, cancel).await?;
    let mut status = response.status().as_u16();
    let mut bytes = read_bounded(&mut response, deadline, cancel, MAX_RESPONSE, capture).await.map_err(|e| {
        let code = e.status();
        let retry = e.retryable();
        let err = if matches!(e, TransferError::Cancelled) {
            IdeError::new(ErrorKind::Cancelled, "meditation cancelled")
        } else {
            IdeError::unavailable(e.message())
        };
        (code, retry, err)
    })?;

    // If a provider rejected optional reasoning/thinking fields with HTTP 400, strip them and retry once.
    if status == 400 && had_reasoning {
        if let Some(obj) = payload.as_object_mut() {
            obj.remove("reasoning_effort");
            obj.remove("thinking");
            if let Some(gen_cfg) = obj.get_mut("generationConfig").and_then(Value::as_object_mut) {
                gen_cfg.remove("thinkingConfig");
            }
        }
        response = send_chat_attempt(client, &url, provider, api_key, &payload, deadline, cancel).await?;
        status = response.status().as_u16();
        bytes = read_bounded(&mut response, deadline, cancel, MAX_RESPONSE, capture).await.map_err(|e| {
            let code = e.status();
            let retry = e.retryable();
            let err = if matches!(e, TransferError::Cancelled) {
                IdeError::new(ErrorKind::Cancelled, "meditation cancelled")
            } else {
                IdeError::unavailable(e.message())
            };
            (code, retry, err)
        })?;
    }

    if !response.status().is_success() {
        let snippet = String::from_utf8_lossy(&bytes);
        let detail = snippet.chars().take(320).collect::<String>();
        let err = IdeError::unavailable(format!("model returned HTTP {status}: {detail}"));
        return Err((status, retry_status(status), err));
    }

    let body: Value = serde_json::from_slice(&bytes)
        .map_err(|_| (502, false, IdeError::new(ErrorKind::Protocol, "model returned invalid JSON")))?;
    let (text, input_tokens, output_tokens) = extract_protocol_reply(provider.protocol, &body)
        .ok_or_else(|| (502, false, IdeError::new(ErrorKind::Protocol, "model response contained no text content")))?;
    Ok((status, text, input_tokens, output_tokens))
}

async fn send_chat_attempt(
    client: &Client,
    url: &reqwest::Url,
    provider: &ModelProvider,
    api_key: Option<&str>,
    payload: &Value,
    deadline: Instant,
    cancel: &CancellationToken,
) -> Result<reqwest::Response, (u16, bool, IdeError)> {
    let req = client.post(url.clone()).headers(upstream_headers(provider, api_key)).json(payload);
    tokio::select! {
        _ = cancel.cancelled() => {
            Err((499, false, IdeError::new(ErrorKind::Cancelled, "meditation cancelled")))
        }
        res = timeout_at(deadline, req.send()) => match res {
            Ok(Ok(resp)) => Ok(resp),
            Ok(Err(e)) => Err((503, true, IdeError::unavailable(format!("model connection failed: {e}")))),
            Err(_) => Err((504, true, IdeError::new(ErrorKind::TimedOut, "model request timed out"))),
        }
    }
}

fn extract_protocol_reply(protocol: ModelProtocol, body: &Value) -> Option<(String, Option<u64>, Option<u64>)> {
    match protocol {
        ModelProtocol::OpenAi => {
            let content = body.pointer("/choices/0/message/content")?;
            let text = if let Some(s) = content.as_str() {
                s.to_owned()
            } else {
                let arr = content.as_array()?;
                arr.iter()
                    .filter_map(|p| p.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            let input = body.pointer("/usage/prompt_tokens").and_then(Value::as_u64);
            let output = body.pointer("/usage/completion_tokens").and_then(Value::as_u64);
            Some((text, input, output))
        }
        ModelProtocol::Anthropic => {
            let blocks = body.get("content").and_then(Value::as_array)?;
            let text = blocks
                .iter()
                .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|b| b.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n");
            if text.is_empty() {
                return None;
            }
            let input = body.pointer("/usage/input_tokens").and_then(Value::as_u64);
            let output = body.pointer("/usage/output_tokens").and_then(Value::as_u64);
            Some((text, input, output))
        }
        ModelProtocol::Gemini => {
            let parts = body.pointer("/candidates/0/content/parts").and_then(Value::as_array)?;
            let text = parts
                .iter()
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n");
            if text.is_empty() {
                return None;
            }
            let input = body.pointer("/usageMetadata/promptTokenCount").and_then(Value::as_u64);
            let output = body.pointer("/usageMetadata/candidatesTokenCount").and_then(Value::as_u64);
            Some((text, input, output))
        }
    }
}

fn decode_embeddings(bytes: &[u8], count: usize, dimensions: usize) -> IdeResult<Vec<Vec<f32>>> {
    let value: Value = serde_json::from_slice(bytes).map_err(|_| IdeError::invalid("invalid embedding JSON"))?;
    let data = value
        .get("data")
        .and_then(Value::as_array)
        .filter(|d| d.len() == count)
        .ok_or_else(|| IdeError::invalid("embedding response count mismatch"))?;
    let mut result = vec![None; count];
    for row in data {
        let index = row
            .get("index")
            .and_then(Value::as_u64)
            .filter(|i| *i < count as u64)
            .ok_or_else(|| IdeError::invalid("invalid embedding index"))? as usize;
        if result[index].is_some() {
            return Err(IdeError::invalid("duplicate embedding index"));
        }
        let vector = row
            .get("embedding")
            .and_then(Value::as_array)
            .filter(|v| v.len() == dimensions)
            .ok_or_else(|| IdeError::invalid("embedding dimension mismatch"))?;
        let vector = vector
            .iter()
            .map(|v| {
                v.as_f64()
                    .map(|v| v as f32)
                    .filter(|v| v.is_finite())
                    .ok_or_else(|| IdeError::invalid("invalid embedding coordinate"))
            })
            .collect::<IdeResult<Vec<_>>>()?;
        if !vector.iter().any(|v| *v != 0.0) {
            return Err(IdeError::invalid("zero embedding vector"));
        }
        result[index] = Some(vector);
    }
    Ok(result.into_iter().map(Option::unwrap).collect())
}
