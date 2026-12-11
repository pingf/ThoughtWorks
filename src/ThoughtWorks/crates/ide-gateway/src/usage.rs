use crate::{config::read_json, *};
use ide_core::{IdeError, IdeResult};
use ide_store::usage::{UsageFilter, UsageRepo, UsageRow};
use serde_json::Value;
use std::{collections::HashMap, fs, path::Path};

const MAX_CAPTURE: usize = 1024 * 1024;

/// Usage records in the app database's `gateway_usage` (plans/4.md §3.4): one row per
/// upstream attempt, aggregated in SQL.
pub(crate) struct UsageStore {
    repo: UsageRepo,
    pub error: Option<String>,
    compacted_day: i64,
}

impl UsageStore {
    /// The app database in `config_dir`; the per-attempt JSON files an earlier version kept in
    /// `<data>/ide-gateway/usage` are imported once and moved to `<data>/legacy/`.
    pub fn new(config_dir: &Path, data_dir: &Path) -> Self {
        let mut store =
            Self { repo: UsageRepo::new(ide_store::app_store(config_dir)), error: None, compacted_day: i64::MIN };
        store.import_files(data_dir);
        store.compact_if_due();
        store
    }

    fn import_files(&self, data_dir: &Path) {
        let dir = data_dir.join("ide-gateway/usage");
        let Ok(entries) = fs::read_dir(&dir) else { return };
        let mut imported = 0usize;
        for path in entries.flatten().map(|e| e.path()) {
            if path.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            match read_json::<GatewayUsageRecord>(&path)
                .map_err(|e| e.message)
                .and_then(|r| self.write(&r).map_err(|e| e.to_string()))
            {
                Ok(()) => imported += 1,
                Err(e) => tracing::warn!("skipping usage record {}: {e}", path.display()),
            }
        }
        let legacy = data_dir.join("legacy");
        let target = legacy.join("ide-gateway-usage");
        match fs::create_dir_all(&legacy).and_then(|_| fs::rename(&dir, &target)) {
            Ok(()) => {
                tracing::info!("imported {imported} gateway usage records; kept the files in {}", target.display())
            }
            Err(e) => {
                tracing::warn!("imported {imported} gateway usage records but cannot move {}: {e}", dir.display())
            }
        }
    }

    fn write(&self, r: &GatewayUsageRecord) -> ide_store::StoreResult<()> {
        let record = serde_json::to_value(r)?;
        self.repo.append(&UsageRow {
            id: &r.id,
            request_id: &r.request_id,
            time_ms: r.time_ms,
            agent_id: r.agent_id.as_deref(),
            provider_id: &r.provider_id,
            success: r.success,
            final_attempt: r.final_attempt,
            input_tokens: r.input_tokens,
            output_tokens: r.output_tokens,
            cache_read_tokens: r.cache_read_tokens,
            cache_write_tokens: r.cache_write_tokens,
            estimated_cost: r.estimated_cost,
            record: &record,
        })
    }

    pub fn append(&mut self, record: &GatewayUsageRecord) {
        self.compact_if_due();
        if let Err(e) = self.write(record) {
            self.error = Some(format!("usage persistence failed: {e}"));
        }
    }

    fn compact_if_due(&mut self) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
            .min(i64::MAX as u128) as i64;
        let day = now.div_euclid(86_400_000);
        if day == self.compacted_day {
            return;
        }
        match self.repo.compact(now) {
            Ok(()) => self.compacted_day = day,
            Err(error) => self.error = Some(format!("usage retention failed: {error}")),
        }
    }

    pub fn report(&self, query: UsageQuery) -> IdeResult<GatewayUsageReport> {
        if let Some(e) = &self.error {
            return Err(IdeError::unavailable(e.clone()));
        }
        if query.since_ms.zip(query.until_ms).is_some_and(|(a, b)| a > b) {
            return Err(IdeError::invalid("sinceMs must not exceed untilMs"));
        }
        if query.limit.is_some_and(|n| n > 10_000) {
            return Err(IdeError::invalid("usage limit must not exceed 10000"));
        }
        let filter = UsageFilter {
            since_ms: query.since_ms,
            until_ms: query.until_ms,
            provider_id: query.provider_id.as_deref(),
            agent_id: query.agent_id.as_deref(),
        };
        let (t, rows) = self.repo.report(&filter, query.limit.unwrap_or(200) as usize)?;
        let records = rows
            .into_iter()
            .map(|v| serde_json::from_value(v).map_err(|e| IdeError::internal(format!("stored usage record: {e}"))))
            .collect::<IdeResult<Vec<GatewayUsageRecord>>>()?;
        let summary = GatewayUsageSummary {
            requests: t.requests,
            attempts: t.attempts,
            failures: t.failures,
            input_tokens: t.input_tokens,
            output_tokens: t.output_tokens,
            cache_read_tokens: t.cache_read_tokens,
            cache_write_tokens: t.cache_write_tokens,
            estimated_cost: t.estimated_cost,
            unpriced_attempts: t.unpriced_attempts,
        };
        Ok(GatewayUsageReport { summary, records })
    }
}

#[derive(Default, Clone, Debug)]
pub(crate) struct Tokens {
    pub input: Option<u64>,
    pub output: Option<u64>,
    pub read: Option<u64>,
    pub write: Option<u64>,
    pub unpriced_cache_write: bool,
}

impl Tokens {
    fn observe(&mut self, v: &Value, protocol: ModelProtocol) {
        let usage = match protocol {
            ModelProtocol::Gemini => v.get("usageMetadata"),
            _ => v.get("usage").or_else(|| v.pointer("/message/usage")).or_else(|| v.pointer("/response/usage")),
        };
        let Some(u) = usage.filter(|v| v.is_object()) else {
            return;
        };
        let number = |names: &[&str]| names.iter().find_map(|n| u.pointer(n).and_then(Value::as_u64));
        if protocol == ModelProtocol::Anthropic
            && number(&["/cache_creation/ephemeral_1h_input_tokens"]).is_some_and(|n| n > 0)
        {
            // The public model has one cache-write rate, not a separate 1h rate.
            self.unpriced_cache_write = true;
        }
        let (input, output, read, write) = match protocol {
            ModelProtocol::OpenAi => (
                number(&["/prompt_tokens", "/input_tokens"]),
                number(&["/completion_tokens", "/output_tokens"]),
                number(&[
                    "/prompt_tokens_details/cached_tokens",
                    "/input_tokens_details/cached_tokens",
                    "/cache_read_input_tokens",
                ]),
                number(&[
                    "/input_tokens_details/cache_write_tokens",
                    "/cache_creation_input_tokens",
                    "/cache_write_tokens",
                ]),
            ),
            ModelProtocol::Anthropic => (
                number(&["/input_tokens"]),
                number(&["/output_tokens"]),
                number(&["/cache_read_input_tokens"]),
                number(&["/cache_creation_input_tokens"]).or_else(|| {
                    let a = number(&["/cache_creation/ephemeral_5m_input_tokens"]);
                    let b = number(&["/cache_creation/ephemeral_1h_input_tokens"]);
                    (a.is_some() || b.is_some()).then(|| a.unwrap_or(0).saturating_add(b.unwrap_or(0)))
                }),
            ),
            ModelProtocol::Gemini => (
                number(&["/promptTokenCount"]),
                number(&["/candidatesTokenCount"])
                    .map(|n| n.saturating_add(number(&["/thoughtsTokenCount"]).unwrap_or(0))),
                number(&["/cachedContentTokenCount"]),
                None,
            ),
        };
        // Usage events report cumulative counters. Merge partial events, never sum snapshots.
        merge(&mut self.input, input);
        merge(&mut self.output, output);
        merge(&mut self.read, read);
        merge(&mut self.write, write);
    }

    pub fn cost(&self, model: &GatewayModel, protocol: ModelProtocol) -> Option<f64> {
        if self.unpriced_cache_write {
            return None;
        }
        let mut input = self.input?;
        let output = self.output?;
        if protocol != ModelProtocol::Anthropic {
            input = input.checked_sub(self.read.unwrap_or(0))?.checked_sub(self.write.unwrap_or(0))?;
        }
        fn priced(tokens: u64, rate: Option<f64>) -> Option<f64> {
            if tokens == 0 { Some(0.0) } else { Some(tokens as f64 * rate? / 1_000_000.0) }
        }
        let cost = priced(input, model.input_price)?
            + priced(output, model.output_price)?
            + priced(self.read.unwrap_or(0), model.cache_read_price)?
            + priced(self.write.unwrap_or(0), model.cache_write_price)?;
        cost.is_finite().then_some(cost)
    }
}

fn merge(dst: &mut Option<u64>, value: Option<u64>) {
    if let Some(n) = value {
        *dst = Some(dst.unwrap_or(0).max(n));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResponseKind {
    Chat,
    Responses,
    Messages,
    Gemini,
    Embedding,
}
impl ResponseKind {
    pub fn protocol(self) -> ModelProtocol {
        match self {
            Self::Chat | Self::Responses | Self::Embedding => ModelProtocol::OpenAi,
            Self::Messages => ModelProtocol::Anthropic,
            Self::Gemini => ModelProtocol::Gemini,
        }
    }
}

#[derive(Default)]
struct Candidates {
    finished: HashMap<u64, bool>,
    invalid: bool,
}
impl Candidates {
    fn observe(&mut self, values: &[Value], finish_field: &str, expected: u64) {
        for value in values {
            let index = value
                .get("index")
                .and_then(Value::as_u64)
                .or_else(|| (expected == 1 && values.len() == 1).then_some(0));
            let Some(index) = index else {
                self.invalid = true;
                continue;
            };
            if !self.finished.contains_key(&index) && self.finished.len() >= 1024 {
                self.invalid = true;
                continue;
            }
            let finished = value
                .get(finish_field)
                .and_then(Value::as_str)
                .is_some_and(|reason| !reason.is_empty() && reason != "FINISH_REASON_UNSPECIFIED");
            *self.finished.entry(index).or_default() |= finished;
        }
    }
    fn complete(&self, expected: u64) -> bool {
        !self.invalid
            && expected <= 1024
            && self.finished.values().all(|finished| *finished)
            && (0..expected).all(|i| self.finished.get(&i) == Some(&true))
    }
}

pub(crate) struct Capture {
    kind: ResponseKind,
    sse: bool,
    buffer: Vec<u8>,
    event: Vec<u8>,
    event_name: String,
    skip_line: bool,
    skip_event: bool,
    overflow: bool,
    pub tokens: Tokens,
    pub failed: bool,
    completed: bool,
    final_usage: bool,
    expected_candidates: u64,
    candidates: Candidates,
}

impl Capture {
    pub fn new(protocol: ModelProtocol, sse: bool) -> Self {
        let kind = match protocol {
            ModelProtocol::OpenAi => ResponseKind::Chat,
            ModelProtocol::Anthropic => ResponseKind::Messages,
            ModelProtocol::Gemini => ResponseKind::Gemini,
        };
        Self::for_response(kind, sse, 1)
    }
    pub fn for_response(kind: ResponseKind, sse: bool, expected_candidates: u64) -> Self {
        Self {
            kind,
            sse,
            buffer: Vec::new(),
            event: Vec::new(),
            event_name: String::new(),
            skip_line: false,
            skip_event: false,
            overflow: false,
            tokens: Tokens::default(),
            failed: false,
            completed: false,
            final_usage: false,
            expected_candidates,
            candidates: Candidates::default(),
        }
    }
    pub fn feed(&mut self, bytes: &[u8]) {
        if !self.sse {
            let limit = if self.kind == ResponseKind::Embedding { 32 * MAX_CAPTURE } else { MAX_CAPTURE };
            if !self.overflow && self.buffer.len() + bytes.len() <= limit {
                self.buffer.extend_from_slice(bytes);
            } else {
                self.overflow = true;
                self.buffer.clear();
            }
            return;
        }
        for &b in bytes {
            if b == b'\n' {
                if self.skip_line {
                    self.skip_line = false;
                    self.buffer.clear();
                } else {
                    self.line();
                }
            } else if !self.skip_line {
                if self.buffer.len() >= MAX_CAPTURE {
                    self.buffer.clear();
                    self.skip_line = true;
                    self.skip_event = true;
                    self.event.clear();
                } else {
                    self.buffer.push(b);
                }
            }
        }
    }
    fn line(&mut self) {
        if self.buffer.last() == Some(&b'\r') {
            self.buffer.pop();
        }
        if self.buffer.is_empty() {
            self.flush();
        } else if let Some(name) = self.buffer.strip_prefix(b"event:") {
            let name = name.strip_prefix(b" ").unwrap_or(name);
            self.event_name =
                if name.len() <= 128 { String::from_utf8_lossy(name).into_owned() } else { String::new() };
        } else if let Some(data) = self.buffer.strip_prefix(b"data:") {
            let data = data.strip_prefix(b" ").unwrap_or(data);
            if !self.skip_event && self.event.len() + data.len() < MAX_CAPTURE {
                if !self.event.is_empty() {
                    self.event.push(b'\n');
                }
                self.event.extend_from_slice(data);
            } else {
                self.skip_event = true;
                self.event.clear();
            }
        }
        self.buffer.clear();
    }
    fn flush(&mut self) {
        if !self.skip_event && self.kind == ResponseKind::Chat && self.event == b"[DONE]" {
            self.completed = true;
        }
        if !self.skip_event
            && let Ok(v) = serde_json::from_slice::<Value>(&self.event)
        {
            self.observe(&v);
        }
        self.event.clear();
        self.event_name.clear();
        self.skip_event = false;
    }
    fn observe(&mut self, v: &Value) {
        if let Some(values) = v.as_array() {
            for value in values {
                self.observe(value);
            }
            return;
        }
        self.tokens.observe(v, self.kind.protocol());
        let event_type = v.get("type").and_then(Value::as_str).unwrap_or(&self.event_name);
        match self.kind {
            ResponseKind::Embedding => {
                self.completed = v.get("data").is_some_and(Value::is_array);
                self.tokens.output = Some(0);
            }
            ResponseKind::Chat => {
                if let Some(choices) = v.get("choices").and_then(Value::as_array) {
                    self.candidates.observe(choices, "finish_reason", self.expected_candidates);
                }
            }
            ResponseKind::Gemini => {
                if let Some(candidates) = v.get("candidates").and_then(Value::as_array) {
                    self.candidates.observe(candidates, "finishReason", self.expected_candidates);
                }
            }
            ResponseKind::Messages => {
                self.completed |= event_type == "message_stop";
                self.final_usage |= event_type == "message_delta"
                    && v.pointer("/usage/output_tokens").and_then(Value::as_u64).is_some();
            }
            ResponseKind::Responses => {
                self.completed |= event_type == "response.completed";
                self.failed |= matches!(event_type, "response.failed" | "response.incomplete")
                    || matches!(
                        v.get("status").or_else(|| v.pointer("/response/status")).and_then(Value::as_str),
                        Some("failed" | "incomplete")
                    );
            }
        }
        self.failed |= event_type == "error" || v.get("error").is_some_and(|e| !e.is_null());
    }
    pub fn finish(&mut self) {
        if self.sse {
            if !self.buffer.is_empty() && !self.skip_line {
                self.line();
            }
            self.flush();
        } else if !self.overflow
            && let Ok(v) = serde_json::from_slice::<Value>(&self.buffer)
        {
            self.observe(&v);
        }
    }
    pub fn stream_complete(&self) -> bool {
        !self.failed
            && match self.kind {
                ResponseKind::Embedding => self.completed,
                ResponseKind::Messages | ResponseKind::Responses => self.completed,
                ResponseKind::Gemini => self.candidates.complete(self.expected_candidates),
                ResponseKind::Chat => {
                    self.candidates.complete(self.expected_candidates)
                        || self.completed
                            && !self.candidates.invalid
                            && self.candidates.finished.is_empty()
                            && self.expected_candidates == 1
                }
            }
    }
    pub fn cost(&self, model: &GatewayModel) -> Option<f64> {
        if self.sse && self.kind == ResponseKind::Messages && !self.final_usage {
            return None;
        }
        self.tokens.cost(model, self.kind.protocol())
    }
}
