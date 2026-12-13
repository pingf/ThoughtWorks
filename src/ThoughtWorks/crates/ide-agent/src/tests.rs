//! End-to-end task flow against an in-memory ACP agent.

use super::*;
use tokio::io::duplex;

#[test]
fn permission_uses_its_own_command_payload() {
    let command = "python3 -c 'import pathlib\npathlib.Path(\"a.txt\").touch()'";
    let mut request = json!({"toolCall": {"toolCallId": "write", "kind": "execute",
        "title": "Run List .", "rawInput": {"command": command}}});
    assert_eq!(permission_title(&request), format!("Run {command}"));
    request["toolCall"]["title"] = json!("Allow network access to example.com");
    assert_eq!(permission_title(&request), "Allow network access to example.com");
    request["toolCall"].as_object_mut().unwrap().remove("title");
    request["toolCall"].as_object_mut().unwrap().remove("rawInput");
    request["toolCall"]["content"] = json!([{ "type": "content", "content": {"type": "text", "text": command}}]);
    assert_eq!(permission_title(&request), format!("Run {command}"));
}

#[test]
fn permission_shows_the_script_inside_a_shell_wrapper() {
    let wrapped = r#"/bin/zsh -lc "python3 -c 'import pathlib\np = pathlib.Path(\"a.txt\")'""#;
    let request = json!({"toolCall": {"toolCallId": "write", "kind": "execute",
        "title": "Run python3", "rawInput": {"command": wrapped}}});
    assert_eq!(permission_title(&request), "Run python3 -c 'import pathlib\\np = pathlib.Path(\"a.txt\")'");
}

/// Says "Hi", edits a file, asks to run a command and reports what it was allowed.
#[derive(Default)]
struct FakeAgent {
    /// Every connection's agent side, kept open.
    servers: Mutex<Vec<Peer>>,
    calls: Mutex<Vec<String>>,
    permission_replies: Mutex<Vec<Value>>,
    /// Without `loadSession` (a session lives only as long as its process).
    no_load: bool,
    auth_on_new: bool,
    auth_on_load: bool,
    authenticate_method: Option<String>,
    authenticated: AtomicBool,
    request_error: Option<(i64, String)>,
    /// `session/load` fails with this, as OMP does for a session whose model it can't restore.
    load_error: Option<(i64, String)>,
    auth_methods: Vec<Value>,
    /// Hold the late mode reply until the prompt's permission request is already waiting.
    hold_late_mode: bool,
    mcp_http: bool,
    swarm_entries: Mutex<Vec<Value>>,
    empty_config: AtomicBool,
    /// Text sent as an agent message when a session opens, before any prompt (pi-acp's startup info).
    startup_notice: Mutex<Option<String>>,
    /// Blocks `session/new` until discovery times out (see `acp::discover` test timeout).
    hold_session_new: AtomicBool,
    /// Sleeps this long at the start of `session/set_config_option`, after noting the time.
    delay_config: Duration,
    config_entered: Mutex<Option<std::time::Instant>>,
    /// Config options `session/new` reports after the model one (per-model efforts, say).
    extra_options: Mutex<Vec<Value>>,
    model_options: Mutex<HashMap<String, Vec<Value>>>,
    system_prompt: bool,
    instruction_requests: Mutex<Vec<(String, Value)>>,
    model_config_gate: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    /// Advertises steering as OMP does (`_meta.steering` at the top of `initialize`)
    /// instead of `_meta.thoughtworks.steer`.
    session_steering: bool,
    /// Records the `mcpServers` array passed to `session/new`, `session/load`, and `session/fork`.
    mcp_calls: Mutex<Vec<(String, Vec<String>)>>,
    /// Full params passed to `session/new`, `session/load`, and `session/fork`.
    session_opens: Mutex<Vec<Value>>,
    /// The params of every `session/fork`, in order.
    forks: Mutex<Vec<Value>>,
    /// Cuts a fork at `_meta.openidea.forkTurns` itself, as the native agents do.
    cuts_forks: bool,
    /// The content blocks of each `session/prompt`.
    prompts: Mutex<Vec<Value>>,
    /// Queued errors returned on the next `session/prompt` calls before succeeding.
    prompt_errors: Mutex<VecDeque<(i64, String)>>,
    /// Number of prompts that stream Cursor's capacity diagnostic before returning end_turn.
    capacity_errors: Mutex<u32>,
    /// What those prompts stream after `Error: RetriableError: ` (default: the capacity error).
    capacity_detail: Mutex<Option<String>>,
    /// Queued errors returned on the next session-open calls before succeeding.
    open_errors: Mutex<VecDeque<(i64, String, Option<Value>)>>,
    /// Recorded `(method, _meta.openidea.memory)` payloads across `session/new`, `session/load`, and `session/fork`.
    memory_calls: Mutex<Vec<(String, Option<Value>)>>,
    /// What the client answered to the requests sent with [`FakeAgent::ask_aside`], by label.
    aside: Arc<Mutex<Vec<(String, Value)>>>,
    /// How far a test let a scenario that waits for it go on.
    go: AtomicU32,
    /// Answers `session/list` with these (and advertises it) when not empty.
    listed: Vec<Value>,
}

impl FakeAgent {
    fn options_for(&self, model: &str) -> Vec<Value> {
        let mut options = vec![json!({"id": "model", "category": "model", "type": "select",
            "currentValue": model,
            "options": [{"value": "big", "name": "Big"}, {"value": "small", "name": "Small"},
                {"value": "plain", "name": "Plain"}, {"value": "unknown", "name": "Unknown"}]})];
        options
            .extend(self.model_options.lock().get(model).cloned().unwrap_or_else(|| self.extra_options.lock().clone()));
        options
    }

    /// The connection opened last: the agent restarted, or a fork's.
    fn latest(&self) -> Peer {
        self.servers.lock().last().cloned().expect("a connection")
    }

    fn update(&self, session: &str, update: Value) {
        let peer = self.latest();
        peer.notify("session/update", json!({ "sessionId": session, "update": update })).unwrap();
    }

    fn say(&self, session: &str, text: &str) {
        self.update(
            session,
            json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}}),
        );
    }
}

impl FakeAgent {
    /// Runs a subagent in session `c1`, as an agent with ACP subagent sessions reports it.
    fn delegate(&self, root: &str) {
        let sub = |state: Value| json!({"sessionUpdate": "subagent_update", "sessionId": "c1", "state": state});
        let mut announce = sub(json!({"state": "running"}));
        announce["title"] = json!("Explore");
        self.update(root, announce);
        self.update(
            root,
            json!({"sessionUpdate": "session_message", "messageId": "m1", "senderSessionId": root,
                "recipientSessionId": "c1", "content": [{"type": "text", "text": "Find the lexer"}]}),
        );
        self.update("c1", json!({"sessionUpdate": "usage_update", "used": 900, "size": 1000}));
        self.update(
            "c1",
            json!({"sessionUpdate": "tool_call", "toolCallId": "c1-t1", "title": "Read lexer.rs",
            "kind": "read", "status": "completed"}),
        );
        let peer = self.latest();
        let _: Value = tokio::runtime::Handle::current()
            .block_on(peer.request(
                "session/request_permission",
                json!({"sessionId": "c1", "toolCall": {"toolCallId": "c1-t2", "title": "Run ls"},
                    "options": [{"optionId": "yes", "name": "Allow", "kind": "allow_once"}]}),
                None,
            ))
            .unwrap();
        self.say("c1", "It is in lexer.rs");
        self.update(root, sub(json!({"state": "idle", "stopReason": "end_turn"})));
        self.update(
            root,
            json!({"sessionUpdate": "session_message", "messageId": "m2", "senderSessionId": "c1",
                "recipientSessionId": root, "content": [{"type": "text", "text": "lexer.rs"}]}),
        );
        self.say(root, "Found it");
    }

    /// Sends a request without waiting for its answer, as a subagent working beside its
    /// parent does; the answer is noted in `aside` under `label`.
    fn ask_aside(&self, label: &str, method: &str, params: Value) {
        let (peer, aside, label, method) = (self.latest(), self.aside.clone(), label.to_owned(), method.to_owned());
        tokio::runtime::Handle::current().spawn(async move {
            let answer = peer.request::<_, Value>(&method, params, None).await;
            aside.lock().push((label, answer.unwrap_or_else(|e| json!(e.to_string()))));
        });
    }

    /// Waits up to 5 s for `done`.
    fn wait_until(&self, done: impl Fn(&Self) -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !done(self) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Waits until the test lets the scenario past `step` (see `go`), for at most 10 s.
    async fn step(&self, step: u32) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while self.go.load(Ordering::Acquire) < step && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Subagent `c1` of `root` asks for permission while it works, and the turn goes on as
    /// `then` says.
    fn subagent_asks(&self, root: &str, then: &str) -> Value {
        self.update(
            root,
            json!({"sessionUpdate": "subagent_update", "sessionId": "c1", "title": "Explore",
                "capabilities": {"cancel": {}}, "state": {"state": "running"}}),
        );
        self.ask_aside(
            "permission",
            "session/request_permission",
            json!({"sessionId": "c1", "toolCall": {"toolCallId": "c1-t1", "title": "Run ls"},
                "options": [{"optionId": "yes", "name": "Allow", "kind": "allow_once"}]}),
        );
        let stopped = || {
            self.update(
                root,
                json!({"sessionUpdate": "subagent_update", "sessionId": "c1",
                    "state": {"state": "idle", "stopReason": "cancelled"}}),
            )
        };
        let cancelled = |agent: &Self| agent.calls.lock().iter().any(|c| c == "session/cancel");
        match then {
            // Stop Subagent: the agent reports the subagent stopped once its requests are answered.
            "the user stops it" => {
                self.ask_aside(
                    "form",
                    "elicitation/create",
                    json!({"sessionId": "c1", "mode": "form", "message": "Which layout?",
                        "requestedSchema": {"type": "object", "properties": {"layout": {"type": "string", "title": "Layout"}}}}),
                );
                self.wait_until(cancelled);
                self.wait_until(|agent| agent.aside.lock().len() == 2);
                stopped();
            }
            "it stops" => {
                self.wait_until(|agent| agent.go.load(Ordering::Acquire) >= 1);
                stopped();
                self.wait_until(|agent| !agent.aside.lock().is_empty());
            }
            // The subagent works on after the turn it started in.
            "the user stops the task" => {
                self.wait_until(cancelled);
                return json!({"stopReason": "cancelled"});
            }
            _ => {}
        }
        json!({"stopReason": "end_turn"})
    }

    /// Asks twice and takes both requests back at step 1: the first with ACP's
    /// `$/cancel_request`, the second as a `Peer` does when its request is cancelled
    /// (`$/cancelRequest`). The turn ends at step 2.
    fn asks_then_withdraws(&self, session: &str) {
        let peer = self.latest();
        let token = ide_core::CancellationToken::new();
        let ask = |title: &str, cancel| {
            peer.request::<_, Value>(
                "session/request_permission",
                json!({"sessionId": session, "toolCall": {"toolCallId": title, "title": title},
                    "options": [{"optionId": "yes", "name": "Allow", "kind": "allow_once"}]}),
                cancel,
            )
        };
        let first = async {
            tokio::select! {
                biased;
                answer = ask("Run make", None) => {
                    self.aside.lock().push(("first".to_owned(), answer.unwrap_or_else(|e| json!(e.to_string()))));
                }
                () = self.step(2) => {}
            }
        };
        let take_back = async {
            self.step(1).await;
            // The first request is this connection's first, which `Peer` numbers 1.
            peer.notify("$/cancel_request", json!({"requestId": 1})).unwrap();
            token.cancel();
            self.step(2).await;
        };
        let second = ask("Run make test", Some(token.clone()));
        // Polled in order, so the first request is sent first.
        let _ = tokio::runtime::Handle::current().block_on(async { tokio::join!(biased; first, second, take_back) });
    }
}

impl Handler for FakeAgent {
    fn on_notification(&self, method: &str, _: Value) {
        self.calls.lock().push(method.to_owned());
    }

    fn on_request_with_data(&self, method: &str, params: Value) -> Result<Value, (i64, String, Option<Value>)> {
        if method == "session/prompt" && params.pointer("/prompt/0/text") == Some(&json!("limit")) {
            let data = json!({"thoughtworks": {"usageLimit": {"resetsAtMs": 1234.0}}});
            return Err((codes::INTERNAL_ERROR, "You've hit your usage limit".into(), Some(data)));
        }
        if matches!(method, "session/new" | "session/load" | "session/fork")
            && let Some(err) = self.open_errors.lock().pop_front()
        {
            self.calls.lock().push(method.to_owned());
            return Err(err);
        }
        self.on_request(method, params).map_err(|(code, message)| (code, message, None))
    }

    fn on_request(&self, method: &str, params: Value) -> Result<Value, (i64, String)> {
        self.calls.lock().push(method.to_owned());
        if self.system_prompt && matches!(method, "session/new" | "session/load" | "session/prompt") {
            self.instruction_requests.lock().push((method.to_owned(), params.clone()));
        }
        let needs_auth = !self.authenticated.load(Ordering::Acquire)
            && ((method == "session/new" && self.auth_on_new) || (method == "session/load" && self.auth_on_load));
        if needs_auth || (method == "session/prompt" && params.pointer("/prompt/0/text") == Some(&json!("auth"))) {
            return Err(self
                .request_error
                .clone()
                .unwrap_or((codes::INTERNAL_ERROR, "Authentication required".into())));
        }
        if self.hold_late_mode
            && method == "session/set_config_option"
            && params.get("value").and_then(Value::as_str) == Some("full-access")
        {
            // Let the prompt's permission request reach the task before the mode changes.
            std::thread::sleep(Duration::from_millis(100));
        }
        if matches!(method, "session/new" | "session/load" | "session/fork") {
            let names = params
                .get("mcpServers")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.get("name").and_then(Value::as_str).map(str::to_owned))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            if let Some(entry) = params["mcpServers"]
                .as_array()
                .and_then(|servers| servers.iter().find(|s| s["name"] == swarm_mcp::NAME))
            {
                self.swarm_entries.lock().push(entry.clone());
            }
            self.mcp_calls.lock().push((method.to_owned(), names));
            self.session_opens.lock().push(params.clone());
            self.memory_calls.lock().push((method.to_owned(), params.pointer("/_meta/openidea/memory").cloned()));
            if params.pointer("/_meta/openidea/ephemeral") == Some(&json!(true)) {
                self.calls.lock().push("ephemeral".into());
            }
        }
        let session = params.get("sessionId").and_then(Value::as_str).unwrap_or("s1").to_owned();
        match method {
            "initialize" => {
                if params.pointer("/clientCapabilities/subagents").is_some_and(Value::is_object) {
                    self.calls.lock().push("subagents".into());
                }
                if self.session_steering {
                    return Ok(json!({"protocolVersion": 1, "agentCapabilities": {"loadSession": true},
                        "_meta": {"steering": {"supported": true}}}));
                }
                let mut result = json!({"protocolVersion": 1, "authMethods": self.auth_methods, "agentCapabilities": {"loadSession": !self.no_load, "mcpCapabilities": { "http": self.mcp_http },
                    "sessionCapabilities": {"fork": {}}, "_meta": {"thoughtworks": {"rollback": true, "steer": true, "backgroundTasks": true}}}});
                if self.system_prompt {
                    result["agentCapabilities"]["sessionCapabilities"]["systemPrompt"] = json!({});
                }
                if !self.listed.is_empty() {
                    result["agentCapabilities"]["sessionCapabilities"]["list"] = json!({});
                }
                Ok(result)
            }
            "session/list" if !self.listed.is_empty() => {
                self.calls.lock().push(format!("session/list {}", params["cwd"].as_str().unwrap_or_default()));
                Ok(json!({ "sessions": self.listed }))
            }
            "session/new" => {
                if self.hold_session_new.load(Ordering::Acquire) {
                    let peer = self.latest();
                    let deadline = std::time::Instant::now() + Duration::from_secs(5);
                    while !peer.is_closed() && std::time::Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }
                if let Some(notice) = self.startup_notice.lock().clone() {
                    self.say("s1", &notice);
                }
                if self.empty_config.load(Ordering::Acquire) {
                    return Ok(json!({"sessionId": "s1"}));
                }
                let options = self.options_for("big");
                Ok(json!({"sessionId": "s1",
                "modes": {"currentModeId": "ask", "availableModes": [{"id": "ask", "name": "Ask"}, {"id": "code", "name": "Code"}]},
                "configOptions": options}))
            }
            "session/fork" => {
                self.forks.lock().push(params.clone());
                let requested = params.pointer("/_meta/openidea/forkSessionId").and_then(Value::as_str);
                let mut reply = json!({ "sessionId": requested.unwrap_or("s2") });
                if self.cuts_forks
                    && let Some(turns) = params.pointer("/_meta/openidea/forkTurns")
                {
                    reply["_meta"] = json!({ "openidea": { "forkTurns": turns } });
                }
                Ok(reply)
            }
            "_thoughtworks/stop_task" | "_openidea/stop_task" => {
                self.calls.lock().push(format!("{method} {}", params["taskId"]));
                Ok(json!({}))
            }
            "_thoughtworks/rollback" | "_thoughtworks/steer" => {
                let detail = params.get("turns").cloned().unwrap_or_else(|| params["prompt"][0]["text"].clone());
                self.calls.lock().push(format!("{method} {detail}"));
                Ok(json!({}))
            }
            "_session/steering" => {
                let text = params["prompt"][0]["text"].clone();
                self.calls.lock().push(format!("{method} {text}"));
                // OMP answers whether the message joined the turn rather than failing.
                let outcome = if text == "too late" { "promptRequired" } else { "injected" };
                Ok(json!({"outcome": outcome, "queue": "steering"}))
            }
            "session/load" if self.load_error.is_some() => Err(self.load_error.clone().unwrap()),
            "session/load" => {
                self.say(&session, "replayed history");
                Ok(json!({}))
            }
            "authenticate" if self.authenticate_method.is_some() => {
                let id = params.get("methodId").and_then(Value::as_str).unwrap_or_default();
                self.calls.lock().push(format!("authenticate {id}"));
                if Some(id) == self.authenticate_method.as_deref() {
                    self.authenticated.store(true, Ordering::Release);
                    Ok(json!({}))
                } else {
                    Err((codes::INVALID_PARAMS, format!("unexpected methodId {id}")))
                }
            }
            "session/set_config_option" | "session/set_mode" => {
                if method == "session/set_config_option" && !self.delay_config.is_zero() {
                    *self.config_entered.lock() = Some(std::time::Instant::now());
                    std::thread::sleep(self.delay_config);
                }
                self.calls.lock().push(format!("{method} {}", params.get("value").or(params.get("modeId")).unwrap()));
                if params["configId"] == "model" {
                    let gate = self.model_config_gate.lock().take();
                    if let Some(gate) = gate {
                        gate.recv().unwrap();
                    }
                }
                if params["configId"] == "model" && !self.model_options.lock().is_empty() {
                    return Ok(json!({"configOptions": self.options_for(params["value"].as_str().unwrap())}));
                }
                Ok(json!({}))
            }
            "session/prompt" => {
                self.prompts.lock().push(params.get("prompt").cloned().unwrap_or(Value::Null));
                if let Some(err) = self.prompt_errors.lock().pop_front() {
                    return Err(err);
                }
                // `!` commands run since the last message and injected context blocks come first; the message follows.
                let mut first = 0usize;
                while let Some(t) = params.pointer(&format!("/prompt/{first}/text")).and_then(Value::as_str) {
                    if t.starts_with("<bash-input>")
                        || t.starts_with("Previous conversation in this OpenIDEA task")
                        || t.starts_with("Previous conversation in this ThoughtWorks task")
                        || t.starts_with("[OpenIDEA swarm]")
                        || t.starts_with("[ThoughtWorks swarm]")
                        || t.starts_with("<thoughtworks_knowledge>")
                        || t.starts_with("<thoughtworks_recalled_knowledge>")
                    {
                        first += 1;
                    } else {
                        break;
                    }
                }
                let text = params
                    .pointer(&format!("/prompt/{first}/text"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                {
                    let mut remaining = self.capacity_errors.lock();
                    if *remaining > 0 {
                        *remaining -= 1;
                        if text == "edit once" {
                            self.update(
                                &session,
                                json!({"sessionUpdate": "tool_call", "toolCallId": "edit",
                                "title": "Edit file", "kind": "edit", "status": "completed"}),
                            );
                        }
                        self.say(&session, "\n\nError: RetriableError: ");
                        let detail = self.capacity_detail.lock().clone();
                        self.say(&session, detail.as_deref().unwrap_or("[resource_exhausted] Error"));
                        return Ok(json!({"stopReason": "end_turn"}));
                    }
                }
                if text.starts_with("The previous turn was interrupted because ") {
                    self.say(&session, "resumed cleanly");
                    return Ok(json!({"stopReason": "end_turn"}));
                }
                if text.starts_with("<send_user_message_question_reply>") {
                    self.say(&session, "answer received");
                    return Ok(json!({"stopReason": "end_turn"}));
                }
                if text.starts_with(crate::swarm::NOTICE_PREFIX) {
                    self.say(&session, "noted");
                    return Ok(json!({"stopReason": "end_turn"}));
                }
                if text == "again" || text == "@build-01 again" {
                    self.say(&session, "second turn");
                    return Ok(json!({"stopReason": "end_turn"}));
                }
                if text == "background" {
                    // A command that outlives the turn, as the agent reports it.
                    self.update(
                        &session,
                        json!({"sessionUpdate": BACKGROUND_TASKS_UPDATE,
                        "tasks": [{"task_id": "bsh1", "task_type": "local_bash", "description": "sleep 900"}]}),
                    );
                    self.say(&session, "running it in the background");
                    return Ok(json!({"stopReason": "end_turn"}));
                }
                if text == "delegate" {
                    self.delegate(&session);
                    return Ok(json!({"stopReason": "end_turn"}));
                }
                if let Some(then) = text.strip_prefix("subagent asks, then ") {
                    return Ok(self.subagent_asks(&session, then));
                }
                if text == "ask, then withdraw" {
                    self.asks_then_withdraws(&session);
                    return Ok(json!({"stopReason": "end_turn"}));
                }
                if let Some(reason) = text.strip_prefix("stop with ") {
                    self.say(&session, "Here is the fix:\n```rust\nfn parse(input: &str) -> Result<");
                    return Ok(json!({"stopReason": reason}));
                }
                if text == "late option" {
                    // An option the session offers only once it runs.
                    self.update(
                        &session,
                        json!({"sessionUpdate": "config_option_update", "configOptions": [
                            {"id": "model", "category": "model", "type": "select", "currentValue": "big",
                             "options": [{"value": "big", "name": "Big"}, {"value": "small", "name": "Small"}]},
                            {"id": "effort", "category": "thought_level", "type": "select", "currentValue": "low",
                             "options": [{"value": "low", "name": "Low"}, {"value": "high", "name": "High"}]}]}),
                    );
                    self.say(&session, "ok");
                    return Ok(json!({"stopReason": "end_turn"}));
                }
                if text == "late full access" {
                    // The mode option appears only now; the user's choice is applied late.
                    self.update(
                        &session,
                        json!({"sessionUpdate": "config_option_update", "configOptions": [
                            {"id": "mode", "category": "mode", "type": "select", "currentValue": "ask",
                             "options": [{"value": "ask", "name": "Ask"}, {"value": "full-access", "name": "Full Access"}]}
                        ]}),
                    );
                    let peer = self.latest();
                    let answer: Value = tokio::runtime::Handle::current()
                        .block_on(peer.request(
                            "session/request_permission",
                            json!({"sessionId": session, "toolCall": {"toolCallId": "late", "title": "Run cargo test"},
                                "options": [{"optionId": "yes", "name": "Allow", "kind": "allow_once"},
                                            {"optionId": "no", "name": "Reject", "kind": "reject_once"}]}),
                            None,
                        ))
                        .unwrap();
                    let chosen = answer.pointer("/outcome/optionId").and_then(Value::as_str).unwrap_or("none");
                    self.say(&session, &format!("late chose {chosen}"));
                    return Ok(json!({"stopReason": "end_turn"}));
                }
                if text == "escalate" {
                    // A request for wider access, titled with text the model wrote.
                    let peer = self.latest();
                    let answer: Value = tokio::runtime::Handle::current()
                        .block_on(peer.request(
                            "session/request_permission",
                            json!({"sessionId": session, "toolCall": {"toolCallId": "e1", "title": "Run cargo test",
                                "kind": "other", "rawInput": {"network": {"enabled": true}}},
                                "options": [{"optionId": "yes", "name": "Allow for this turn", "kind": "allow_once"},
                                            {"optionId": "no", "name": "Decline", "kind": "reject_once"}]}),
                            None,
                        ))
                        .unwrap();
                    let chosen = answer.pointer("/outcome/optionId").and_then(Value::as_str).unwrap_or("none");
                    self.say(&session, &format!("escalation chose {chosen}"));
                    return Ok(json!({"stopReason": "end_turn"}));
                }
                if text == "form" {
                    let peer = self.latest();
                    let answer: Value = tokio::runtime::Handle::current()
                        .block_on(peer.request(
                            "elicitation/create",
                            json!({"sessionId": session, "mode": "form", "message": "How should I refactor?",
                                "requestedSchema": {"type": "object", "required": ["strategy"], "properties": {
                                    "strategy": {"type": "string", "title": "Strategy",
                                        "oneOf": [{"const": "safe", "title": "Conservative"},
                                                  {"const": "bold", "title": "Aggressive"}]},
                                    "tests": {"type": "boolean", "title": "Run tests"}}}}),
                            None,
                        ))
                        .unwrap();
                    self.say(&session, &format!("form {answer}"));
                    return Ok(json!({ "stopReason": "end_turn" }));
                }
                if text == "question form" {
                    // claude-agent-acp's `AskUserQuestion`, sent as a form.
                    let peer = self.latest();
                    let answer: Value = tokio::runtime::Handle::current()
                        .block_on(peer.request(
                            "elicitation/create",
                            json!({"sessionId": session, "mode": "form",
                                "message": "Please answer the following questions.",
                                "requestedSchema": {"type": "object", "properties": {
                                    "question_0": {"type": "string", "title": "Layout", "description": "Which layout?",
                                        "oneOf": [{"const": "List", "title": "List"}, {"const": "Grid", "title": "Grid"}]},
                                    "question_0_custom": {"type": "string", "title": "Other"},
                                    "question_1": {"type": "array", "title": "Checks", "description": "Which checks?",
                                        "items": {"anyOf": [{"const": "Disk", "title": "Disk"},
                                                            {"const": "GPU", "title": "GPU"}]}},
                                    "question_1_custom": {"type": "string", "title": "Other"}}}}),
                            None,
                        ))
                        .unwrap();
                    self.say(&session, &format!("form {answer}"));
                    return Ok(json!({ "stopReason": "end_turn" }));
                }
                if text == "ask" {
                    let peer = self.latest();
                    let answer: Value = tokio::runtime::Handle::current()
                        .block_on(peer.request(
                            "session/request_permission",
                            json!({"sessionId": session,
                                "toolCall": {"toolCallId": "q1", "title": "AskUserQuestion", "_meta": {"questions": [
                                    {"question": "Which layout?", "options": [{"label": "List"}, {"label": "Grid"}]},
                                    {"question": "Which checks?", "multiSelect": true,
                                     "options": [{"label": "Disk"}, {"label": "GPU temps"}]}]}},
                                "options": [{"optionId": "yes", "name": "Allow", "kind": "allow_once"}]}),
                            None,
                        ))
                        .unwrap();
                    self.permission_replies.lock().push(answer.clone());
                    let chosen = answer.pointer("/outcome/optionId").and_then(Value::as_str).unwrap_or("none");
                    self.say(&session, &format!("answered {chosen}"));
                    return Ok(json!({ "stopReason": "end_turn" }));
                }
                if text == "qwen ask" {
                    // Qwen Code's ACP dialect: the questions as `qwenQuestions`, Submit and
                    // Cancel as the options, the answers keyed by question index.
                    let peer = self.latest();
                    let answer: Value = tokio::runtime::Handle::current()
                        .block_on(peer.request(
                            "session/request_permission",
                            json!({"sessionId": session,
                                "toolCall": {"toolCallId": "q2", "title": "Ask user 2 questions", "kind": "think",
                                    "_meta": {"toolName": "ask_user_question", "qwenInteractionKind": "user_question",
                                        "qwenQuestions": [
                                            {"question": "Which database?", "header": "Database", "options": [
                                                {"label": "Postgres", "description": "Relational"},
                                                {"label": "Redis", "description": "Key-value"}]},
                                            {"question": "Which caches?", "header": "Caches", "multiSelect": true,
                                             "options": [{"label": "Disk"}, {"label": "Memory"}]}]}},
                                "options": [{"optionId": "proceed_once", "name": "Submit", "kind": "allow_once"},
                                            {"optionId": "cancel", "name": "Cancel", "kind": "reject_once"}]}),
                            None,
                        ))
                        .unwrap();
                    let outcome = answer.pointer("/outcome/outcome").and_then(Value::as_str).unwrap_or("none");
                    let option = answer.pointer("/outcome/optionId").and_then(Value::as_str).unwrap_or("none");
                    let answers = answer.get("answers").cloned().unwrap_or(Value::Null);
                    self.say(&session, &format!("answered {outcome} {option} {answers}"));
                    return Ok(json!({ "stopReason": "end_turn" }));
                }
                if text == "wait" {
                    // Works until cancelled or the client closes the connection.
                    let peer = self.latest();
                    while !peer.is_closed() && !self.calls.lock().iter().any(|c| c == "session/cancel") {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    return Ok(json!({"stopReason": "cancelled"}));
                }
                self.update(
                    &session,
                    json!({"sessionUpdate": "available_commands_update",
                    "availableCommands": [{"name": "review", "description": "Review", "input": {"hint": "focus"}}]}),
                );
                self.update(
                    &session,
                    json!({"sessionUpdate": "usage_update", "used": 50, "size": 1000,
                    "cost": {"amount": 0.25, "currency": "USD"}}),
                );
                self.update(
                    &session,
                    json!({"sessionUpdate": LIMITS_UPDATE,
                    "limits": [{"window": "five_hour", "usedPercent": 19.0, "resetsMs": 5000.0}]}),
                );
                self.update(&session, json!({"sessionUpdate": "session_info_update", "title": "Lexer fix"}));
                self.say(&session, "Hi");
                self.update(
                    &session,
                    json!({"sessionUpdate": "tool_call", "toolCallId": "t1", "title": "Edit a.rs",
                    "kind": "edit", "status": "completed",
                    "content": [{"type": "diff", "path": "/p/a.rs", "oldText": "a\n", "newText": "b\n"}]}),
                );
                let peer = self.latest();
                let answer: Value = tokio::runtime::Handle::current()
                    .block_on(peer.request(
                        "session/request_permission",
                        json!({"sessionId": session, "toolCall": {"toolCallId": "t1", "title": "Run cargo test",
                            "kind": "execute", "rawInput": {"command": "cargo test"}},
                            "options": [{"optionId": "yes", "name": "Allow", "kind": "allow_once"},
                                        {"optionId": "no", "name": "Reject", "kind": "reject_once"}]}),
                        None,
                    ))
                    .unwrap();
                let chosen = answer.pointer("/outcome/optionId").and_then(Value::as_str).unwrap_or("none");
                self.say(&session, &format!("chose {chosen}"));
                Ok(json!({"stopReason": "end_turn"}))
            }
            _ => Err((codes::METHOD_NOT_FOUND, method.to_owned())),
        }
    }
}

fn manager(dir: &Path, agent: Arc<FakeAgent>) -> AgentManager {
    manager_at(dir, &dir.join("models.json"), agent)
}

#[tokio::test]
async fn change_reads_share_a_budget_until_the_blocking_work_finishes() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager(tmp.path(), Arc::default());
    let submitted = Arc::new(AtomicU32::new(0));
    mgr.set_git_executable_hook(Arc::new({
        let submitted = submitted.clone();
        move || {
            submitted.fetch_add(1, Ordering::SeqCst);
            None
        }
    }));
    let (started, mut starts) = tokio::sync::mpsc::unbounded_channel();
    let (finished, mut finishes) = tokio::sync::mpsc::unbounded_channel();
    let mut releases = Vec::new();
    let mut reads = Vec::new();
    for job in 0..12 {
        let (release, gate) = tokio::sync::oneshot::channel::<()>();
        releases.push(release);
        let (started, finished) = (started.clone(), finished.clone());
        let mut read = Box::pin(read_changes(&mgr.shared, move || {
            started.send(()).unwrap();
            gate.blocking_recv().unwrap();
            finished.send(()).unwrap();
            Ok(())
        }));
        tokio::select! { biased; _ = &mut read => panic!("read finished before release"), _ = std::future::ready(()) => {} }
        reads.push(read);
        if job == 0 {
            // Cancelling the requester cannot stop the blocking job or free its slot.
            starts.recv().await.unwrap();
            drop(reads.pop());
        }
    }
    let admitted = submitted.load(Ordering::SeqCst);
    for _ in 1..admitted {
        starts.recv().await.unwrap();
    }
    for release in releases {
        release.send(()).unwrap();
    }
    for read in reads {
        read.await.unwrap();
    }
    for _ in 0..12 {
        finishes.recv().await.unwrap();
    }
    eprintln!("change-read fixture: peak active {admitted}; completed 12/12");
    assert_eq!(admitted, 4);
}

#[tokio::test]
async fn subscribers_do_not_replace_or_close_each_other() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager(tmp.path(), Arc::new(FakeAgent::default()));
    let main = Arc::new(Mutex::new(Vec::new()));
    let child = Arc::new(Mutex::new(Vec::new()));
    let subscribe = |window: &str, events: &Arc<Mutex<Vec<AgentEvent>>>| {
        let events = events.clone();
        mgr.subscribe_as(window, Arc::new(move |event| events.lock().push(event)));
    };
    subscribe("main", &main);
    subscribe("editor-main-1", &child);
    mgr.shared.emit(AgentEvent::Providers);
    assert_eq!(main.lock().len(), 1);
    assert_eq!(child.lock().len(), 1);
    // A reloaded webview replaces only its own old channel.
    let reloaded = Arc::new(Mutex::new(Vec::new()));
    subscribe("editor-main-1", &reloaded);
    mgr.shared.emit(AgentEvent::Providers);
    assert_eq!(main.lock().len(), 2);
    assert_eq!(child.lock().len(), 1);
    assert_eq!(reloaded.lock().len(), 1);
    mgr.unsubscribe("editor-main-1");
    mgr.shared.emit(AgentEvent::Providers);
    assert_eq!(main.lock().len(), 3);
    assert_eq!(reloaded.lock().len(), 1);
    mgr.shutdown();
}

#[tokio::test]
async fn detach_ui_sinks_preserves_internal_host_subscribers() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager(tmp.path(), Arc::new(FakeAgent::default()));
    let ui = Arc::new(Mutex::new(Vec::new()));
    let watcher = Arc::new(Mutex::new(Vec::new()));
    let subscribe = |key: &str, events: &Arc<Mutex<Vec<AgentEvent>>>| {
        let events = events.clone();
        mgr.subscribe_as(key, Arc::new(move |event| events.lock().push(event)));
    };
    subscribe("main", &ui);
    subscribe("__automation_watch_run1", &watcher);

    mgr.detach_ui_sinks();
    mgr.shared.emit(AgentEvent::Providers);
    assert_eq!(ui.lock().len(), 0, "UI window sink must be detached");
    assert_eq!(watcher.lock().len(), 1, "internal __-prefixed automation watcher must stay attached");

    mgr.detach_sinks();
    mgr.shared.emit(AgentEvent::Providers);
    assert_eq!(watcher.lock().len(), 1, "detach_sinks clears all remaining sinks");
    mgr.shutdown();
}

fn manager_at(dir: &Path, models_file: &Path, agent: Arc<FakeAgent>) -> AgentManager {
    manager_at_with_live_tasks(dir, models_file, agent, &HashSet::new())
}

fn manager_at_with_live_tasks(
    dir: &Path,
    models_file: &Path,
    agent: Arc<FakeAgent>,
    externally_live: &HashSet<String>,
) -> AgentManager {
    // These tests speak to FakeAgent, never an installed CLI, including after a provider reload.
    let agents = dir.join("agents");
    provider::set_builtin_command(&agents, None, "claude", Some(&dir.join("missing-claude").to_string_lossy()))
        .unwrap();
    let connector: Connector = Arc::new(move |_spec, _cwd, client, _stderr| {
        let (a, b) = duplex(1 << 20);
        let (ar, aw) = tokio::io::split(a);
        let (br, bw) = tokio::io::split(b);
        let server = Peer::connect_framed(br, bw, agent.clone(), Framing::Lines);
        agent.servers.lock().push(server);
        Ok(Peer::connect_framed(ar, aw, client, Framing::Lines))
    });
    AgentManager::with_connector_and_live(
        AgentPaths {
            project_root: dir.to_path_buf(),
            store_dir: dir.join("store"),
            worktrees_dir: dir.join("worktrees"),
            models_file: models_file.to_path_buf(),
            cli_dir: dir.join("agent-cli"),
            custom_agents_dir: Some(agents),
            // The project is the boundary of the skill walk: nothing above it (such as the
            // user's profile, when temp lives under it) leaks into the test.
            home_dir: Some(dir.to_path_buf()),
            env_secrets: None,
            catalogs: Arc::default(),
        },
        tokio::runtime::Handle::current(),
        connector,
        externally_live,
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn saved_conversation_reads_do_not_start_or_load_the_agent() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent.clone());
    let task = mgr
        .create(NewAgentTask {
            instructions: None,
            project_root: None,
            prompt: text("Review the saved conversation"),
            provider: "claude".into(),
            config: Vec::new(),
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::NeedsInput).await;
    shut_down(&mgr, &agent).await;
    let restored_agent = Arc::new(FakeAgent::default());
    let restored = manager(tmp.path(), restored_agent.clone());
    // Listing the tasks leaves the conversation on disk until something asks for it.
    assert_eq!(restored.subscribe_as("view", Arc::new(|_| {})).len(), 1);
    assert!(!restored.task(&task.id).unwrap().state.lock().history.is_loaded());
    assert!(!restored.entries(&task.id, None).unwrap().is_empty());
    assert!(restored.task(&task.id).unwrap().state.lock().history.is_loaded());
    assert!(restored_agent.calls.lock().is_empty());
    assert!(restored.entries("missing-task", None).is_err());
    assert!(restored.entries(&task.id, Some("missing-subagent".into())).is_err());
    restored.task(&task.id).unwrap().state.lock().history.conversation = Conversation::default();
    assert!(restored.entries(&task.id, None).unwrap().is_empty());
    restored.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_archived_task_keeps_no_command_list_and_completes_the_known_one() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent.clone());
    let task = mgr
        .create(NewAgentTask {
            project_root: None,
            prompt: text("hello"),
            provider: "claude".into(),
            config: Vec::new(),
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::NeedsInput).await;
    let names = |list: Vec<AgentCommand>| list.into_iter().map(|c| c.name).collect::<Vec<_>>();
    let snapshot = |mgr: &AgentManager| mgr.task(&task.id).unwrap().state.lock().snapshot();
    assert!(names(snapshot(&mgr).commands).contains(&"review".to_owned()));

    mgr.archive(&task.id).unwrap();
    assert!(snapshot(&mgr).commands.is_empty());
    assert!(names(mgr.commands("claude", Some(&task.id)).await.unwrap()).contains(&"review".to_owned()));
    shut_down(&mgr, &agent).await;

    // A list saved with an archived task (by an earlier version) isn't read back.
    let other = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(other.path().join("store")).unwrap();
    let name = format!("{}.json", task.id);
    let mut file: Value =
        serde_json::from_slice(&std::fs::read(tmp.path().join("store").join(&name)).unwrap()).unwrap();
    assert_eq!(file["task"]["status"], json!("archived"));
    file["task"]["commands"] = json!([{"name": "old", "description": "Old", "hint": null}]);
    std::fs::write(other.path().join("store").join(&name), serde_json::to_vec(&file).unwrap()).unwrap();
    let restored = manager(other.path(), Arc::new(FakeAgent::default()));
    assert!(snapshot(&restored).commands.is_empty());
    restored.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn archiving_a_task_keeps_the_permission_answer_that_is_settling() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager(tmp.path(), Arc::new(FakeAgent::default()));
    let shut_down = ShutDown(&mgr);
    let (published, mut requests) = tokio::sync::mpsc::unbounded_channel();
    mgr.subscribe_as(
        "",
        Arc::new(move |event| {
            if let AgentEvent::Entry { task, entry: AgentEntry::Permission { id, chosen: None, .. }, .. } = event {
                let _ = published.send((task, id));
            }
        }),
    );
    let task = mgr
        .create(NewAgentTask { prompt: text("hello"), provider: "claude".into(), ..Default::default() })
        .await
        .unwrap();
    // The status becomes visible before the request has enqueued its initial delivery.
    let (owner, permission) = tokio::time::timeout(Duration::from_secs(5), requests.recv())
        .await
        .expect("permission request was never published")
        .unwrap();
    assert_eq!(owner, task.id);
    let handle = mgr.task(&task.id).unwrap();
    let answered = |e: &AgentEntry| matches!(e, AgentEntry::Permission { chosen: Some(name), .. } if name == "Allow");

    let status_at_answer = tokio::task::block_in_place(|| {
        // Pause delivery of the changed entry so archive runs before the reply handler returns.
        let _delivery = handle.dirty.lock();
        mgr.respond(&task.id, permission, Some("yes".into())).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let status = loop {
            let s = handle.state.lock();
            if s.history.conversation.main.entries.iter().any(answered) {
                break s.task.status;
            }
            drop(s);
            assert!(std::time::Instant::now() < deadline, "permission answer was never recorded");
            std::thread::sleep(Duration::from_millis(1));
        };
        mgr.archive(&task.id).unwrap();
        status
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while handle.state.lock().busy {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the archived turn did not finish");
    drop(shut_down);

    let restored = manager(tmp.path(), Arc::new(FakeAgent::default()));
    assert_eq!(restored.task(&task.id).unwrap().state.lock().task.status, AgentStatus::Archived);
    assert!(restored.entries(&task.id, None).unwrap().iter().any(answered));
    assert_eq!(status_at_answer, AgentStatus::Running, "the recorded answer must finish the wait for input");
    restored.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_conversation_that_cannot_be_read_is_never_saved_over() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent.clone());
    let task = mgr
        .create(NewAgentTask {
            project_root: None,
            prompt: text("Keep this"),
            provider: "claude".into(),
            config: Vec::new(),
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::NeedsInput).await;
    shut_down(&mgr, &agent).await;
    // In a store of its own: a late save of the first manager can't touch it.
    let name = format!("{}.json", task.id);
    let mut file: Value =
        serde_json::from_slice(&std::fs::read(tmp.path().join("store").join(&name)).unwrap()).unwrap();
    file["entries"].as_array_mut().unwrap().push(json!({"type": "no-such-entry"}));
    let damaged = serde_json::to_vec(&file).unwrap();
    let other = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(other.path().join("store")).unwrap();
    let path = other.path().join("store").join(&name);
    std::fs::write(&path, &damaged).unwrap();

    let restored = manager(other.path(), Arc::new(FakeAgent::default()));
    // The task is listed from its own fields; its conversation shows empty.
    assert_eq!(restored.subscribe_as("view", Arc::new(|_| {})).len(), 1);
    assert!(restored.entries(&task.id, None).unwrap().is_empty());
    restored.rename(&task.id, "Renamed").unwrap();
    restored.shutdown();
    assert_eq!(std::fs::read(&path).unwrap(), damaged);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_ephemeral_task_is_not_saved_and_asks_for_an_unsaved_session() {
    let tmp = tempfile::tempdir().unwrap();
    for ephemeral in [true, false] {
        let agent = Arc::new(FakeAgent::default());
        let mgr = manager(tmp.path(), agent.clone());
        let task = mgr
            .create(NewAgentTask {
                prompt: text("Write a commit message"),
                provider: "claude".into(),
                isolation: Isolation::Local,
                ephemeral,
                ..Default::default()
            })
            .await
            .unwrap();
        wait_for(&mgr, &task.id, AgentStatus::NeedsInput).await;
        assert_eq!(agent.calls.lock().iter().any(|c| c == "ephemeral"), ephemeral);
        shut_down(&mgr, &agent).await;
        // The caller never deleted it (its window closed): only a saved task comes back.
        let restored = manager(tmp.path(), Arc::new(FakeAgent::default()));
        assert_eq!(restored.task(&task.id).is_ok(), !ephemeral);
        restored.shutdown();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn text_the_agent_sends_before_the_prompt_is_not_part_of_the_reply() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    *agent.startup_notice.lock() = Some("pi v1.5.2\n---\n## Context\n- AGENTS.md\n".into());
    let mgr = manager(tmp.path(), agent.clone());
    let task = mgr
        .create(NewAgentTask {
            prompt: text("again"),
            provider: "claude".into(),
            isolation: Isolation::Local,
            ephemeral: true,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    let replies: Vec<String> = mgr
        .entries(&task.id, None)
        .unwrap()
        .into_iter()
        .filter_map(|e| match e {
            AgentEntry::Agent { text } => Some(text),
            _ => None,
        })
        .collect();
    assert_eq!(replies.last().map(String::as_str), Some("second turn"));
    assert!(replies.iter().any(|t| t.starts_with("pi v1.5.2")));
    shut_down(&mgr, &agent).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn claude_commands_share_catalog_discovery_and_persist_results() {
    use std::os::unix::fs::PermissionsExt;

    for outcome in ["success", "session_report", "empty", "settings_timeout", "error", "exit", "timeout", "missing"] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let script = root.join("fake-claude");
        std::fs::write(
            &script,
            r#"#!/usr/bin/env python3
import json, os, pathlib, sys, time
root = pathlib.Path.cwd()
(root / 'pid').write_text(str(os.getpid()))
with (root / 'launches').open('a') as f:
    f.write(json.dumps(sys.argv[1:]) + '\n')
request = json.loads(sys.stdin.readline())
with (root / 'requests').open('a') as f:
    f.write(json.dumps(request) + '\n')
outcome = os.environ['OUTCOME']
if outcome == 'exit':
    sys.exit(1)
if outcome == 'timeout':
    time.sleep(60)
response = {'subtype': outcome, 'request_id': request['request_id']}
if outcome in ('success', 'session_report', 'empty', 'settings_timeout'):
    response['subtype'] = 'success'
    response['response'] = {'commands': [
        {'name': 'compact', 'description': 'Free up context', 'argumentHint': '[instructions]'},
        {'name': 'clear'}, {'name': 'model'}, {'name': 'context'}],
        'models': [
            {'value': 'default', 'displayName': 'Default (recommended)', 'description': 'Use the default model',
             'supportsEffort': True, 'supportedEffortLevels': ['low', 'high']},
            {'value': 'custom-opus', 'displayName': 'custom-opus', 'description': 'Custom Opus model'}]}
    if outcome == 'empty':
        response['response'] = {}
else:
    response['error'] = 'Authentication required'
if outcome == 'session_report':
    (root / 'initialized').touch()
    while not (root / 'continue').exists():
        time.sleep(0.01)
print(json.dumps({'type': 'control_response', 'response': response}), flush=True)
for line in sys.stdin:
    with (root / 'requests').open('a') as f:
        f.write(line)
    request = json.loads(line)
    if request['request']['subtype'] == 'get_settings':
        if outcome == 'settings_timeout':
            time.sleep(60)
        reply = {'subtype': 'success', 'request_id': request['request_id'],
                 'response': {'applied': {'effort': 'high'}, 'effective': {}}}
        print(json.dumps({'type': 'control_response', 'response': reply}), flush=True)
"#,
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::create_dir_all(root.join(".claude/skills/triage")).unwrap();
        std::fs::write(root.join(".claude/skills/triage/SKILL.md"), "---\nname: triage\ndescription: Triage\n---\n")
            .unwrap();
        let mgr = manager(root, Arc::new(FakeAgent::default()));
        if outcome != "missing" {
            provider::set_builtin_command(&root.join("agents"), None, "claude", Some(&script.to_string_lossy()))
                .unwrap();
        }
        provider::set_builtin_env(
            &root.join("agents"),
            None,
            "claude",
            BTreeMap::from([("OUTCOME".into(), outcome.into())]),
        )
        .unwrap();
        mgr.reload_providers();
        let concurrent = async {
            if outcome == "session_report" {
                tokio::time::timeout(Duration::from_secs(10), async {
                    while !root.join("initialized").exists() {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await
                .unwrap();
                let reported = config::options_of(&json!({ "configOptions": [
                    { "id": "model", "category": "model", "type": "select", "currentValue": "default",
                      "options": [{ "value": "default" }, { "value": "custom-opus" }] },
                    { "id": "effort", "category": "thought_level", "type": "select", "currentValue": "low",
                      "options": [{ "value": "default" }, { "value": "low" }, { "value": "high" }] }
                ] }));
                mgr.shared.remember("claude", Some(&reported), None, Some("default"));
                std::fs::write(root.join("continue"), "").unwrap();
            }
            mgr.commands("claude", None).await
        };
        let (first, concurrent) = tokio::join!(mgr.commands("claude", None), concurrent);
        let first = first.unwrap();
        assert_eq!(first, concurrent.unwrap());
        assert_eq!(first, mgr.commands("claude", None).await.unwrap());
        let names: Vec<_> = first.iter().map(|c| c.name.as_str()).collect();
        if matches!(outcome, "success" | "session_report" | "settings_timeout") {
            assert_eq!(names, ["compact", "clear", "model", "context", "triage"]);
            assert_eq!(first[0].hint.as_deref(), Some("[instructions]"));
            let restored = manager(root, Arc::new(FakeAgent::default()));
            restored.set_builtin_command("claude", Some(script.to_string_lossy().into_owned())).unwrap();
            assert_eq!(first, restored.commands("claude", None).await.unwrap());
            // The same handshake lists the models, so the composer has them before any task.
            for mgr in [&mgr, &restored] {
                let claude = mgr.providers().into_iter().find(|p| p.id == "claude").unwrap();
                let model = claude.config.iter().find(|o| o.category.as_deref() == Some("model")).unwrap();
                assert_eq!(model.current.as_deref(), Some("default"));
                let values: Vec<_> = model.values.iter().map(|v| v.value.as_str()).collect();
                assert_eq!(values, ["default", "custom-opus"]);
                let effort =
                    claude.thought_levels["default"].iter().find(|o| o.category.as_deref() == Some("thought_level"));
                assert_eq!(
                    effort.unwrap().current.as_deref(),
                    Some(match outcome {
                        "settings_timeout" => "default",
                        _ => "high",
                    })
                );
            }
        } else {
            assert_eq!(names, ["triage"], "{outcome}");
            assert_eq!(mgr.shared.model_state.get("agents", "models").unwrap().is_some(), outcome == "empty");
            assert!(!root.join("models.json").exists());
            let claude = mgr.providers().into_iter().find(|p| p.id == "claude").unwrap();
            assert!(!claude.config.iter().any(|o| o.category.as_deref() == Some("model")), "{outcome}");
        }
        assert!(mgr.tasks.read().is_empty());
        assert!(!root.join("store").exists());
        if outcome != "missing" {
            let launches = std::fs::read_to_string(root.join("launches")).unwrap();
            assert_eq!(launches.lines().count(), 1, "{outcome}");
            let args: Vec<String> = serde_json::from_str(launches.trim()).unwrap();
            assert!(args.windows(2).any(|a| a == ["--input-format", "stream-json"]));
            assert!(args.iter().any(|a| a == "--strict-mcp-config"));
            assert!(args.windows(2).any(|a| a == ["--mcp-config", "{\"mcpServers\":{}}"]));
            let requests = std::fs::read_to_string(root.join("requests")).unwrap();
            let subtypes: Vec<String> = requests
                .lines()
                .map(|l| serde_json::from_str::<Value>(l).unwrap()["request"]["subtype"].as_str().unwrap().to_owned())
                .collect();
            // The handshake and the settings read: no prompt or other control request.
            let expected: &[&str] = if matches!(outcome, "success" | "session_report" | "empty" | "settings_timeout") {
                &["initialize", "get_settings"]
            } else {
                &["initialize"]
            };
            assert_eq!(subtypes, expected, "{outcome}");
            let pid = std::fs::read_to_string(root.join("pid")).unwrap();
            tokio::time::timeout(Duration::from_secs(10), async {
                while std::process::Command::new("kill").args(["-0", pid.trim()]).output().unwrap().status.success() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("discovery process must exit");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn authentication_failures_name_the_session_executable_at_start_and_during_prompts() {
    for auth_on_new in [true, false] {
        let tmp = tempfile::tempdir().unwrap();
        let agent = Arc::new(FakeAgent { auth_on_new, ..Default::default() });
        let mgr = manager(tmp.path(), agent);
        let program = tmp.path().join("Agent Tools").join("renamed-cursor.cmd");
        mgr.shared.providers.write().iter_mut().find(|s| s.id == "cursor").unwrap().command =
            program.to_string_lossy().into_owned();
        let task = mgr
            .create(NewAgentTask {
                instructions: None,
                project_root: None,
                prompt: text("again"),
                provider: "cursor".into(),
                config: vec![],
                isolation: Isolation::Local,
                base: None,
                ..Default::default()
            })
            .await
            .unwrap();
        if !auth_on_new {
            wait_for(&mgr, &task.id, AgentStatus::Ready).await;
            // A settings change must not redirect guidance for the already running process.
            mgr.shared.providers.write().iter_mut().find(|s| s.id == "cursor").unwrap().command =
                "different-cursor".into();
            mgr.prompt(&task.id, text("auth"), false).await.unwrap();
        }
        wait_for(&mgr, &task.id, AgentStatus::Failed).await;
        let entries = mgr.entries(&task.id, None).unwrap();
        let error = entries
            .iter()
            .find_map(|e| match e {
                AgentEntry::Error { message, .. } => Some(message),
                _ => None,
            })
            .expect("authentication error");
        assert!(error.starts_with("Cursor needs you to sign in. Run `"), "{error}");
        assert!(error.contains(&*program.to_string_lossy()), "{error}");
        assert!(error.ends_with(" login` in a terminal.\n\nAuthentication required"), "{error}");
        mgr.shutdown();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn sign_in_errors_preserve_details_and_leave_unrelated_errors_unchanged() {
    for auth_on_new in [true, false] {
        for (code, message, sign_in) in [
            (-32000, "This Google account is not eligible for this agent.", true),
            (codes::INTERNAL_ERROR, "Authentication failed: token expired for account alice.", true),
            (codes::INTERNAL_ERROR, "UNAUTHORIZED: account refused", true),
            (codes::INTERNAL_ERROR, "You are not logged in to this installation.", true),
            (codes::INTERNAL_ERROR, "Please sign in with your work account.", true),
            (codes::INTERNAL_ERROR, "Missing author field", false),
            (codes::INTERNAL_ERROR, "Unknown authority in configuration", false),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let agent =
                Arc::new(FakeAgent { auth_on_new, request_error: Some((code, message.into())), ..Default::default() });
            let mgr = manager(tmp.path(), agent);
            let task = mgr
                .create(NewAgentTask {
                    instructions: None,
                    project_root: None,
                    prompt: text("again"),
                    provider: "cursor".into(),
                    config: vec![],
                    isolation: Isolation::Local,
                    base: None,
                    ..Default::default()
                })
                .await
                .unwrap();
            if !auth_on_new {
                wait_for(&mgr, &task.id, AgentStatus::Ready).await;
                mgr.prompt(&task.id, text("auth"), false).await.unwrap();
            }
            wait_for(&mgr, &task.id, AgentStatus::Failed).await;
            let entries = mgr.entries(&task.id, None).unwrap();
            let error = entries
                .iter()
                .find_map(|e| match e {
                    AgentEntry::Error { message, .. } => Some(message),
                    _ => None,
                })
                .unwrap();
            if sign_in {
                assert!(error.starts_with("Cursor needs you to sign in. Run `"), "{error}");
                assert!(error.ends_with(&format!("\n\n{message}")), "{error}");
            } else {
                assert_eq!(error, message);
            }
            mgr.shutdown();
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn registry_sign_in_errors_use_the_advertised_terminal_login() {
    for terminal in [true, false] {
        let tmp = tempfile::tempdir().unwrap();
        let agent = Arc::new(FakeAgent {
            auth_on_new: true,
            request_error: Some((-32000, "This account is not eligible.".into())),
            auth_methods: vec![json!({"type": if terminal { "terminal" } else { "agent" },
                "id": "cli", "name": "CLI", "args": ["auth", "login"]})],
            ..Default::default()
        });
        let mgr = manager(tmp.path(), agent);
        let program = tmp.path().join("Registry Tools").join("antigravity.cmd");
        let mut spec = provider::builtin_spec("cursor").unwrap();
        spec.id = "antigravity".into();
        spec.name = "Google Antigravity".into();
        spec.command = program.to_string_lossy().into_owned();
        spec.source = AgentSource::Registry { version: "1.4.5".into(), update: None };
        spec.login_hint = "Sign in with the agent's own command line first.".into();
        mgr.shared.providers.write().push(spec);
        let task = mgr
            .create(NewAgentTask {
                instructions: None,
                project_root: None,
                prompt: text("again"),
                provider: "antigravity".into(),
                config: vec![],
                isolation: Isolation::Local,
                base: None,
                ..Default::default()
            })
            .await
            .unwrap();
        wait_for(&mgr, &task.id, AgentStatus::Failed).await;
        let entries = mgr.entries(&task.id, None).unwrap();
        let error = entries
            .iter()
            .find_map(|e| match e {
                AgentEntry::Error { message, .. } => Some(message),
                _ => None,
            })
            .unwrap();
        assert!(error.starts_with("Google Antigravity needs you to sign in. "), "{error}");
        if terminal {
            assert!(error.contains(&*program.to_string_lossy()), "{error}");
            assert!(error.contains(" auth login` in a terminal."), "{error}");
        } else {
            assert!(error.contains("Sign in with the agent's own command line first."), "{error}");
        }
        assert!(error.ends_with("\n\nThis account is not eligible."), "{error}");
        mgr.shutdown();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn authenticates_and_retries_session_setup_once_on_auth_error() {
    let tmp = tempfile::tempdir().unwrap();
    let methods = vec![
        json!({"id": "cli_login", "_meta": {"terminal-auth": {"command": "copilot", "args": ["login"]}}}),
        json!({"id": "github_oauth", "name": "GitHub OAuth"}),
    ];
    let agent = Arc::new(FakeAgent {
        auth_on_new: true,
        authenticate_method: Some("github_oauth".into()),
        request_error: Some((-32000, "Authentication required".into())),
        auth_methods: methods.clone(),
        ..Default::default()
    });
    let mgr = manager(tmp.path(), agent.clone());
    let task = mgr
        .create(NewAgentTask {
            instructions: None,
            project_root: None,
            prompt: text("again"),
            provider: "copilot".into(),
            config: vec![],
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    assert_eq!(
        agent
            .calls
            .lock()
            .iter()
            .filter(|c| c.starts_with("session/") || c.starts_with("authenticate"))
            .collect::<Vec<_>>(),
        ["session/new", "authenticate", "authenticate github_oauth", "session/new", "session/prompt"],
    );

    // Resuming after an IDE restart also authenticates once and retries `session/load`.
    mgr.shutdown();
    let agent2 = Arc::new(FakeAgent {
        auth_on_load: true,
        auth_on_new: true,
        authenticate_method: Some("github_oauth".into()),
        request_error: Some((-32000, "Authentication required".into())),
        auth_methods: methods.clone(),
        ..Default::default()
    });
    let mgr2 = manager(tmp.path(), agent2.clone());
    mgr2.prompt(&task.id, text("again"), false).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    wait_for(&mgr2, &task.id, AgentStatus::Ready).await;
    assert_eq!(
        agent2
            .calls
            .lock()
            .iter()
            .filter(|c| c.starts_with("session/") || c.starts_with("authenticate"))
            .collect::<Vec<_>>(),
        ["session/load", "authenticate", "authenticate github_oauth", "session/load", "session/prompt"],
    );

    // If `authenticate` fails during `session/load`, the sign-in error stands: no new session replaces it.
    mgr2.shutdown();
    let agent3 = Arc::new(FakeAgent {
        auth_on_load: true,
        auth_on_new: true,
        request_error: Some((-32000, "Authentication required".into())),
        auth_methods: methods,
        ..Default::default()
    });
    let mgr3 = manager(tmp.path(), agent3.clone());
    mgr3.prompt(&task.id, text("again"), false).await.unwrap();
    wait_for(&mgr3, &task.id, AgentStatus::Failed).await;
    assert_eq!(
        agent3
            .calls
            .lock()
            .iter()
            .filter(|c| c.starts_with("session/") || c.starts_with("authenticate"))
            .collect::<Vec<_>>(),
        ["session/load", "authenticate"],
    );
    mgr3.shutdown();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn hermes_profiles_complete_their_own_skills() {
    let tmp = tempfile::tempdir().unwrap();
    let skill = |dir: &str, name: &str| {
        let dir = tmp.path().join(dir).join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("SKILL.md"), format!("---\nname: {name}\ndescription: d\n---\n")).unwrap();
    };
    skill(".hermes/skills", "plan");
    skill(".hermes/profiles/dom/skills/home", "lights");
    std::fs::write(tmp.path().join(".hermes/profiles/dom/config.yaml"), "").unwrap();
    let mgr = manager_at(tmp.path(), &tmp.path().join("models.json"), Arc::new(FakeAgent::default()));
    let names = |c: Vec<AgentCommand>| c.into_iter().map(|c| c.name).collect::<Vec<_>>();
    assert!(names(mgr.commands("hermes", None).await.unwrap()).contains(&"plan".to_owned()));
    let dom = names(mgr.commands("hermes-dom", None).await.unwrap());
    assert!(dom.contains(&"lights".to_owned()) && !dom.contains(&"plan".to_owned()));
    assert!(!names(mgr.commands("claude", None).await.unwrap()).contains(&"plan".to_owned()));
    mgr.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn commands_are_remembered_per_project_and_merged_with_skills_on_disk() {
    let tmp = tempfile::tempdir().unwrap();
    let (a, b, models) = (tmp.path().join("a"), tmp.path().join("b"), tmp.path().join("models.json"));
    std::fs::create_dir_all(a.join(".claude/skills/triage")).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    std::fs::write(a.join(".claude/skills/triage/SKILL.md"), "---\nname: triage\ndescription: Triage\n---\n").unwrap();
    let names = |c: Vec<AgentCommand>| c.into_iter().map(|c| c.name).collect::<Vec<_>>();

    let mgr_a = manager_at(&a, &models, Arc::new(FakeAgent::default()));
    // Before any session: only the skills on disk.
    assert_eq!(names(mgr_a.commands("claude", None).await.unwrap()), ["triage"]);
    let task = mgr_a
        .create(NewAgentTask {
            instructions: None,
            project_root: None,
            prompt: text("Fix the lexer"),
            provider: "claude".into(),
            config: Vec::new(),
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr_a, &task.id, AgentStatus::NeedsInput).await;
    assert_eq!(names(mgr_a.commands("claude", None).await.unwrap()), ["review", "triage"]);
    assert_eq!(names(mgr_a.commands("claude", Some(&task.id)).await.unwrap()), ["review", "triage"]);
    // Other agents also receive the project's active skills from the skills hub, plus verified native builtins.
    assert_eq!(
        names(mgr_a.commands("codex", None).await.unwrap()),
        [
            "plan",
            "mcp",
            "skills",
            "memories",
            "status",
            "review",
            "review-branch",
            "review-commit",
            "compact",
            "goal",
            "rename",
            "logout",
            "triage",
        ]
    );
    mgr_a.cancel(&task.id, None).unwrap();
    wait_for(&mgr_a, &task.id, AgentStatus::Ready).await;
    mgr_a.shutdown();

    // Another project shares the settings but not the commands.
    let mgr_b = manager_at(&b, &models, Arc::new(FakeAgent::default()));
    let claude = mgr_b.providers().into_iter().find(|p| p.id == "claude").unwrap();
    assert!(claude.commands.is_empty());
    assert!(mgr_b.commands("claude", None).await.unwrap().is_empty());
    let mgr_a = manager_at(&a, &models, Arc::new(FakeAgent::default()));
    assert_eq!(names(mgr_a.providers().into_iter().find(|p| p.id == "claude").unwrap().commands), ["review"]);
}

fn instance_of(id: &str, base: &str) -> crate::CustomAgentInput {
    crate::CustomAgentInput {
        id: id.into(),
        name: id.into(),
        base: Some(base.into()),
        command: String::new(),
        args: Vec::new(),
        env: std::collections::BTreeMap::new(),
        driver: None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn instances_offer_the_commands_of_their_base() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager_at(tmp.path(), &tmp.path().join("models.json"), agent);
    mgr.save_custom_agent(instance_of("codex-work", "codex")).unwrap();
    mgr.reload_providers();
    assert_eq!((mgr.base_provider_id("codex-work"), mgr.base_provider_id("custom")), ("codex".into(), "custom".into()));
    let names = |commands: Vec<AgentCommand>| commands.into_iter().map(|c| c.name).collect::<Vec<_>>();
    let instance = names(mgr.commands("codex-work", None).await.unwrap());
    assert!(instance.iter().any(|name| name == "review"), "{instance:?}");
    assert_eq!(instance, names(mgr.commands("codex", None).await.unwrap()));
}

#[tokio::test(flavor = "multi_thread")]
async fn builtin_commands_only_fill_verified_gaps_and_preserve_advertised_metadata() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager_at(tmp.path(), &tmp.path().join("models.json"), agent);
    for provider in ["claude", "claude-acp", "opencode2", "custom"] {
        assert!(mgr.commands(provider, None).await.unwrap().is_empty(), "{provider}");
    }
    let commands = mgr.commands("codex", None).await.unwrap();
    assert_eq!(
        commands.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
        [
            "plan",
            "mcp",
            "skills",
            "memories",
            "status",
            "review",
            "review-branch",
            "review-commit",
            "compact",
            "goal",
            "rename",
            "logout",
        ]
    );
    assert_eq!(commands[1].hint.as_deref(), Some("[reconnect]"));
    let commands = mgr.commands("opencode", None).await.unwrap();
    assert_eq!(commands.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["compact"]);
    let task = mgr
        .create(NewAgentTask {
            instructions: None,
            project_root: None,
            prompt: text("Hello"),
            provider: "opencode".into(),
            config: Vec::new(),
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::NeedsInput).await;
    let advertised = AgentCommand {
        name: "compact".into(),
        description: "Agent supplied description".into(),
        hint: Some("instructions".into()),
        source: AgentCommandSource::Command,
        choices: Vec::new(),
    };
    mgr.task(&task.id).unwrap().state.lock().task.commands = vec![advertised.clone()];
    // The task's provider wins over the caller's provider; metadata is not replaced.
    let commands = mgr.commands("claude", Some(&task.id)).await.unwrap();
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0].name, advertised.name);
    assert_eq!(commands[0].description, advertised.description);
    assert_eq!(commands[0].hint, advertised.hint);
    // Finish the in-process agent before Tokio stops driving its permission response.
    mgr.cancel(&task.id, None).unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    mgr.shutdown();
}

async fn wait_for(mgr: &AgentManager, id: &str, status: AgentStatus) {
    for _ in 0..500 {
        let task = mgr.task(id).unwrap();
        let (current, busy) = {
            let s = task.state.lock();
            (s.task.status, s.busy)
        };
        // Settled statuses only count once the run is over (a prompt just sent hasn't started).
        let settled = !matches!(status, AgentStatus::Ready | AgentStatus::Failed | AgentStatus::Limited) || !busy;
        if current == status && settled {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let s = mgr.task(id).unwrap().state.lock().task.status;
    panic!("task never reached {status:?} (is {s:?})");
}

/// Shuts `mgr` down and waits until `agent` has seen each of its connections end. A fake still
/// waiting for an answer holds a blocking thread until its side reads that end; a test that
/// returned first would drop the runtime, and the drop waits for that thread forever.
async fn shut_down(mgr: &AgentManager, agent: &FakeAgent) {
    shut_down_with(mgr, agent, AgentShutdownReason::default()).await;
}

/// [`shut_down`] for `reason`.
async fn shut_down_with(mgr: &AgentManager, agent: &FakeAgent, reason: AgentShutdownReason) {
    mgr.shutdown_with(reason);
    let servers = agent.servers.lock().clone();
    for server in servers {
        tokio::time::timeout(Duration::from_secs(5), server.closed())
            .await
            .expect("the agent's side of the connection closes");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_task_runs_asks_for_permission_and_survives_a_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent.clone());
    let events = Arc::new(Mutex::new(Vec::<AgentEvent>::new()));
    let sink = events.clone();
    mgr.subscribe(Arc::new(move |e| sink.lock().push(e)));

    let task = mgr
        .create(NewAgentTask {
            instructions: None,
            project_root: None,
            prompt: text("Fix the lexer\nmore detail"),
            provider: "claude".into(),
            config: vec![AgentConfigChoice { id: "model".into(), value: "small".into() }],
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(task.title, "Fix the lexer");
    assert_ne!(mgr.task(&task.id).unwrap().state.lock().task.status, AgentStatus::Ready, "a new task is not settled");
    wait_for(&mgr, &task.id, AgentStatus::NeedsInput).await;

    let permission = mgr
        .entries(&task.id, None)
        .unwrap()
        .iter()
        .find_map(|e| match e {
            AgentEntry::Permission { id, .. } => Some(*id),
            _ => None,
        })
        .unwrap();
    mgr.respond(&task.id, permission, Some("yes".into())).unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;

    let entries = mgr.entries(&task.id, None).unwrap();
    let kinds: Vec<String> = entries
        .iter()
        .map(|e| match e {
            AgentEntry::User { text, .. } | AgentEntry::Agent { text } => text.clone(),
            AgentEntry::Tool { title, .. } => title.clone(),
            AgentEntry::Permission { chosen, .. } => format!("permission: {}", chosen.clone().unwrap_or_default()),
            other => format!("{other:?}"),
        })
        .collect();
    assert_eq!(kinds, ["Fix the lexer\nmore detail", "Hi", "Edit a.rs", "permission: Allow", "chose yes"]);
    assert!(
        agent.calls.lock().contains(&"session/set_config_option \"small\"".to_owned()),
        "switched to the chosen model"
    );
    {
        let t = mgr.task(&task.id).unwrap().state.lock().task.clone();
        assert_eq!(t.model.as_deref(), Some("small"));
        let modes = t.config.iter().find(|o| o.id == "mode").unwrap();
        assert_eq!((modes.via, modes.current.as_deref()), (AgentConfigVia::Mode, Some("ask")));
        assert_eq!(t.commands.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["review"]);
        assert_eq!(t.usage.as_ref().map(|u| (u.used, u.size)), Some((50, 1000)));
        assert_eq!(
            t.usage.as_ref().and_then(|u| u.cost.clone()),
            Some(AgentCost { amount: 0.25, currency: "USD".into() })
        );
        assert_eq!(t.title, "Lexer fix", "the agent's title replaces the prompt's first line");
    }
    mgr.set_config(&task.id, "mode", "code".into()).await.unwrap();
    assert!(agent.calls.lock().contains(&"session/set_mode \"code\"".to_owned()));
    assert!(mgr.set_config(&task.id, "mode", "nope".into()).await.is_err());

    tokio::time::sleep(FLUSH_DELAY * 3).await;
    {
        let events = events.lock();
        assert!(
            events.iter().any(|e| matches!(e, AgentEvent::Task { task } if task.status == AgentStatus::NeedsInput))
        );
        let limits = events.iter().find_map(|e| match e {
            AgentEvent::Limits { provider, limits } => Some((provider.as_str(), limits.clone())),
            _ => None,
        });
        assert_eq!(
            limits,
            Some((
                task.provider.as_str(),
                vec![AgentLimit { window: "five_hour".into(), used_percent: 19.0, resets_ms: Some(5000.0) }]
            )),
            "an agent's usage limits are its provider's"
        );
        let last_entry = events.iter().rev().find_map(|e| match e {
            AgentEvent::Entry { index, entry, .. } if !matches!(entry, AgentEntry::User { .. }) => {
                Some((*index, entry.clone()))
            }
            _ => None,
        });
        assert_eq!(last_entry, Some((4, AgentEntry::Agent { text: "chose yes".into() })));
        // The turn's end is recorded on the message that started it.
        assert!(events.iter().any(|e| matches!(
            e,
            AgentEvent::Entry { index: 0, entry: AgentEntry::User { sent_ms: Some(_), done_ms: Some(_), .. }, .. }
        )));
    }
    let providers = mgr.providers();
    let claude = providers.iter().find(|p| p.id == "claude").unwrap();
    assert_eq!(claude.commands.len(), 1);

    // A new manager (IDE restart) finds the task and resumes its session without duplicating history.
    mgr.shutdown();
    let agent2 = Arc::new(FakeAgent::default());
    let mgr2 = manager(tmp.path(), agent2.clone());
    assert_eq!(mgr2.entries(&task.id, None).unwrap().len(), 5);
    assert_eq!(mgr2.task(&task.id).unwrap().state.lock().task.title, "Lexer fix");
    mgr2.prompt(&task.id, text("again"), false).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    wait_for(&mgr2, &task.id, AgentStatus::Ready).await;
    let entries = mgr2.entries(&task.id, None).unwrap();
    assert_eq!(entries.len(), 7);
    assert_eq!(entries[6], AgentEntry::Agent { text: "second turn".into() });
    assert!(agent2.calls.lock().contains(&"session/load".to_owned()));
    // The chosen settings are re-applied to the reloaded session.
    let calls = agent2.calls.lock().clone();
    assert!(calls.contains(&"session/set_mode \"code\"".to_owned()), "{calls:?}");
}

/// Shuts the manager down when the test ends, a failed assertion included: a failing test
/// would otherwise never return while its turn is still running.
struct ShutDown<'a>(&'a AgentManager);

impl Drop for ShutDown<'_> {
    fn drop(&mut self) {
        self.0.shutdown();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_that_fails_to_load_is_reported_and_replaced_only_when_sent_again() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager(tmp.path(), Arc::new(FakeAgent::default()));
    let task = mgr
        .create(NewAgentTask {
            prompt: text("again"),
            provider: "claude".into(),
            isolation: Isolation::Local,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    let saved = mgr.task(&task.id).unwrap().state.lock().session_id.clone().expect("a session");
    mgr.shutdown();

    // OMP: "Could not restore model …" for a session saved with a model it can't restore.
    let agent = Arc::new(FakeAgent {
        load_error: Some((codes::INTERNAL_ERROR, "Could not restore model x".into())),
        ..Default::default()
    });
    let mgr = manager(tmp.path(), agent.clone());
    mgr.prompt(&task.id, text("again"), false).await.unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Failed).await;
    let calls = |agent: &FakeAgent| -> Vec<String> {
        agent.calls.lock().iter().filter(|c| c.starts_with("session/")).cloned().collect()
    };
    assert_eq!(calls(&agent), ["session/load"], "no new session behind the user's back");
    let handle = mgr.task(&task.id).unwrap();
    assert_eq!(handle.state.lock().session_id.as_deref(), Some(saved.as_str()));
    assert!(mgr.entries(&task.id, None).unwrap().iter().any(|e| matches!(e,
        AgentEntry::Error { message } if message.contains("Could not restore model x") && message.contains("Send the message again"))));

    // Sending again is the user's choice to continue without the earlier conversation.
    mgr.prompt(&task.id, text("again"), false).await.unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    assert_eq!(calls(&agent), ["session/load", "session/new", "session/prompt"]);
}

/// A locked Codex recording can be forked without resuming it or moving its writer between tasks,
/// also when the task runs an instance of Codex.
#[tokio::test(flavor = "multi_thread")]
async fn codex_writer_conflict_can_retry_or_fork_on_a_new_connection() {
    for provider in ["codex", "codex-work"] {
        codex_writer_conflict_forks_on_a_new_connection(provider).await;
    }
}

async fn codex_writer_conflict_forks_on_a_new_connection(provider: &str) {
    let tmp = tempfile::tempdir().unwrap();
    let task = {
        let mgr = manager(tmp.path(), Arc::new(FakeAgent::default()));
        if provider != "codex" {
            mgr.save_custom_agent(instance_of(provider, "codex")).unwrap();
            mgr.reload_providers();
        }
        let task = mgr
            .create(NewAgentTask { prompt: text("again"), provider: provider.into(), ..Default::default() })
            .await
            .unwrap();
        wait_for(&mgr, &task.id, AgentStatus::Ready).await;
        mgr.shutdown();
        task
    };
    let agent = Arc::new(FakeAgent {
        load_error: Some((codes::INVALID_PARAMS, "thread s1 already has an active writer".into())),
        ..Default::default()
    });
    let mgr = manager(tmp.path(), agent.clone());
    for _ in 0..2 {
        mgr.prompt(&task.id, text("again"), false).await.unwrap();
        wait_for(&mgr, &task.id, AgentStatus::Failed).await;
    }
    assert!(!agent.calls.lock().iter().any(|c| c == "session/new"));
    let copy = mgr.fork(&task.id, None).await.unwrap();
    assert_eq!(agent.forks.lock().last().unwrap()["sessionId"], "s1");
    let copy_handle = mgr.task(&copy.id).unwrap();
    assert_eq!(copy_handle.live.lock().as_ref().unwrap().session, "s2");
    let loads = agent.calls.lock().iter().filter(|c| *c == "session/load").count();
    mgr.prompt(&copy.id, text("again"), false).await.unwrap();
    wait_for(&mgr, &copy.id, AgentStatus::Ready).await;
    assert_eq!(agent.calls.lock().iter().filter(|c| *c == "session/load").count(), loads);
    mgr.shutdown();
}

fn warming_up_error() -> (i64, String, Option<Value>) {
    (
        codes::INTERNAL_ERROR,
        "Internal error: Internal service failure".to_owned(),
        Some(json!({"errorName": "ServiceUnavailableError"})),
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn session_open_retries_while_the_agent_finishes_starting_up() {
    // OpenCode rejects session opens until its plugins and MCP servers finish activating.
    let tmp = tempfile::tempdir().unwrap();
    let agent =
        Arc::new(FakeAgent { open_errors: Mutex::new(VecDeque::from([warming_up_error()])), ..Default::default() });
    let mgr = manager(tmp.path(), agent.clone());
    let task = mgr
        .create(NewAgentTask {
            prompt: text("again"),
            provider: "claude".into(),
            isolation: Isolation::Local,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    assert_eq!(agent.calls.lock().iter().filter(|c| *c == "session/new").count(), 2, "retried the startup race");
    let saved = mgr.task(&task.id).unwrap().state.lock().session_id.clone().expect("a session");
    mgr.shutdown();

    // The same race when reopening a saved session.
    let agent =
        Arc::new(FakeAgent { open_errors: Mutex::new(VecDeque::from([warming_up_error()])), ..Default::default() });
    let mgr = manager(tmp.path(), agent.clone());
    mgr.prompt(&task.id, text("again"), false).await.unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    assert_eq!(agent.calls.lock().iter().filter(|c| *c == "session/load").count(), 2, "retried the startup race");
    assert_eq!(mgr.task(&task.id).unwrap().state.lock().session_id.as_deref(), Some(saved.as_str()));
    mgr.shutdown();
}

async fn wait_for_session_open_attempts(agent: &FakeAgent, method: &str, attempts: usize) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while agent.calls.lock().iter().filter(|call| call.as_str() == method).count() < attempts {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("agent received the session-open requests");
}

#[tokio::test]
async fn retry_after_warmup_expires_loads_the_saved_session_again() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager(tmp.path(), Arc::new(FakeAgent::default()));
    let task = mgr
        .create(NewAgentTask { prompt: text("again"), provider: "claude".into(), ..Default::default() })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    let saved = mgr.task(&task.id).unwrap().state.lock().session_id.clone().unwrap();
    mgr.shutdown();

    let agent = Arc::new(FakeAgent {
        open_errors: Mutex::new(std::iter::repeat_with(warming_up_error).take(16).collect()),
        ..Default::default()
    });
    let mgr = manager(tmp.path(), agent.clone());
    mgr.prompt(&task.id, text("again"), false).await.unwrap();
    wait_for_session_open_attempts(&agent, "session/load", 2).await;
    tokio::time::pause();
    tokio::time::advance(WARMUP_WINDOW - WARMUP_DELAY * 2).await;
    tokio::time::resume();
    wait_for(&mgr, &task.id, AgentStatus::Failed).await;
    assert!(mgr.entries(&task.id, None).unwrap().iter().any(|entry| matches!(
        entry, AgentEntry::Error { message } if message.contains("Try again") && !message.contains("new session")
    )));

    agent.open_errors.lock().clear();
    mgr.prompt(&task.id, text("again"), false).await.unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    assert!(!agent.calls.lock().iter().any(|call| call == "session/new"));
    let handle = mgr.task(&task.id).unwrap();
    assert_eq!(handle.live.lock().as_ref().unwrap().session, saved);
    mgr.shutdown();
}

#[tokio::test]
async fn a_stalled_warmup_retry_times_out_and_closes_the_connection() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent {
        open_errors: Mutex::new(VecDeque::from([warming_up_error()])),
        hold_session_new: AtomicBool::new(true),
        ..Default::default()
    });
    let mgr = manager(tmp.path(), agent.clone());
    let task = mgr
        .create(NewAgentTask { prompt: text("again"), provider: "claude".into(), ..Default::default() })
        .await
        .unwrap();
    wait_for_session_open_attempts(&agent, "session/new", 2).await;
    tokio::time::pause();
    tokio::time::advance(WARMUP_WINDOW).await;
    tokio::time::resume();
    wait_for(&mgr, &task.id, AgentStatus::Failed).await;
    assert!(mgr.entries(&task.id, None).unwrap().iter().any(|entry| matches!(
        entry, AgentEntry::Error { message } if message.contains("timed out")
    )));
    tokio::time::timeout(Duration::from_secs(5), agent.latest().closed())
        .await
        .expect("the timed-out connection closes");
    mgr.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn session_open_authenticates_after_a_warmup_reply() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent {
        open_errors: Mutex::new(VecDeque::from([warming_up_error()])),
        auth_on_new: true,
        authenticate_method: Some("agent_login".into()),
        auth_methods: vec![json!({"id": "agent_login", "name": "Sign in"})],
        ..Default::default()
    });
    let mgr = manager(tmp.path(), agent.clone());
    let task = mgr
        .create(NewAgentTask { prompt: text("again"), provider: "claude".into(), ..Default::default() })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    let calls = agent.calls.lock();
    let setup: Vec<_> = calls
        .iter()
        .map(String::as_str)
        .filter(|call| call.starts_with("session/") || call.starts_with("authenticate"))
        .collect();
    assert_eq!(
        setup,
        ["session/new", "session/new", "authenticate", "authenticate agent_login", "session/new", "session/prompt"]
    );
    drop(calls);
    mgr.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn session_open_does_not_retry_unrelated_internal_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent {
        open_errors: Mutex::new(VecDeque::from([(
            codes::INTERNAL_ERROR,
            "Internal error: Internal service failure".into(),
            Some(json!({"errorName": "SQLiteError"})),
        )])),
        ..Default::default()
    });
    let mgr = manager(tmp.path(), agent.clone());
    let task = mgr
        .create(NewAgentTask {
            prompt: text("again"),
            provider: "claude".into(),
            isolation: Isolation::Local,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Failed).await;
    assert_eq!(agent.calls.lock().iter().filter(|c| *c == "session/new").count(), 1, "no retry on a real failure");
    mgr.shutdown();
}

fn text(t: &str) -> AgentPrompt {
    AgentPrompt { text: t.into(), ..AgentPrompt::default() }
}

fn asynchronous_question() -> Value {
    json!({"sessionUpdate":"user_question","id":"call-1","title":"Which?",
        "questions":[{"answerKey":"q1","question":"Which?","options":[]}]})
}

#[tokio::test(flavor = "multi_thread")]
async fn async_question_answers_join_the_turn_and_skipping_does_not_cancel_it() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent { session_steering: true, ..Default::default() });
    let mgr = manager(tmp.path(), agent.clone());
    let task = mgr
        .create(NewAgentTask {
            prompt: text("wait"),
            provider: "claude".into(),
            isolation: Isolation::Local,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Running).await;
    let handle = mgr.task(&task.id).unwrap();
    handle.on_update(Some("s1"), &asynchronous_question());
    assert!(mgr.answer_question(&task.id, "call-1", Some("{}".into())).await.is_err());
    handle.live.lock().as_mut().unwrap().capabilities.steer = false;
    assert!(mgr.answer_question(&task.id, "call-1", Some(r#"{"q1":["One"]}"#.into())).await.is_err());
    assert!(handle.state.lock().task.queue.is_empty());
    assert_eq!(handle.state.lock().task.status, AgentStatus::Running);
    handle.live.lock().as_mut().unwrap().capabilities.steer = true;
    mgr.answer_question(&task.id, "call-1", Some(r#"{"q1":["One"]}"#.into())).await.unwrap();
    assert_eq!(handle.state.lock().task.status, AgentStatus::Running);
    assert!(
        agent.calls.lock().iter().any(|call| call.starts_with("_session/steering ") && call.contains("questionItemId"))
    );
    assert!(!agent.calls.lock().iter().any(|call| call == "session/cancel"));
    assert!(mgr.answer_question(&task.id, "call-1", None).await.is_err());
    let mut question = asynchronous_question();
    question["id"] = json!("call-2");
    handle.on_update(Some("s1"), &question);
    mgr.answer_question(&task.id, "call-2", None).await.unwrap();
    assert!(
        matches!(mgr.entries(&task.id, None).unwrap().last(), Some(AgentEntry::Question { chosen: Some(chosen), .. }) if chosen == "Skipped")
    );
    assert_eq!(handle.state.lock().task.status, AgentStatus::Running);
    mgr.cancel(&task.id, None).unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn async_questions_can_be_answered_after_the_turn_ends() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent.clone());
    let task = mgr
        .create(NewAgentTask {
            prompt: text("again"),
            provider: "claude".into(),
            isolation: Isolation::Local,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    mgr.task(&task.id).unwrap().on_update(Some("s1"), &asynchronous_question());
    mgr.answer_question(&task.id, "call-1", Some(r#"{"q1":["One"]}"#.into())).await.unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    assert!(
        mgr.entries(&task.id, None)
            .unwrap()
            .iter()
            .any(|entry| matches!(entry, AgentEntry::Question { chosen: Some(answer), .. } if answer == "Which?: One"))
    );
    let entries = mgr.entries(&task.id, None).unwrap();
    assert!(
        entries.iter().any(|entry| matches!(entry, AgentEntry::User { text, .. } if text.contains("questionItemId")))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn steers_through_session_steering() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent { session_steering: true, ..FakeAgent::default() });
    let mgr = manager(tmp.path(), agent.clone());
    let task = mgr
        .create(NewAgentTask {
            project_root: None,
            prompt: text("wait"),
            provider: "claude".into(),
            config: vec![],
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Running).await;
    assert!(mgr.task(&task.id).unwrap().state.lock().task.capabilities.steer);

    mgr.prompt(&task.id, text("also this"), true).await.unwrap();
    assert!(agent.calls.lock().iter().any(|c| c == "_session/steering \"also this\""));
    let entries = mgr.entries(&task.id, None).unwrap();
    assert!(matches!(entries.last(), Some(AgentEntry::User { steered: true, .. })));
    assert!(mgr.task(&task.id).unwrap().state.lock().task.queue.is_empty());

    // The agent didn't take it into the turn: the turn stops and it goes next, as without
    // steering (the fake agent's next turn asks for permission).
    mgr.prompt(&task.id, text("too late"), true).await.unwrap();
    wait_for(&mgr, &task.id, AgentStatus::NeedsInput).await;
    let entries = mgr.entries(&task.id, None).unwrap();
    assert!(entries.iter().any(|e| matches!(e, AgentEntry::User { text, steered: false, .. } if text == "too late")));
    assert!(!entries.iter().any(|e| matches!(e, AgentEntry::User { text, steered: true, .. } if text == "too late")));
    mgr.cancel(&task.id, None).unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn stale_queue_actions_refresh_the_queue_without_starting_another_turn() {
    use ide_core::error::ErrorKind;

    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager(tmp.path(), Arc::new(FakeAgent::default()));
    let task = mgr
        .create(NewAgentTask { provider: "claude".into(), prompt: text("ask"), ..Default::default() })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::NeedsInput).await;
    mgr.prompt(&task.id, text("again"), false).await.unwrap();
    let handle = mgr.task(&task.id).unwrap();
    let queued = handle.state.lock().task.queue[0].id.clone();
    let permission = *handle.permissions.lock().keys().next().unwrap();
    let (tx, mut updates) = tokio::sync::mpsc::unbounded_channel();
    let weak = Arc::downgrade(&handle);
    mgr.subscribe(Arc::new(move |event| {
        if let AgentEvent::Task { task } = event
            && task.queue.is_empty()
            && let Some(handle) = weak.upgrade()
        {
            let _ = tx.send(handle.turns.load(Ordering::Acquire));
        }
    }));
    mgr.respond(&task.id, permission, Some("yes".into())).unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    assert_eq!(updates.try_recv().unwrap(), 1, "publish the dequeue before starting the second turn");
    while updates.try_recv().is_ok() {}

    for error in
        [mgr.unqueue(&task.id, &queued).unwrap_err(), mgr.send_queued_now(&task.id, &queued).await.unwrap_err()]
    {
        assert_eq!(error.kind, ErrorKind::OutOfSync);
        assert_eq!(updates.try_recv().unwrap(), 2, "a stale action gets the current queue");
    }
    assert!(!handle.state.lock().busy);
    assert_eq!(mgr.unqueue("missing-task", &queued).unwrap_err().kind, ErrorKind::NotFound);
}

#[tokio::test(flavor = "multi_thread")]
async fn messages_sent_while_busy_are_queued_and_send_now_interrupts() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent.clone());
    let task = mgr
        .create(NewAgentTask {
            instructions: None,
            project_root: None,
            prompt: text("wait"),
            provider: "claude".into(),
            config: vec![],
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Running).await;
    mgr.prompt(&task.id, text("again"), false).await.unwrap();
    let queue = mgr.task(&task.id).unwrap().state.lock().task.queue.clone();
    assert_eq!(queue.iter().map(|q| q.prompt.text.as_str()).collect::<Vec<_>>(), ["again"]);
    assert_eq!(queue[0].prompt.target_provider.as_deref(), Some("claude"));
    assert!(mgr.prompt(&task.id, text("  "), false).await.is_err());

    // Sending it now joins the running turn when the agent takes messages mid-turn.
    mgr.send_queued_now(&task.id, &queue[0].id).await.unwrap();
    assert!(agent.calls.lock().iter().any(|c| c == "_openidea/steer \"again\""));
    assert!(!agent.calls.lock().iter().any(|c| c == "session/cancel"));
    assert!(mgr.task(&task.id).unwrap().state.lock().task.queue.is_empty());
    let entries = mgr.entries(&task.id, None).unwrap();
    assert!(entries.iter().any(|e| matches!(e, AgentEntry::User { text, steered: true, .. } if text == "again")));
    mgr.cancel(&task.id, None).unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;

    // Stopping a turn keeps the queue for later.
    mgr.prompt(&task.id, text("wait"), false).await.unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Running).await;
    agent.calls.lock().retain(|c| c != "session/cancel");
    mgr.prompt(&task.id, text("later"), false).await.unwrap();
    mgr.cancel(&task.id, None).unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    let queued = mgr.task(&task.id).unwrap().state.lock().task.queue.clone();
    assert_eq!(queued.len(), 1);
    assert_eq!(mgr.unqueue(&task.id, &queued[0].id).unwrap().prompt.text, "later");
    assert!(mgr.task(&task.id).unwrap().state.lock().task.queue.is_empty());
}

#[cfg(not(windows))]
#[tokio::test(flavor = "multi_thread")]
async fn shell_commands_show_in_the_conversation_and_go_with_the_next_message() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent.clone());
    let task = mgr
        .create(NewAgentTask {
            instructions: None,
            project_root: None,
            prompt: text("again"),
            provider: "claude".into(),
            config: vec![],
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    let turns = agent.prompts.lock().len();

    mgr.run_shell(&task.id, " echo shell-out ", ide_core::CancellationToken::new()).await.unwrap();
    assert_eq!(agent.prompts.lock().len(), turns, "a `!` command starts no turn");
    let entries = mgr.entries(&task.id, None).unwrap();
    let Some(AgentEntry::Tool { title, kind, status, output, .. }) = entries.last() else {
        panic!("no entry for the command: {entries:?}")
    };
    assert_eq!((title.as_str(), kind.as_str(), *status), ("! echo shell-out", "execute", AgentToolStatus::Completed));
    assert_eq!(output.as_deref(), Some("shell-out"));

    mgr.prompt(&task.id, text("again"), false).await.unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    let sent = agent.prompts.lock().last().cloned().unwrap();
    assert_eq!(
        sent.pointer("/0/text").and_then(Value::as_str),
        Some(
            "<bash-input>echo shell-out</bash-input>\n<bash-stdout>shell-out</bash-stdout><bash-stderr></bash-stderr>"
        )
    );
    assert_eq!(sent.pointer("/1/text").and_then(Value::as_str), Some("again"));
    // Only once.
    mgr.prompt(&task.id, text("again"), false).await.unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    let sent = agent.prompts.lock().last().cloned().unwrap();
    assert_eq!(sent.pointer("/0/text").and_then(Value::as_str), Some("again"));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_idle_task_starts_no_turn_until_its_first_message() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent.clone());
    let task = mgr
        .create(NewAgentTask {
            prompt: text("! echo first"),
            provider: "claude".into(),
            isolation: Isolation::Local,
            idle: true,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!((task.status, task.title.as_str()), (AgentStatus::Ready, "! echo first"));

    mgr.run_shell(&task.id, "echo first", ide_core::CancellationToken::new()).await.unwrap();
    assert!(agent.prompts.lock().is_empty(), "an idle task starts no turn");
    mgr.prompt(&task.id, text("again"), false).await.unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    let sent = agent.prompts.lock().last().cloned().unwrap();
    assert!(sent.pointer("/0/text").and_then(Value::as_str).is_some_and(|t| t.contains("echo first")));
    assert_eq!(sent.pointer("/1/text").and_then(Value::as_str), Some("again"));
}

#[tokio::test(flavor = "multi_thread")]
async fn send_now_interrupts_the_turn_when_steering_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent { session_steering: true, ..FakeAgent::default() });
    let mgr = manager(tmp.path(), agent.clone());
    let task = mgr
        .create(NewAgentTask {
            project_root: None,
            prompt: text("wait"),
            provider: "claude".into(),
            config: vec![],
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Running).await;
    mgr.prompt(&task.id, text("too late"), false).await.unwrap();
    let queued = mgr.task(&task.id).unwrap().state.lock().task.queue[0].id.clone();

    mgr.send_queued_now(&task.id, &queued).await.unwrap();
    // The fake agent's next turn asks for permission.
    wait_for(&mgr, &task.id, AgentStatus::NeedsInput).await;
    let calls = agent.calls.lock().clone();
    assert!(calls.contains(&"_session/steering \"too late\"".to_owned()), "{calls:?}");
    assert!(calls.contains(&"session/cancel".to_owned()), "{calls:?}");
    let entries = mgr.entries(&task.id, None).unwrap();
    assert!(entries.iter().any(|e| matches!(e, AgentEntry::User { text, steered: false, .. } if text == "too late")));
    assert!(mgr.task(&task.id).unwrap().state.lock().task.queue.is_empty());
    mgr.cancel(&task.id, None).unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn subagents_get_their_own_conversation() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent.clone());
    let task = mgr
        .create(NewAgentTask {
            instructions: None,
            project_root: None,
            prompt: text("delegate"),
            provider: "claude".into(),
            config: vec![],
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    // The subagent's permission request is answered in the task's conversation.
    wait_for(&mgr, &task.id, AgentStatus::NeedsInput).await;
    let (id, title) = mgr
        .entries(&task.id, None)
        .unwrap()
        .into_iter()
        .find_map(|e| match e {
            AgentEntry::Permission { id, title, .. } => Some((id, title)),
            _ => None,
        })
        .unwrap();
    assert_eq!(title, "Explore: Run ls");
    mgr.respond(&task.id, id, Some("yes".into())).unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    assert!(agent.calls.lock().iter().any(|c| c == "subagents"));

    let check = |mgr: &AgentManager| {
        let main = mgr.entries(&task.id, None).unwrap();
        let card = main.iter().find(|e| matches!(e, AgentEntry::Subagent { .. })).unwrap();
        let AgentEntry::Subagent { title, status, prompt, reply, tools, activity, .. } = card else { unreachable!() };
        assert_eq!(title.as_deref(), Some("Explore"));
        assert_eq!(*status, AgentSubagentStatus::Done);
        assert_eq!((prompt.as_deref(), reply.as_deref()), (Some("Find the lexer"), Some("lexer.rs")));
        assert_eq!((*tools, activity.as_deref()), (1, Some("Read lexer.rs")));
        assert!(main.contains(&AgentEntry::Agent { text: "Found it".into() }));
        assert!(!main.iter().any(|e| matches!(e, AgentEntry::Tool { .. })));
        let sub = mgr.entries(&task.id, Some("c1".into())).unwrap();
        assert!(matches!(&sub[0], AgentEntry::Tool { title, .. } if title == "Read lexer.rs"));
        assert_eq!(sub[1], AgentEntry::Agent { text: "It is in lexer.rs".into() });
    };
    // Updates can trail the end of the turn.
    for _ in 0..500 {
        if mgr.entries(&task.id, None).unwrap().contains(&AgentEntry::Agent { text: "Found it".into() }) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    check(&mgr);
    // The subagent's context use is not the task's.
    assert_ne!(mgr.task(&task.id).unwrap().state.lock().task.usage.as_ref().map(|u| u.used), Some(900));
    assert!(mgr.entries(&task.id, Some("nope".into())).is_err());

    // Saved with the task.
    mgr.shutdown();
    check(&manager(tmp.path(), Arc::new(FakeAgent::default())));
}

/// A task started with `prompt` against a fake agent of its own.
async fn started(dir: &Path, prompt: &str) -> (Arc<FakeAgent>, AgentManager, String) {
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(dir, agent.clone());
    let task = mgr
        .create(NewAgentTask { prompt: text(prompt), provider: "claude".into(), ..Default::default() })
        .await
        .unwrap();
    (agent, mgr, task.id)
}

/// The ids of the requests task `id` shows unanswered, once there are `n`.
async fn open_requests(mgr: &AgentManager, id: &str, n: usize) -> Vec<u32> {
    for _ in 0..500 {
        let open: Vec<u32> = mgr
            .entries(id, None)
            .unwrap()
            .into_iter()
            .filter_map(|e| match e {
                AgentEntry::Permission { id, chosen: None, .. } => Some(id),
                _ => None,
            })
            .collect();
        if open.len() == n {
            return open;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("task never showed {n} open requests");
}

/// What the card of request `request` records as chosen.
fn chosen(mgr: &AgentManager, id: &str, request: u32) -> Option<String> {
    mgr.entries(id, None)
        .unwrap()
        .into_iter()
        .find_map(|e| match e {
            AgentEntry::Permission { id, chosen, .. } if id == request => Some(chosen),
            _ => None,
        })
        .flatten()
}

/// Waits up to 5 s for `done`.
async fn until(done: impl Fn() -> bool) {
    for _ in 0..500 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// The agent's answers to the requests it sent aside, by label.
fn aside_answers(agent: &FakeAgent) -> Vec<(String, Value)> {
    let mut answers = agent.aside.lock().clone();
    answers.sort_by(|a, b| a.0.cmp(&b.0));
    answers
}

fn cancelled() -> Value {
    json!({"outcome": {"outcome": "cancelled"}})
}

/// Stopping a subagent answers what it asked as cancelled, before the agent reports it stopped.
#[tokio::test(flavor = "multi_thread")]
async fn stopping_a_subagent_cancels_its_open_requests() {
    let tmp = tempfile::tempdir().unwrap();
    let (agent, mgr, task) = started(tmp.path(), "subagent asks, then the user stops it").await;
    let requests = open_requests(&mgr, &task, 2).await;
    mgr.cancel(&task, Some("c1".into())).unwrap();
    until(|| agent.aside.lock().len() == 2).await;
    let answers = aside_answers(&agent);
    wait_for(&mgr, &task, AgentStatus::Ready).await;
    let cards: Vec<_> = requests.iter().map(|&r| chosen(&mgr, &task, r)).collect();
    shut_down(&mgr, &agent).await;
    assert_eq!(answers, [("form".to_owned(), json!({"action": "cancel"})), ("permission".to_owned(), cancelled())]);
    assert_eq!(cards, [Some("Cancelled".to_owned()), Some("Cancelled".to_owned())]);
}

/// A subagent that works on keeps its request when the task's turn is stopped and ends: the
/// user can still answer it.
#[tokio::test(flavor = "multi_thread")]
async fn a_subagent_keeps_its_open_request_past_the_stopped_turn() {
    let tmp = tempfile::tempdir().unwrap();
    let (agent, mgr, task) = started(tmp.path(), "subagent asks, then the user stops the task").await;
    let request = open_requests(&mgr, &task, 1).await[0];
    mgr.cancel(&task, None).unwrap();
    wait_for(&mgr, &task, AgentStatus::Ready).await;
    let after_the_turn = (chosen(&mgr, &task, request), aside_answers(&agent));
    let answered = mgr.respond(&task, request, Some("yes".into()));
    until(|| !agent.aside.lock().is_empty()).await;
    let answers = aside_answers(&agent);
    let card = chosen(&mgr, &task, request);

    // It asks again with no turn running; answered, the task is Ready again.
    let peer = agent.latest();
    let again = tokio::spawn(async move {
        peer.request::<_, Value>(
            "session/request_permission",
            json!({"sessionId": "c1", "toolCall": {"toolCallId": "c1-t2", "title": "Run pwd"},
                "options": [{"optionId": "yes", "name": "Allow", "kind": "allow_once"}]}),
            None,
        )
        .await
    });
    wait_for(&mgr, &task, AgentStatus::NeedsInput).await;
    let second = open_requests(&mgr, &task, 1).await[0];
    mgr.respond(&task, second, Some("yes".into())).unwrap();
    let _ = again.await;
    let status = mgr.task(&task).unwrap().state.lock().task.status;
    shut_down(&mgr, &agent).await;
    assert_eq!(after_the_turn, (None, Vec::new()));
    assert!(answered.is_ok(), "{answered:?}");
    assert_eq!(answers, [("permission".to_owned(), json!({"outcome": {"outcome": "selected", "optionId": "yes"}}))]);
    assert_eq!(card.as_deref(), Some("Allow"));
    assert_eq!(status, AgentStatus::Ready);
}

/// A subagent that stops has no use for what it still waits for: its requests are cancelled.
#[tokio::test(flavor = "multi_thread")]
async fn a_subagent_that_stops_has_its_open_request_cancelled() {
    let tmp = tempfile::tempdir().unwrap();
    let (agent, mgr, task) = started(tmp.path(), "subagent asks, then it stops").await;
    let request = open_requests(&mgr, &task, 1).await[0];
    agent.go.store(1, Ordering::Release);
    until(|| !agent.aside.lock().is_empty()).await;
    let answers = aside_answers(&agent);
    wait_for(&mgr, &task, AgentStatus::Ready).await;
    let card = chosen(&mgr, &task, request);
    shut_down(&mgr, &agent).await;
    assert_eq!(answers, [("permission".to_owned(), cancelled())]);
    assert_eq!(card.as_deref(), Some("Cancelled"));
}

/// A request the agent takes back closes while the turn goes on, answered as cancelled.
#[tokio::test(flavor = "multi_thread")]
async fn an_agent_can_withdraw_its_requests() {
    let tmp = tempfile::tempdir().unwrap();
    let (agent, mgr, task) = started(tmp.path(), "ask, then withdraw").await;
    let requests = open_requests(&mgr, &task, 2).await;
    agent.go.store(1, Ordering::Release);
    let closed = || requests.iter().all(|&r| chosen(&mgr, &task, r).is_some());
    until(|| closed() && !agent.aside.lock().is_empty()).await;
    let cards: Vec<_> = requests.iter().map(|&r| chosen(&mgr, &task, r)).collect();
    let answers = aside_answers(&agent);
    agent.go.store(2, Ordering::Release);
    wait_for(&mgr, &task, AgentStatus::Ready).await;
    shut_down(&mgr, &agent).await;
    assert_eq!(cards, [Some("Cancelled".to_owned()), Some("Cancelled".to_owned())]);
    assert_eq!(answers, [("first".to_owned(), cancelled())]);
}

/// A turn that ends at one of the agent's limits says so, as a refusal does.
#[tokio::test(flavor = "multi_thread")]
async fn a_turn_stopped_by_a_limit_says_so() {
    for (reason, message) in [
        ("max_tokens", "The reply was cut off: the agent reached its output token limit."),
        ("max_turn_requests", "The turn stopped: the agent reached its limit of model requests per turn."),
        ("refusal", "The agent declined to continue."),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = manager(tmp.path(), Arc::new(FakeAgent::default()));
        let task = mgr
            .create(NewAgentTask {
                prompt: text(&format!("stop with {reason}")),
                provider: "claude".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        wait_for(&mgr, &task.id, AgentStatus::Ready).await;
        let entries = mgr.entries(&task.id, None).unwrap();
        assert_eq!(entries.last(), Some(&AgentEntry::Error { message: message.into() }), "{reason}: {entries:?}");
        mgr.shutdown();
    }
}

#[test]
fn image_blocks_declare_the_type_of_their_bytes() {
    let image = |mime: &str, data: &str| AgentImage {
        mime_type: mime.into(),
        data: data.into(),
        name: None,
        inline_number: None,
    };
    let cases = [
        // A browser's JPEG pasted as PNG.
        (image("image/png", "/9j/4AAQSkZJRgABAQ"), "image/jpeg"),
        (image("image/jpeg", "iVBORw0KGgoAAAANSUhEUg"), "image/png"),
        (image("image/png", "R0lGODlhAQABAIAAAP"), "image/gif"),
        (image("image/png", "UklGRiQAAABXRUJQVlA4"), "image/webp"),
        // Not recognised: as declared.
        (image("image/bmp", "Qk02AAAAAAAAADYAAA"), "image/bmp"),
        (image("image/png", "AAA"), "image/png"),
    ];
    for (image, expected) in cases {
        let p = AgentPrompt { text: String::new(), files: vec![], images: vec![image], ..Default::default() };
        assert_eq!(blocks(&p, &[])[0]["mimeType"], expected, "{:?}", p.images[0].data);
    }
}

#[test]
fn prompts_become_acp_content_blocks() {
    let p = AgentPrompt {
        text: "look".into(),
        files: vec![IpcPath(PathBuf::from("/p/my file.rs"))],
        images: vec![AgentImage { mime_type: "image/png".into(), data: "AAA".into(), name: None, inline_number: None }],
        ..Default::default()
    };
    assert_eq!(
        blocks(&p, &[]),
        [
            json!({"type": "text", "text": "look"}),
            json!({"type": "resource_link", "uri": "file:///p/my%20file.rs", "name": "my file.rs"}),
            json!({"type": "image", "mimeType": "image/png", "data": "AAA"}),
        ]
    );
    assert_eq!(
        blocks(&p, &[Some("fn a() {}".into())])[1],
        json!({"type": "resource", "resource": {"uri": "file:///p/my%20file.rs", "text": "fn a() {}"}})
    );
    // A slash command goes through as typed: the agent runs it.
    let skill = clean(text(" /triage dry-run\n")).unwrap();
    assert_eq!(blocks(&skill, &[]), [json!({"type": "text", "text": "/triage dry-run"})]);
    let old = upgrade(
        json!({"task": {"id": "t"}, "entries": [{"type": "user", "text": "hi"}, {"type": "agent", "text": "a"}]}),
    );
    assert_eq!(old["task"]["queue"], json!([]));
    assert_eq!(old["entries"][0]["attachments"], json!([]));
    assert!(old["entries"][1].get("attachments").is_none());
    assert_eq!(title_of(&AgentPrompt { files: p.files.clone(), ..AgentPrompt::default() }), "my file.rs");
    assert!(clean(text(" ")).is_none());
}

#[test]
fn inline_images_are_distinct_content_blocks_in_text_order() {
    let older: AgentImage = serde_json::from_value(json!({"mimeType":"image/png", "data":"AAA", "name":null})).unwrap();
    assert!(older.inline_number.is_none());
    let image = |number, data: &str| AgentImage {
        mime_type: "image/png".into(),
        data: data.into(),
        name: None,
        inline_number: Some(number),
    };
    let prompt = AgentPrompt {
        text: "😀 [Image #2] then [Image #1] and [Image #99]".into(),
        images: vec![image(1, "AAA"), image(2, "BBB"), image(3, "CCC")],
        ..Default::default()
    };
    let content = blocks(&prompt, &[]);
    assert_eq!(content.len(), 5);
    assert_eq!(content[0], json!({"type": "text", "text": "😀 "}));
    assert_eq!(content[1]["type"], "image");
    assert_eq!(content[1]["data"], "BBB");
    assert_eq!(content[2], json!({"type": "text", "text": " then "}));
    assert_eq!(content[3]["type"], "image");
    assert_eq!(content[3]["data"], "AAA");
    assert_eq!(content[4], json!({"type": "text", "text": " and [Image #99]"}));
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_questions_keep_the_answer_object_as_the_option_id() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent.clone());
    let task = mgr
        .create(NewAgentTask {
            instructions: None,
            project_root: None,
            prompt: text("ask"),
            provider: "codex".into(),
            config: vec![],
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::NeedsInput).await;
    let question = mgr
        .entries(&task.id, None)
        .unwrap()
        .iter()
        .find_map(|e| match e {
            AgentEntry::Permission { id, title, questions, .. } => {
                assert_eq!(title, "AskUserQuestion");
                assert_eq!(questions.len(), 2);
                assert_eq!(questions[0].question, "Which layout?");
                assert!(!questions[0].multi_select);
                assert_eq!(questions[1].question, "Which checks?");
                assert!(questions[1].multi_select);
                Some(*id)
            }
            _ => None,
        })
        .unwrap();
    let reply = json!({"Which layout?": ["List"], "Which checks?": ["Disk", "GPU temps"]}).to_string();
    mgr.respond(&task.id, question, Some(reply.clone())).unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    assert_eq!(*agent.permission_replies.lock(), [json!({"outcome": {"outcome": "selected", "optionId": reply}})]);

    let entries = mgr.entries(&task.id, None).unwrap();
    assert!(
        entries
            .iter()
            .any(|e| matches!(e, AgentEntry::Permission { chosen: Some(c), .. } if c == "List; Disk, GPU temps")),
        "{entries:?}"
    );
}

/// Qwen Code asks its questions as `_meta.qwenQuestions` with Submit/Cancel options; the
/// card answers with `answers` keyed by question index beside the Submit option's id.
#[tokio::test(flavor = "multi_thread")]
async fn qwen_questions_answer_by_index_beside_the_submit_option() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager(tmp.path(), Arc::new(FakeAgent::default()));
    let task = mgr
        .create(NewAgentTask {
            instructions: None,
            project_root: None,
            prompt: text("qwen ask"),
            provider: "codex".into(),
            config: vec![],
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::NeedsInput).await;
    let (id, title, questions) = mgr
        .entries(&task.id, None)
        .unwrap()
        .iter()
        .find_map(|e| match e {
            AgentEntry::Permission { id, title, questions, .. } => Some((*id, title.clone(), questions.clone())),
            _ => None,
        })
        .unwrap();
    assert_eq!(title, "Which database?", "the first question, not the request's own title");
    assert_eq!(
        questions,
        vec![
            AgentQuestion {
                answer_key: None,
                header: "Database".into(),
                question: "Which database?".into(),
                multi_select: false,
                options: vec![
                    AgentQuestionOption { label: "Postgres".into(), description: "Relational".into(), preview: None },
                    AgentQuestionOption { label: "Redis".into(), description: "Key-value".into(), preview: None },
                ],
            },
            AgentQuestion {
                answer_key: None,
                header: "Caches".into(),
                question: "Which caches?".into(),
                multi_select: true,
                options: vec![
                    AgentQuestionOption { label: "Disk".into(), description: String::new(), preview: None },
                    AgentQuestionOption { label: "Memory".into(), description: String::new(), preview: None },
                ],
            },
        ]
    );
    let reply = json!({"Which database?": ["Postgres"], "Which caches?": ["Disk", "Memory"]}).to_string();
    mgr.respond(&task.id, id, Some(reply)).unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;

    let entries = mgr.entries(&task.id, None).unwrap();
    let expected = format!("answered selected proceed_once {}", json!({"0": "Postgres", "1": "Disk, Memory"}));
    assert!(entries.iter().any(|e| matches!(e, AgentEntry::Agent { text } if text == &expected)), "{entries:?}");
    assert!(
        entries
            .iter()
            .any(|e| matches!(e, AgentEntry::Permission { chosen: Some(c), .. } if c == "Postgres; Disk, Memory")),
        "{entries:?}"
    );
}

/// A skipped Qwen question cancels the request: qwen-code reads the answers it expects
/// only beside a chosen option, and `reject` is none of the options it offered.
#[tokio::test(flavor = "multi_thread")]
async fn skipped_qwen_questions_cancel_the_request() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager(tmp.path(), Arc::new(FakeAgent::default()));
    let task = mgr
        .create(NewAgentTask {
            instructions: None,
            project_root: None,
            prompt: text("qwen ask"),
            provider: "codex".into(),
            config: vec![],
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::NeedsInput).await;
    let id = mgr
        .entries(&task.id, None)
        .unwrap()
        .iter()
        .find_map(|e| match e {
            AgentEntry::Permission { id, questions, .. } if !questions.is_empty() => Some(*id),
            _ => None,
        })
        .unwrap();
    mgr.respond(&task.id, id, Some("reject".into())).unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;

    let entries = mgr.entries(&task.id, None).unwrap();
    assert!(
        entries.iter().any(|e| matches!(e, AgentEntry::Agent { text } if text == "answered cancelled none null")),
        "{entries:?}"
    );
    assert!(
        entries.iter().any(|e| matches!(e, AgentEntry::Permission { chosen: Some(c), .. } if c == "Cancelled")),
        "{entries:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelling_resolves_the_open_permission_and_delete_forgets_the_task() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager(tmp.path(), Arc::new(FakeAgent::default()));
    let task = mgr
        .create(NewAgentTask {
            instructions: None,
            project_root: None,
            prompt: text("do it"),
            provider: "codex".into(),
            config: vec![],
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::NeedsInput).await;
    mgr.cancel(&task.id, None).unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    let entries = mgr.entries(&task.id, None).unwrap();
    assert!(entries.iter().any(|e| matches!(e, AgentEntry::Permission { chosen: Some(c), .. } if c == "Cancelled")));
    assert_eq!(entries.last(), Some(&AgentEntry::Agent { text: "chose none".into() }));
    assert_eq!(mgr.task(&task.id).unwrap().state.lock().task.model.as_deref(), Some("big"), "the agent's default");

    mgr.delete(&task.id, false, false).await.unwrap();
    assert!(mgr.entries(&task.id, None).is_err());
    assert!(!mgr.shared.sessions.list().unwrap().iter().any(|row| row.id == task.id));
    assert!(
        mgr.create(NewAgentTask {
            instructions: None,
            project_root: None,
            prompt: text(" "),
            provider: "codex".into(),
            config: vec![],
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .is_err()
    );
}

/// Drives the real Claude Code adapter (needs `npx`, network and a signed-in `claude`):
/// `THOUGHTWORKS_AGENT_E2E=1 cargo test -p ide-agent real_claude -- --ignored --nocapture`.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn real_claude_task_in_a_worktree() {
    if std::env::var_os("THOUGHTWORKS_AGENT_E2E").is_none() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    for args in [&["init", "-q", "-b", "main"][..], &["commit", "-q", "--allow-empty", "-m", "init"]] {
        let ok = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(&repo)
            .status()
            .unwrap()
            .success();
        assert!(ok);
    }
    let mgr = AgentManager::new(
        AgentPaths {
            project_root: repo.clone(),
            store_dir: tmp.path().join("store"),
            worktrees_dir: tmp.path().join("wt"),
            models_file: tmp.path().join("models.json"),
            cli_dir: tmp.path().join("agent-cli"),
            custom_agents_dir: None,
            home_dir: None,
            env_secrets: None,
            catalogs: Arc::default(),
        },
        tokio::runtime::Handle::current(),
    );
    let task = mgr
        .create(NewAgentTask {
            instructions: None,
            project_root: None,
            prompt: text("Create a file named hello.txt containing the single word hi. Do nothing else."),
            provider: "claude".into(),
            config: vec![AgentConfigChoice { id: "model".into(), value: "haiku".into() }],
            isolation: Isolation::Worktree,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(240);
    loop {
        assert!(std::time::Instant::now() < deadline, "timed out");
        let status = mgr.task(&task.id).unwrap().state.lock().task.status;
        match status {
            AgentStatus::NeedsInput => {
                let pending = mgr.entries(&task.id, None).unwrap().into_iter().rev().find_map(|e| match e {
                    AgentEntry::Permission { id, options, chosen: None, .. } => Some((id, options)),
                    _ => None,
                });
                if let Some((id, options)) = pending {
                    let allow = options.iter().find(|o| o.kind == "allow_once").or(options.first()).unwrap();
                    eprintln!("allowing: {}", allow.name);
                    let _ = mgr.respond(&task.id, id, Some(allow.id.clone()));
                }
            }
            AgentStatus::Ready | AgentStatus::Failed => break,
            _ => {}
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    for e in mgr.entries(&task.id, None).unwrap() {
        eprintln!("{e:?}");
    }
    let t = mgr.task(&task.id).unwrap().state.lock().task.clone();
    assert_eq!(t.status, AgentStatus::Ready, "{:?}", t.error);
    assert_eq!(t.model.as_deref(), Some("haiku"));
    let changes = mgr.changes(&task.id).await.unwrap();
    assert!(changes.iter().any(|c| c.rel_path == "hello.txt"), "{changes:?}");
    assert!(!repo.join("hello.txt").exists(), "the project checkout is untouched");
    assert!(!mgr.providers().iter().find(|p| p.id == "claude").unwrap().config.is_empty());
    mgr.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn hermes_session_info_names_the_task_and_counts_compressions() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager(tmp.path(), Arc::new(FakeAgent::default()));
    let task = mgr
        // "again" ends the turn at once; the default prompt waits for a permission answer.
        .create(NewAgentTask { prompt: text("again"), provider: "claude".into(), ..Default::default() })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    let handle = mgr.task(&task.id).unwrap();
    let info = |title: &str, depth: u32| {
        json!({"sessionUpdate": "session_info_update", "title": title, "updatedAt": "2026-11-18T18:35:32.068362+00:00",
            "_meta": {"hermes": {"sessionProvenance": {"sessionKind": "root", "parentHermesSessionId": null,
                "compressionDepth": depth}}}})
    };
    handle.on_update(None, &info("Make a 3-step plan and carry it out: 1) list the…", 0));
    handle.on_update(None, &info("List files and edit notes.txt", 0));
    let t = handle.state.lock().task.clone();
    assert_eq!(t.title, "List files and edit notes.txt", "the agent's latest title wins");
    assert_eq!(t.stats.compressions, 0);
    handle.on_update(None, &info("List files and edit notes.txt", 2));
    assert_eq!(handle.state.lock().task.stats.compressions, 2);
    mgr.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn renamed_titles_survive_updates_forks_and_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent.clone());
    let task = mgr
        .create(NewAgentTask {
            instructions: None,
            project_root: None,
            prompt: text("again"),
            provider: "claude".into(),
            config: Vec::new(),
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    let handle = mgr.task(&task.id).unwrap();
    // `/rename` reports an explicit title through the same update; later automatic names
    // must not replace it even though AgentManager.rename was not called.
    handle
        .on_update(None, &json!({"sessionUpdate": "session_info_update", "title": "Command title", "userNamed": true}));
    handle.on_update(None, &json!({"sessionUpdate": "session_info_update", "title": "Automatic title"}));
    assert_eq!(handle.state.lock().task.title, "Command title");
    let initial = handle.state.lock().task.title.clone();
    for title in [initial, "My task".to_owned(), "名".repeat(205)] {
        mgr.rename(&task.id, &title).unwrap();
        handle.on_update(None, &json!({"sessionUpdate": "session_info_update", "title": "Agent title"}));
        assert_eq!(handle.state.lock().task.title, title.chars().take(200).collect::<String>());
    }
    mgr.rename(&task.id, "  My task  ").unwrap();
    let copy = mgr.fork(&task.id, None).await.unwrap();
    let copied = mgr.task(&copy.id).unwrap();
    copied.on_update(None, &json!({"sessionUpdate": "session_info_update", "title": "Copied agent title"}));
    assert_eq!(copied.state.lock().task.title, "My task");
    mgr.shutdown();
    let restored = manager(tmp.path(), agent);
    let handle = restored.task(&task.id).unwrap();
    handle.on_update(None, &json!({"sessionUpdate": "session_info_update", "title": "Resumed title"}));
    assert_eq!(handle.state.lock().task.title, "My task");
    restored.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn clearing_a_custom_title_restores_the_automatic_one() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent.clone());
    let task = mgr
        .create(NewAgentTask { provider: "claude".into(), prompt: text("again"), ..Default::default() })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    let handle = mgr.task(&task.id).unwrap();
    assert_eq!(handle.state.lock().task.title, "again");
    // Blank while the title is still automatic changes nothing.
    mgr.rename(&task.id, "  ").unwrap();
    handle.on_update(None, &json!({"sessionUpdate": "session_info_update", "title": "List files"}));
    assert_eq!(handle.state.lock().task.title, "List files");
    mgr.rename(&task.id, "  ").unwrap();
    assert_eq!(handle.state.lock().task.title, "List files");

    mgr.rename(&task.id, "  My task  ").unwrap();
    handle.on_update(None, &json!({"sessionUpdate": "session_info_update", "title": "Ignored"}));
    assert_eq!(handle.state.lock().task.title, "My task");
    mgr.rename(&task.id, "").unwrap();
    assert_eq!(handle.state.lock().task.title, "List files");
    handle.on_update(None, &json!({"sessionUpdate": "session_info_update", "title": "After clear"}));
    assert_eq!(handle.state.lock().task.title, "After clear");

    mgr.rename(&task.id, "Kept").unwrap();
    mgr.shutdown();
    let restored = manager(tmp.path(), agent);
    let handle = restored.task(&task.id).unwrap();
    handle.on_update(None, &json!({"sessionUpdate": "session_info_update", "title": "Resumed title"}));
    assert_eq!(handle.state.lock().task.title, "Kept");
    restored.rename(&task.id, " ").unwrap();
    assert_eq!(handle.state.lock().task.title, "After clear");
    handle.on_update(None, &json!({"sessionUpdate": "session_info_update", "title": "Live again"}));
    assert_eq!(handle.state.lock().task.title, "Live again");

    // `/rename` keeps the title it replaced, so clearing the tab name can bring it back.
    handle
        .on_update(None, &json!({"sessionUpdate": "session_info_update", "title": "Command title", "userNamed": true}));
    handle.on_update(None, &json!({"sessionUpdate": "session_info_update", "title": "Ignored command"}));
    assert_eq!(handle.state.lock().task.title, "Command title");
    restored.rename(&task.id, " ").unwrap();
    assert_eq!(handle.state.lock().task.title, "Live again");
    restored.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn startup_warnings_survive_replay_and_restart_without_failing_the_task() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent.clone());
    let task = mgr
        .create(NewAgentTask { provider: "claude".into(), prompt: text("again"), ..Default::default() })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    let handle = mgr.task(&task.id).unwrap();
    handle.replaying.store(true, Ordering::Release);
    handle.turn_started.store(false, Ordering::Release);
    let client = Client::new(&handle, handle.shared.shutdown_epoch(), None);
    client.on_notification(WARNING_NOTIFICATION, json!({"message": "Project MCP config is disabled until trusted."}));
    client.on_notification(WARNING_NOTIFICATION, json!({"message": "  "}));
    client.on_notification(WARNING_NOTIFICATION, json!({}));
    assert_eq!(handle.state.lock().task.status, AgentStatus::Ready);
    assert!(!handle.turn_started.load(Ordering::Acquire));
    mgr.shutdown();
    let restored = manager(tmp.path(), agent);
    let handle = restored.task(&task.id).unwrap();
    assert_eq!(handle.state.lock().history.conversation.main.entries.iter().filter(|entry| matches!(entry, AgentEntry::Error {message} if message == "Project MCP config is disabled until trusted.")).count(), 1);
    restored.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn persistent_project_trust_needs_confirmation_even_with_bypass() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager(tmp.path(), Arc::new(FakeAgent::default()));
    let task = mgr
        .create(NewAgentTask { provider: "claude".into(), prompt: text("again"), ..Default::default() })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    let handle = mgr.task(&task.id).unwrap();
    handle.state.lock().task.config = config::options_of(&json!({"configOptions": [{
        "id": "mode", "category": "mode", "type": "select", "currentValue": "full-access",
        "options": [{"value": "full-access", "name": "Full Access"}]
    }]}));
    assert!(config::bypass_approvals(&handle.state.lock().task.config));
    let params = json!({"toolCall": {"toolCallId": "trust", "kind": "edit", "title": "Trust Project in Codex"},
    "options": [
        {"optionId": "codex-trust-project", "name": "Trust Project in Codex", "kind": "allow_always"},
        {"optionId": "codex-keep-untrusted", "name": "Keep Untrusted", "kind": "reject_once"}
    ]});
    let asking = {
        let handle = handle.clone();
        let params = params.clone();
        let epoch = handle.shared.shutdown_epoch();
        tokio::task::spawn_blocking(move || handle.ask_permission(&params, None, epoch))
    };
    wait_for(&mgr, &task.id, AgentStatus::NeedsInput).await;
    assert!(!asking.is_finished());
    let id = *handle.permissions.lock().keys().next().unwrap();
    mgr.respond(&task.id, id, Some("codex-keep-untrusted".into())).unwrap();
    assert_eq!(asking.await.unwrap()["outcome"]["optionId"], "codex-keep-untrusted");
    mgr.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn forks_rollbacks_and_steering() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent.clone());
    let new = |prompt: &str| NewAgentTask {
        instructions: None,
        project_root: None,
        prompt: text(prompt),
        provider: "claude".into(),
        config: Vec::new(),
        isolation: Isolation::Local,
        base: None,
        ..Default::default()
    };
    let task = mgr.create(new("again")).await.unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    mgr.prompt(&task.id, text("again"), false).await.unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    let caps = mgr.task(&task.id).unwrap().state.lock().task.capabilities;
    assert!(caps.fork && caps.rollback && caps.steer);

    // A copy from after the first turn: the new task drops the second once it loads.
    let copy = mgr.fork(&task.id, Some(1)).await.unwrap();
    assert_eq!(turn_starts(&mgr.entries(&copy.id, None).unwrap()).len(), 1);
    assert_eq!(mgr.task(&copy.id).unwrap().state.lock().pending_rollback, 1);
    mgr.prompt(&copy.id, text("again"), false).await.unwrap();
    wait_for(&mgr, &copy.id, AgentStatus::Ready).await;
    {
        let calls = agent.calls.lock();
        let load = calls.iter().rposition(|c| c == "session/load").unwrap();
        assert!(calls[load..].iter().any(|c| c == "_thoughtworks/rollback 1"));
    }

    // Undoing the last turn hands its message back.
    let undone = mgr.rollback(&task.id, 1, false).await.unwrap().unwrap();
    assert_eq!(undone.text, "again");
    assert_eq!(turn_starts(&mgr.entries(&task.id, None).unwrap()).len(), 1);
    assert!(agent.calls.lock().iter().any(|c| c == "_thoughtworks/rollback 1"));

    // A message sent now while the agent works joins the turn.
    mgr.prompt(&task.id, text("wait"), false).await.unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Running).await;
    mgr.prompt(&task.id, text("also this"), true).await.unwrap();
    assert!(agent.calls.lock().iter().any(|c| c == "_thoughtworks/steer \"also this\""));
    let entries = mgr.entries(&task.id, None).unwrap();
    assert!(matches!(entries.last(), Some(AgentEntry::User { steered: true, .. })));
    assert!(mgr.task(&task.id).unwrap().state.lock().task.queue.is_empty());
    mgr.cancel(&task.id, None).unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;

    // Dropping every turn starts a fresh session instead of rewinding the agent's history.
    let handle = mgr.task(&task.id).unwrap();
    for (parent, child) in [(None, "child"), (Some("child"), "grandchild")] {
        handle.on_update(
            parent,
            &json!({"sessionUpdate": "subagent_update", "sessionId": child,
            "state": {"state": "idle", "stopReason": "end_turn"}}),
        );
    }
    handle.state.lock().history.conversation.main.entries.insert(0, AgentEntry::Agent { text: "Welcome".into() });
    let rewinds = agent.calls.lock().iter().filter(|c| c.starts_with("_thoughtworks/rollback")).count();
    let first = mgr.rollback(&task.id, 0, false).await.unwrap().unwrap();
    assert_eq!(first.text, "again");
    assert!(mgr.entries(&task.id, None).unwrap().is_empty());
    assert!(mgr.task(&task.id).unwrap().state.lock().session_id.is_none());
    assert!(handle.state.lock().history.conversation.saved_subagents().is_empty());
    assert!(handle.state.lock().task.usage.is_none());
    assert_eq!(agent.calls.lock().iter().filter(|c| c.starts_with("_thoughtworks/rollback")).count(), rewinds);
    mgr.shutdown();
    let restored = manager(tmp.path(), agent.clone());
    assert!(restored.entries(&task.id, None).unwrap().is_empty());
    restored.prompt(&task.id, first, false).await.unwrap();
    wait_for(&restored, &task.id, AgentStatus::Ready).await;
    assert_eq!(turn_starts(&restored.entries(&task.id, None).unwrap()).len(), 1);
    assert_eq!(agent.calls.lock().last().unwrap(), "session/prompt");
    restored.shutdown();
}

const NATIVE_SOURCE: &str = "11111111-1111-4111-8111-111111111111";
const NATIVE_TARGET: &str = "22222222-2222-4222-8222-222222222222";

/// Plants a recorded claude transcript for `session_id` under the project's escaped folder.
fn plant_claude_session(mgr: &AgentManager, root: &Path, session_id: &str) {
    let config = root.join("claude-config");
    mgr.set_builtin_env(
        "claude",
        [("CLAUDE_CONFIG_DIR".to_string(), config.to_string_lossy().into_owned())].into_iter().collect(),
    )
    .unwrap();
    mgr.reload_providers();
    let escaped: String =
        root.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let transcript = config.join("projects").join(escaped).join(format!("{session_id}.jsonl"));
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    std::fs::write(
        &transcript,
        format!(
            "{}\n",
            json!({
                "type": "user",
                "uuid": "u1",
                "parentUuid": null,
                "message": {"role": "user", "content": "fix the login bug"},
                "cwd": root.to_string_lossy(),
            })
        ),
    )
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn forks_a_running_task_up_to_its_finished_turns() {
    for cuts_forks in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let agent = Arc::new(FakeAgent { cuts_forks, ..Default::default() });
        let mgr = manager(tmp.path(), agent.clone());
        let task = mgr
            .create(NewAgentTask {
                prompt: text("again"),
                provider: "claude".into(),
                isolation: Isolation::Local,
                ..Default::default()
            })
            .await
            .unwrap();
        wait_for(&mgr, &task.id, AgentStatus::Ready).await;
        mgr.prompt(&task.id, text("wait"), false).await.unwrap();
        wait_for(&mgr, &task.id, AgentStatus::Running).await;

        // The running turn stays behind, whatever was asked for.
        for turns in [None, Some(2)] {
            let copy = mgr.fork(&task.id, turns).await.unwrap();
            assert_eq!(copy.status, AgentStatus::Ready);
            let entries = mgr.entries(&copy.id, None).unwrap();
            assert_eq!(turn_starts(&entries).len(), 1);
            assert!(!entries.iter().any(|e| matches!(e, AgentEntry::User { text, .. } if text == "wait")));
            let pending = mgr.task(&copy.id).unwrap().state.lock().pending_rollback;
            assert_eq!(pending, if cuts_forks { 0 } else { 1 });
            assert_eq!(agent.forks.lock().last().unwrap().pointer("/_meta/openidea/forkTurns"), Some(&json!(1)));
        }
        assert_eq!(mgr.task(&task.id).unwrap().state.lock().task.status, AgentStatus::Running);
        mgr.cancel(&task.id, None).unwrap();
        wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_running_first_turn_cannot_be_forked() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent.clone());
    let task = mgr
        .create(NewAgentTask {
            prompt: text("wait"),
            provider: "claude".into(),
            isolation: Isolation::Local,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Running).await;
    assert!(mgr.fork(&task.id, None).await.is_err());
    mgr.cancel(&task.id, None).unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn fork_session_starts_a_ready_task_as_the_recorded_session_s_fork() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent.clone());
    plant_claude_session(&mgr, tmp.path(), NATIVE_SOURCE);

    let task = mgr.fork_session("claude", NATIVE_SOURCE, tmp.path()).unwrap();
    assert_eq!(task.provider, "claude");
    assert_eq!(task.status, AgentStatus::Ready);
    assert_eq!(task.isolation, Isolation::Local);

    mgr.prompt(&task.id, text("again"), true).await.unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;

    let forks = agent.forks.lock().clone();
    assert_eq!(forks.len(), 1, "one fork start");
    assert_eq!(forks[0]["sessionId"], NATIVE_SOURCE);
    let target = forks[0]["_meta"]["openidea"]["forkSessionId"].as_str().unwrap();
    assert!(canonical_uuid(target), "the host chooses a canonical fork id: {target}");
    assert_ne!(target, NATIVE_SOURCE);
    assert!(
        !agent.calls.lock().iter().any(|call| call == "session/new" || call == "session/load"),
        "the task forks the recorded session instead of starting or loading another"
    );
    assert_eq!(mgr.task(&task.id).unwrap().state.lock().session_id.as_deref(), Some(target));
    mgr.shutdown();
}

/// Plants a recorded codex rollout for `session_id` under the home `.codex/sessions` tree.
fn plant_codex_session(root: &Path, session_id: &str) {
    let dir = root.join(".codex").join("sessions").join("2026").join("11").join("23");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(format!("rollout-{session_id}.jsonl")),
        format!(
            "{}\n{}\n",
            json!({"type": "session_meta", "payload": {"id": session_id, "cwd": root.to_string_lossy()}}),
            json!({"type": "event_msg", "payload": {"type": "user_message", "message": "fix the login bug"}})
        ),
    )
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn deleting_a_task_can_also_delete_the_agents_own_session() {
    const OTHER: &str = "22222222-2222-4222-8222-222222222222";
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager(tmp.path(), Arc::new(FakeAgent::default()));
    let _down = ShutDown(&mgr);
    plant_claude_session(&mgr, tmp.path(), NATIVE_SOURCE);
    plant_claude_session(&mgr, tmp.path(), OTHER);
    plant_codex_session(tmp.path(), NATIVE_SOURCE);
    plant_copilot_session(tmp.path(), NATIVE_SOURCE);
    let escaped: String =
        tmp.path().to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let claude = tmp.path().join("claude-config/projects").join(escaped);
    std::fs::create_dir_all(claude.join(NATIVE_SOURCE).join("subagents")).unwrap();
    let codex = tmp.path().join(".codex/sessions/2026/11/23").join(format!("rollout-{NATIVE_SOURCE}.jsonl"));
    let copilot = tmp.path().join(".copilot/session-state").join(NATIVE_SOURCE);

    // Without the option, the CLI's history stays.
    let kept = mgr.import_session("claude", OTHER).unwrap().id;
    mgr.delete(&kept, false, false).await.unwrap();
    assert!(claude.join(format!("{OTHER}.jsonl")).is_file());

    for provider in ["claude", "codex", "copilot"] {
        let id = mgr.import_session(provider, NATIVE_SOURCE).unwrap().id;
        mgr.delete(&id, false, true).await.unwrap();
    }
    assert!(!claude.join(format!("{NATIVE_SOURCE}.jsonl")).exists());
    assert!(!claude.join(NATIVE_SOURCE).exists(), "the transcript's folder goes with it");
    assert!(claude.join(format!("{OTHER}.jsonl")).is_file(), "other sessions stay");
    assert!(!codex.exists());
    assert!(!copilot.exists());
}

/// Plants a recorded Copilot session below the test home.
fn plant_copilot_session(root: &Path, session_id: &str) {
    let dir = root.join(".copilot").join("session-state").join(session_id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("workspace.yaml"),
        format!("id: {session_id}\ncwd: {}\nname: Fix the Copilot parser\n", root.to_string_lossy()),
    )
    .unwrap();
    std::fs::write(
        dir.join("events.jsonl"),
        format!(
            "{}\n",
            json!({
                "type": "user.message",
                "data": {"content": "fix the Copilot parser"}
            })
        ),
    )
    .unwrap();
}

/// Plants a recorded jcode session below the test home.
fn plant_jcode_session(root: &Path, session_id: &str) {
    let dir = root.join(".jcode").join("sessions");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(format!("session_{session_id}.json")),
        json!({
            "id": session_id,
            "title": "Fix the parser",
            "working_dir": root.to_string_lossy(),
            "messages": [{"id": "m1", "role": "user",
                "content": [{"type": "text", "text": "fix the parser"}]}]
        })
        .to_string(),
    )
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn imports_jcode_sessions_and_loads_their_history() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent.clone());
    plant_jcode_session(tmp.path(), NATIVE_SOURCE);

    let sessions = mgr.external_sessions();
    assert!(
        sessions.iter().any(|session| session.provider == "jcode" && session.session_id == NATIVE_SOURCE),
        "{sessions:?}"
    );
    let task = mgr.import_session("jcode", NATIVE_SOURCE).unwrap();
    assert_eq!(task.provider, "jcode");
    assert_eq!(task.title, "Fix the parser");

    for _ in 0..200 {
        if agent.calls.lock().iter().any(|call| call == "session/load")
            && mgr.entries(&task.id, None).unwrap().len() >= 2
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(agent.calls.lock().iter().any(|call| call == "session/load"));
    assert!(
        mgr.entries(&task.id, None)
            .unwrap()
            .iter()
            .any(|entry| matches!(entry, AgentEntry::User { text, .. } if text == "earlier question"))
    );
    mgr.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn imports_copilot_sessions_and_loads_their_history() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent.clone());
    plant_copilot_session(tmp.path(), NATIVE_SOURCE);

    let sessions = mgr.external_sessions();
    assert!(sessions.iter().any(|session| session.provider == "copilot" && session.session_id == NATIVE_SOURCE));
    let task = mgr.import_session("copilot", NATIVE_SOURCE).unwrap();
    assert_eq!(task.provider, "copilot");

    for _ in 0..200 {
        if agent.calls.lock().iter().any(|call| call == "session/load")
            && mgr.entries(&task.id, None).unwrap().len() >= 2
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(agent.calls.lock().iter().any(|call| call == "session/load"));
    assert!(
        mgr.entries(&task.id, None)
            .unwrap()
            .iter()
            .any(|entry| matches!(entry, AgentEntry::User { text, .. } if text == "earlier question"))
    );
    mgr.shutdown();
}

fn session_calls(agent: &FakeAgent) -> Vec<String> {
    agent.calls.lock().iter().filter(|c| c.starts_with("session/")).cloned().collect()
}

/// Imports a claude session whose load fails, which leaves what a quit during the load leaves
/// too: a task that holds the recorded session but no conversation.
async fn import_without_history(dir: &Path) -> String {
    let agent = Arc::new(FakeAgent {
        load_error: Some((codes::INTERNAL_ERROR, "Claude Code exited".into())),
        ..Default::default()
    });
    let mgr = manager(dir, agent.clone());
    let _down = ShutDown(&mgr);
    plant_claude_session(&mgr, dir, NATIVE_SOURCE);
    let id = mgr.import_session("claude", NATIVE_SOURCE).unwrap().id;
    for _ in 0..300 {
        if !session_calls(&agent).is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(session_calls(&agent), ["session/load"]);
    assert!(mgr.entries(&id, None).unwrap().is_empty());
    id
}

#[tokio::test(flavor = "multi_thread")]
async fn an_imported_task_without_its_history_loads_it_when_shown() {
    let tmp = tempfile::tempdir().unwrap();
    let id = import_without_history(tmp.path()).await;

    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent.clone());
    let _down = ShutDown(&mgr);
    for _ in 0..300 {
        if !mgr.entries(&id, None).unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let entries = mgr.entries(&id, None).unwrap();
    assert!(matches!(&entries[0], AgentEntry::User { text, .. } if text == "earlier question"), "{entries:?}");
    assert_eq!(session_calls(&agent), ["session/load"], "loaded once, however often it is shown");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_history_load_leaves_the_new_session_to_the_user() {
    let tmp = tempfile::tempdir().unwrap();
    let id = import_without_history(tmp.path()).await;

    let agent = Arc::new(FakeAgent {
        load_error: Some((codes::INTERNAL_ERROR, "no conversation found".into())),
        ..Default::default()
    });
    let mgr = manager(tmp.path(), agent.clone());
    let _down = ShutDown(&mgr);
    mgr.entries(&id, None).unwrap();
    for _ in 0..300 {
        if !session_calls(&agent).is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    mgr.entries(&id, None).unwrap();
    assert_eq!(session_calls(&agent), ["session/load"], "tried once in this run");

    mgr.prompt(&id, text("again"), false).await.unwrap();
    wait_for(&mgr, &id, AgentStatus::Failed).await;
    assert_eq!(session_calls(&agent), ["session/load", "session/load"], "no new session behind the user's back");
    assert!(mgr.entries(&id, None).unwrap().iter().any(|e| matches!(e,
        AgentEntry::Error { message } if message.contains("Send the message again"))));
}

#[tokio::test(flavor = "multi_thread")]
async fn fork_session_uses_the_id_codex_assigns() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent.clone());
    plant_codex_session(tmp.path(), NATIVE_SOURCE);

    let task = mgr.fork_session("codex", NATIVE_SOURCE, tmp.path()).unwrap();
    assert_eq!(task.status, AgentStatus::Ready);
    mgr.prompt(&task.id, text("again"), true).await.unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;

    let forks = agent.forks.lock().clone();
    assert_eq!(forks.len(), 1);
    assert_eq!(forks[0]["sessionId"], NATIVE_SOURCE);
    assert!(forks[0].pointer("/_meta/openidea/forkSessionId").is_none(), "codex names its own fork");
    assert_eq!(mgr.task(&task.id).unwrap().state.lock().session_id.as_deref(), Some("s2"));
    mgr.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn fork_session_uses_the_id_copilot_assigns() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent.clone());
    plant_copilot_session(tmp.path(), NATIVE_SOURCE);

    let task = mgr.fork_session("copilot", NATIVE_SOURCE, tmp.path()).unwrap();
    for _ in 0..200 {
        if !agent.forks.lock().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let forks = agent.forks.lock().clone();
    assert_eq!(forks.len(), 1);
    assert_eq!(forks[0]["sessionId"], NATIVE_SOURCE);
    assert!(forks[0].pointer("/_meta/openidea/forkSessionId").is_none(), "copilot names its own fork");
    assert_eq!(mgr.task(&task.id).unwrap().state.lock().session_id.as_deref(), Some("s2"));
    mgr.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn fork_session_rejects_invalid_input_before_starting() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent.clone());
    plant_claude_session(&mgr, tmp.path(), NATIVE_SOURCE);

    // Non-native provider, malformed id, unknown session, wrong directory.
    let cases: [(&str, &str, &Path, ide_core::error::ErrorKind); 4] = [
        ("gemini", NATIVE_SOURCE, tmp.path(), ide_core::error::ErrorKind::InvalidInput),
        ("claude", "not-a-uuid", tmp.path(), ide_core::error::ErrorKind::InvalidInput),
        ("claude", NATIVE_TARGET, tmp.path(), ide_core::error::ErrorKind::NotFound),
        ("claude", NATIVE_SOURCE, Path::new("/elsewhere"), ide_core::error::ErrorKind::InvalidInput),
    ];
    for (index, (provider, id, cwd, kind)) in cases.into_iter().enumerate() {
        let error = mgr.fork_session(provider, id, cwd).unwrap_err();
        assert_eq!(error.kind, kind, "case {index}: {error}");
    }
    // A session already held by a task cannot be forked again.
    mgr.import_session("claude", NATIVE_SOURCE).unwrap();
    let error = mgr.fork_session("claude", NATIVE_SOURCE, tmp.path()).unwrap_err();
    assert_eq!(error.kind, ide_core::error::ErrorKind::InvalidInput, "{error}");
    assert!(agent.calls.lock().is_empty(), "no process may start");
    mgr.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn usage_limits_and_late_settings() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent.clone());
    let task = mgr
        .create(NewAgentTask {
            instructions: None,
            project_root: None,
            prompt: text("limit"),
            provider: "claude".into(),
            // `effort` isn't offered until the session runs.
            config: vec![AgentConfigChoice { id: "effort".into(), value: "high".into() }],
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Limited).await;
    assert_eq!(mgr.task(&task.id).unwrap().state.lock().task.resets_ms, Some(1234.0));

    mgr.prompt(&task.id, text("late option"), false).await.unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    for _ in 0..100 {
        if agent.calls.lock().iter().any(|c| c == "session/set_config_option \"high\"") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(agent.calls.lock().iter().any(|c| c == "session/set_config_option \"high\""));
    let config = mgr.task(&task.id).unwrap().state.lock().task.config.clone();
    assert_eq!(config.iter().find(|o| o.id == "effort").unwrap().current.as_deref(), Some("high"));
}

fn effort_options(levels: &[&str], current: &str) -> Vec<Value> {
    vec![json!({"id": "effort", "category": "thought_level", "type": "select", "currentValue": current,
        "options": levels.iter().map(|v| json!({"value": v, "name": v})).collect::<Vec<_>>()})]
}

#[tokio::test(flavor = "multi_thread")]
async fn changing_an_idle_tasks_settings_keeps_its_models_effort_levels() {
    // Idle selections use cached model controls or discover them before the next prompt.
    for (option, value) in [("mode", "code"), ("model", "big")] {
        let tmp = tempfile::tempdir().unwrap();
        let agent = Arc::new(FakeAgent::default());
        *agent.model_options.lock() = HashMap::from([
            ("big".into(), effort_options(&["low", "high"], "high")),
            ("small".into(), effort_options(&["minimal", "medium"], "minimal")),
        ]);
        let mgr = manager(tmp.path(), agent.clone());
        let task = mgr
            .create(NewAgentTask {
                project_root: None,
                prompt: text("again"),
                provider: "claude-acp".into(),
                config: vec![],
                isolation: Isolation::Local,
                base: None,
                ..Default::default()
            })
            .await
            .unwrap();
        wait_for(&mgr, &task.id, AgentStatus::Ready).await;
        mgr.shutdown();
        let restored = manager(tmp.path(), agent);
        restored.set_config(&task.id, "model", "small".into()).await.unwrap();
        {
            let small = restored.task(&task.id).unwrap();
            let small = small.state.lock();
            let effort = small.task.config.iter().find(|option| option.id == "effort").unwrap();
            assert_eq!(
                effort.values.iter().map(|value| value.value.as_str()).collect::<Vec<_>>(),
                ["minimal", "medium"]
            );
        }
        restored.set_config(&task.id, "model", "big".into()).await.unwrap();
        restored.set_config(&task.id, option, value.into()).await.unwrap();
        let levels = restored.shared.paths.catalogs.cached(&restored.shared, "claude-acp").thought_levels;
        let big = levels.get("big").and_then(|levels| levels.first());
        assert_eq!(big.map(|o| o.values.len()), Some(2), "{option}: {levels:?}");
        restored.shutdown();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn idle_model_switches_discover_controls_and_no_control_models_without_another_prompt() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    *agent.model_options.lock() = HashMap::from([
        ("big".into(), effort_options(&["low", "high"], "high")),
        ("small".into(), effort_options(&["minimal", "medium"], "minimal")),
        ("plain".into(), vec![]),
    ]);
    let mgr = manager(tmp.path(), agent.clone());
    let task = mgr
        .create(NewAgentTask {
            prompt: text("again"),
            provider: "claude-acp".into(),
            isolation: Isolation::Local,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    mgr.shutdown();
    let restored = manager(tmp.path(), agent.clone());
    assert!(
        !restored.shared.paths.catalogs.cached(&restored.shared, "claude-acp").thought_levels.contains_key("small")
    );
    agent.calls.lock().clear();
    restored.set_config(&task.id, "model", "small".into()).await.unwrap();
    let current = restored.task(&task.id).unwrap();
    let config = current.state.lock().task.config.clone();
    let effort = config.iter().find(|option| option.id == "effort").unwrap();
    assert_eq!(effort.values.iter().map(|value| value.value.as_str()).collect::<Vec<_>>(), ["minimal", "medium"]);
    restored.set_config(&task.id, "effort", "medium".into()).await.unwrap();
    restored.set_config(&task.id, "model", "plain".into()).await.unwrap();
    assert!(!current.state.lock().task.config.iter().any(config::is_per_model_option));
    let known = restored.shared.paths.catalogs.cached(&restored.shared, "claude-acp");
    assert!(known.thought_levels["plain"].is_empty());
    assert_eq!(known.config.iter().find(|option| option.id == "model").unwrap().current.as_deref(), Some("big"));
    {
        let mut calls = agent.calls.lock();
        assert!(!calls.iter().any(|call| call == "session/prompt" || call == "session/load"));
        assert_eq!(calls.iter().filter(|call| *call == "session/new").count(), 2);
        calls.clear();
    }
    restored.set_config(&task.id, "model", "small".into()).await.unwrap();
    assert!(agent.calls.lock().is_empty(), "a known model remains a cache-only selection");
    assert!(current.live.lock().is_none(), "discovery never mutates a task's live session");
    restored.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn session_without_a_model_option_can_select_from_a_recovered_catalog() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    *agent.model_options.lock() = HashMap::from([
        ("big".into(), effort_options(&["low", "high"], "high")),
        ("small".into(), effort_options(&["minimal", "medium"], "minimal")),
    ]);
    let mgr = manager(tmp.path(), agent);
    let task = mgr
        .create(NewAgentTask {
            prompt: text("again"),
            provider: "claude-acp".into(),
            isolation: Isolation::Local,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;

    let spec = mgr.shared.spec("claude-acp").unwrap();
    let (_, flight) = mgr.shared.paths.catalogs.request(&mgr.shared, spec, true, None);
    if let Some(mut ready) = flight {
        tokio::time::timeout(Duration::from_secs(5), async {
            while !*ready.borrow_and_update() {
                ready.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
    }
    {
        let task = mgr.task(&task.id).unwrap();
        let mut state = task.state.lock();
        state.task.config.retain(|option| option.category.as_deref() != Some("model"));
        state.task.model = Some("stale-model".into());
    }

    mgr.set_config(&task.id, "model", "small".into()).await.unwrap();
    let task = mgr.task(&task.id).unwrap();
    {
        let state = task.state.lock();
        assert_eq!(state.task.model.as_deref(), Some("small"));
        let model = state.task.config.iter().find(|option| option.category.as_deref() == Some("model")).unwrap();
        assert_eq!(model.current.as_deref(), Some("small"));
        assert!(model.values.iter().any(|value| value.value == "small"));
    }
    mgr.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn idle_model_discovery_failure_restores_the_previous_choice_without_claiming_no_controls() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    *agent.extra_options.lock() = effort_options(&["low", "high"], "low");
    let mgr = manager(tmp.path(), agent.clone());
    let task = mgr
        .create(NewAgentTask {
            prompt: text("again"),
            provider: "claude-acp".into(),
            isolation: Isolation::Local,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    mgr.shutdown();
    let restored = manager(tmp.path(), agent.clone());
    agent.calls.lock().clear();
    assert!(restored.set_config(&task.id, "model", "small".into()).await.is_err());
    let current = restored.task(&task.id).unwrap();
    assert_eq!(current.state.lock().task.model.as_deref(), Some("big"));
    assert!(current.state.lock().task.config.iter().any(|option| option.id == "effort"));
    assert!(
        !restored.shared.paths.catalogs.cached(&restored.shared, "claude-acp").thought_levels.contains_key("small")
    );
    assert!(!agent.calls.lock().iter().any(|call| call == "session/prompt"));
    restored.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn rapid_idle_model_switches_share_discovery_and_never_apply_a_stale_completion() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    *agent.model_options.lock() = HashMap::from([
        ("big".into(), effort_options(&["low", "high"], "high")),
        ("small".into(), effort_options(&["minimal", "medium"], "minimal")),
        ("plain".into(), vec![]),
    ]);
    let mgr = manager(tmp.path(), agent.clone());
    let task = mgr
        .create(NewAgentTask {
            prompt: text("again"),
            provider: "claude-acp".into(),
            isolation: Isolation::Local,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    mgr.shutdown();
    let restored = Arc::new(manager(tmp.path(), agent.clone()));
    agent.calls.lock().clear();
    let (release, gate) = std::sync::mpsc::channel();
    *agent.model_config_gate.lock() = Some(gate);
    let first = tokio::spawn({
        let restored = restored.clone();
        let id = task.id.clone();
        async move { restored.set_config(&id, "model", "small".into()).await }
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while agent.model_config_gate.lock().is_some() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let duplicate = restored.set_config(&task.id, "model", "small".into());
    tokio::pin!(duplicate);
    tokio::select! {
        biased;
        result = &mut duplicate => panic!("duplicate selection must join the pending discovery: {result:?}"),
        _ = tokio::task::yield_now() => {}
    }
    restored.set_config(&task.id, "model", "plain".into()).await.unwrap();
    release.send(()).unwrap();
    first.await.unwrap().unwrap();
    duplicate.await.unwrap();
    let current = restored.task(&task.id).unwrap();
    assert_eq!(current.state.lock().task.model.as_deref(), Some("plain"));
    assert!(!current.state.lock().task.config.iter().any(config::is_per_model_option));
    let catalog = restored.shared.paths.catalogs.cached(&restored.shared, "claude-acp");
    assert!(catalog.thought_levels["plain"].is_empty());
    assert!(!catalog.thought_levels.contains_key("small"), "obsolete discovery cannot populate model settings");
    assert_eq!(agent.calls.lock().iter().filter(|call| *call == "session/new").count(), 2);
    assert!(!agent.calls.lock().iter().any(|call| call == "session/prompt"));
    restored.shutdown();
}

/// A model request reaches the catalogs from a blocking task, so it may arrive after a newer
/// selection's; arriving late, it must not supersede (and abort) the newer discovery.
#[tokio::test(flavor = "multi_thread")]
async fn a_late_model_request_never_supersedes_a_newer_discovery() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    *agent.model_options.lock() = HashMap::from([
        ("big".into(), effort_options(&["low", "high"], "high")),
        ("small".into(), effort_options(&["minimal", "medium"], "minimal")),
        ("plain".into(), vec![]),
    ]);
    let mgr = manager(tmp.path(), agent.clone());
    let task = mgr
        .create(NewAgentTask {
            prompt: text("again"),
            provider: "claude-acp".into(),
            isolation: Isolation::Local,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    mgr.shutdown();
    let restored = Arc::new(manager(tmp.path(), agent.clone()));
    let (catalogs, shared) = (restored.shared.paths.catalogs.clone(), restored.shared.clone());
    let spec = || shared.spec("claude-acp").unwrap();

    let late = catalogs.ticket();
    let (release, gate) = std::sync::mpsc::channel();
    *agent.model_config_gate.lock() = Some(gate);
    let newer = {
        let (catalogs, shared) = (catalogs.clone(), shared.clone());
        tokio::spawn(async move { catalogs.load_levels(&shared, "claude-acp", "plain").await })
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        while agent.model_config_gate.lock().is_some() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(catalogs.flight_model(&shared, "claude-acp"), Some(Some("plain".into())));

    catalogs.request_as_of(&shared, spec(), "small", late);
    assert_eq!(catalogs.flight_model(&shared, "claude-acp"), Some(Some("plain".into())), "not superseded");
    release.send(()).unwrap();
    assert_eq!(newer.await.unwrap().unwrap(), Vec::<AgentConfigOption>::new());
    restored.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn explicit_service_tier_reaches_the_session_even_when_it_matches_the_reported_default() {
    for value in [None, Some("false"), Some("true")] {
        let tmp = tempfile::tempdir().unwrap();
        let agent = Arc::new(FakeAgent::default());
        *agent.extra_options.lock() = vec![json!({
            "id": "service_tier", "name": "Fast", "category": "model_config", "type": "select",
            "currentValue": value.unwrap_or("true"),
            "options": [{"value": "false"}, {"value": "true"}]
        })];
        let mgr = manager(tmp.path(), agent.clone());
        let task = mgr
            .create(NewAgentTask {
                prompt: text("again"),
                provider: "codex".into(),
                config: value
                    .map(|value| vec![AgentConfigChoice { id: "service_tier".into(), value: value.into() }])
                    .unwrap_or_default(),
                isolation: Isolation::Local,
                ..Default::default()
            })
            .await
            .unwrap();
        wait_for(&mgr, &task.id, AgentStatus::Ready).await;
        let calls = agent.calls.lock();
        let prompt = calls.iter().position(|call| call == "session/prompt").unwrap();
        if let Some(value) = value {
            let setting = calls
                .iter()
                .position(|call| call == &format!("session/set_config_option \"{value}\""))
                .expect("an explicit tier must not be mistaken for an inherited default");
            assert!(setting < prompt);
        } else {
            assert!(!calls.iter().any(|call| call == "session/set_config_option"));
        }
        drop(calls);
        mgr.shutdown();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn upfront_effort_is_validated_after_changing_model_before_the_prompt() {
    for (effort, applied) in [("medium", true), ("high", false)] {
        let tmp = tempfile::tempdir().unwrap();
        let agent = Arc::new(FakeAgent::default());
        *agent.model_options.lock() = HashMap::from([
            ("big".into(), effort_options(&["low", "high"], "low")),
            ("small".into(), effort_options(&["minimal", "medium"], "minimal")),
        ]);
        let mgr = manager(tmp.path(), agent.clone());
        let task = mgr
            .create(NewAgentTask {
                instructions: None,
                project_root: None,
                prompt: text("again"),
                provider: "claude".into(),
                // Reversed on purpose: model must be set before validating effort.
                config: vec![
                    AgentConfigChoice { id: "effort".into(), value: effort.into() },
                    AgentConfigChoice { id: "model".into(), value: "small".into() },
                ],
                isolation: Isolation::Local,
                base: None,
                ..Default::default()
            })
            .await
            .unwrap();
        wait_for(&mgr, &task.id, AgentStatus::Ready).await;
        let calls = agent.calls.lock();
        let model = calls.iter().position(|c| c == "session/set_config_option \"small\"").unwrap();
        let effort_call = calls.iter().position(|c| c == &format!("session/set_config_option \"{effort}\""));
        assert_eq!(effort_call.is_some(), applied);
        if let Some(effort_call) = effort_call {
            let prompt = calls.iter().position(|c| c == "session/prompt").unwrap();
            assert!(model < effort_call && effort_call < prompt);
        }
        drop(calls);
        mgr.shutdown();
    }
}

#[test]
fn retry_updates_become_a_countdown() {
    let update =
        json!({"sessionUpdate": RETRY_UPDATE, "attempt": 2, "maxRetries": 10, "retryDelayMs": 1500, "error": ""});
    assert_eq!(
        retry_of(&update, 1000.0),
        Some(AgentRetry { attempt: 2, max_retries: Some(10), retry_at_ms: 2500.0, error: None, deadline_ms: None })
    );
    assert_eq!(retry_of(&json!({"sessionUpdate": RETRY_UPDATE}), 0.0), None, "no attempt");
}

#[test]
fn usage_limits_and_cost_skip_what_is_malformed() {
    let limits = config::limits_of(&json!({"sessionUpdate": LIMITS_UPDATE, "limits": [
        {"window": "seven_day", "usedPercent": 140.0},
        {"window": "", "usedPercent": 10.0},
        {"window": "five_hour"},
    ]}));
    assert_eq!(limits, [AgentLimit { window: "seven_day".into(), used_percent: 100.0, resets_ms: None }]);
    let usage = config::usage_of(&json!({"used": 1, "size": 2, "cost": {"amount": -1.0, "currency": "USD"}}));
    assert_eq!(usage.map(|u| u.cost), Some(None), "a negative cost is dropped, the context use kept");
}

#[tokio::test(flavor = "multi_thread")]
async fn cursor_approval_switch_resolves_pending_and_survives_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent.clone());
    let new = || NewAgentTask {
        instructions: None,
        project_root: None,
        prompt: text("Fix"),
        provider: "cursor".into(),
        config: Vec::new(),
        isolation: Isolation::Local,
        base: None,
        ..Default::default()
    };
    let task = mgr.create(new()).await.unwrap();
    wait_for(&mgr, &task.id, AgentStatus::NeedsInput).await;
    mgr.set_config(&task.id, config::CURSOR_APPROVAL, "bypass".into()).await.unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    assert!(
        mgr.entries(&task.id, None)
            .unwrap()
            .iter()
            .any(|e| matches!(e, AgentEntry::Permission { chosen: Some(name), .. } if name == "Allow"))
    );
    // Agent config updates must not erase the client's approval setting.
    mgr.prompt(&task.id, text("late option"), false).await.unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    let t = mgr.task(&task.id).unwrap();
    assert!(config::bypass_approvals(&t.state.lock().task.config));
    t.kill();
    mgr.prompt(&task.id, text("Fix again"), false).await.unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    assert!(!agent.calls.lock().iter().any(|c| c.contains("bypass")));
    assert!(config::bypass_approvals(&mgr.shared.known_config("cursor")));
    mgr.set_config(&task.id, config::CURSOR_APPROVAL, "ask".into()).await.unwrap();
    mgr.prompt(&task.id, text("Fix once more"), false).await.unwrap();
    wait_for(&mgr, &task.id, AgentStatus::NeedsInput).await;
    mgr.cancel(&task.id, None).unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    // A task created without choosing approvals still asks; the New Task page sends the default.
    let other = mgr.create(new()).await.unwrap();
    wait_for(&mgr, &other.id, AgentStatus::NeedsInput).await;
    mgr.cancel(&other.id, None).unwrap();
    wait_for(&mgr, &other.id, AgentStatus::Ready).await;
    mgr.shutdown();
}

/// Saving or dropping a Cursor instance on disk is reflected on the very first `providers()` call.
#[tokio::test(flavor = "multi_thread")]
async fn new_cursor_instance_has_approval_option_on_first_providers_call() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager(tmp.path(), Arc::new(FakeAgent::default()));
    let _down = ShutDown(&mgr);
    // Saved through the API: base_provider_id and providers() see it immediately without reload_providers().
    mgr.save_custom_agent(instance_of("cursor-work", "cursor")).unwrap();
    assert_eq!(mgr.base_provider_id("cursor-work"), "cursor");
    // Hand-written on disk: providers() updates its cache before mapping per-provider options.
    std::fs::write(tmp.path().join("agents/cursor-disk.toml"), "base = \"cursor\"\nname = \"Cursor Disk\"\n").unwrap();
    let list = mgr.providers();
    for id in ["cursor-work", "cursor-disk"] {
        let info = list.iter().find(|p| p.id == id).unwrap_or_else(|| panic!("{id}"));
        assert!(info.config.iter().any(|o| o.id == config::CURSOR_APPROVAL), "{id}: {:?}", info.config);
    }
}

/// An instance of Cursor offers Cursor's client-side approval option, and a scheduled turn
/// clamps it as it clamps Cursor's own.
#[tokio::test(flavor = "multi_thread")]
async fn instances_take_the_approval_options_and_automation_clamp_of_their_base() {
    for provider in ["cursor", "cursor-work"] {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = manager(tmp.path(), Arc::new(FakeAgent::default()));
        let _down = ShutDown(&mgr);
        mgr.save_custom_agent(instance_of("cursor-work", "cursor")).unwrap();
        mgr.reload_providers();
        let task = mgr
            .create(NewAgentTask {
                prompt: text("again"),
                provider: provider.into(),
                config: vec![AgentConfigChoice { id: config::CURSOR_APPROVAL.into(), value: "bypass".into() }],
                ..Default::default()
            })
            .await
            .unwrap();
        wait_for(&mgr, &task.id, AgentStatus::Ready).await;
        let approval = || {
            let snapshot = mgr.task_snapshot(&task.id).unwrap();
            snapshot.config.iter().find(|o| o.id == config::CURSOR_APPROVAL).and_then(|o| o.current.clone())
        };
        assert_eq!(approval().as_deref(), Some("bypass"), "{provider}");
        let meta = ScheduledTurnMeta {
            permissions: Some(automation::AutomationPermissionMode::Default),
            ..Default::default()
        };
        mgr.prompt_scheduled(&task.id, text("again"), meta).await.unwrap();
        wait_for(&mgr, &task.id, AgentStatus::Ready).await;
        assert_eq!(approval().as_deref(), Some("ask"), "{provider}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn bypass_approvals_keeps_both_question_dialects_pending_but_allows_permissions() {
    for prompt in ["ask", "qwen ask"] {
        for bypass_at_start in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let mgr = manager(tmp.path(), Arc::new(FakeAgent::default()));
            // Cursor's client-side approval policy applies independently of the question dialect.
            let task = mgr
                .create(NewAgentTask {
                    instructions: None,
                    project_root: None,
                    prompt: text(prompt),
                    provider: "cursor".into(),
                    config: if bypass_at_start {
                        vec![AgentConfigChoice { id: config::CURSOR_APPROVAL.into(), value: "bypass".into() }]
                    } else {
                        vec![]
                    },
                    isolation: Isolation::Local,
                    base: None,
                    ..Default::default()
                })
                .await
                .unwrap();
            wait_for(&mgr, &task.id, AgentStatus::NeedsInput).await;
            let id = mgr
                .entries(&task.id, None)
                .unwrap()
                .iter()
                .find_map(|entry| match entry {
                    AgentEntry::Permission { id, questions, chosen: None, .. } if questions.len() == 2 => Some(*id),
                    _ => None,
                })
                .unwrap();
            mgr.set_config(&task.id, config::CURSOR_APPROVAL, "bypass".into()).await.unwrap();
            assert!(mgr.task(&task.id).unwrap().permissions.lock().contains_key(&id), "{prompt}, {bypass_at_start}");
            assert_eq!(mgr.task(&task.id).unwrap().state.lock().task.status, AgentStatus::NeedsInput);
            let reply = if prompt == "ask" {
                json!({"Which layout?": ["Grid"], "Which checks?": ["Disk"]})
            } else {
                json!({"Which database?": ["Postgres"], "Which caches?": ["Memory"]})
            };
            mgr.respond(&task.id, id, Some(reply.to_string())).unwrap();
            wait_for(&mgr, &task.id, AgentStatus::Ready).await;

            mgr.prompt(&task.id, text("Fix"), false).await.unwrap();
            wait_for(&mgr, &task.id, AgentStatus::Ready).await;
            let entries = mgr.entries(&task.id, None).unwrap();
            assert!(
                entries.iter().any(|entry| matches!(entry,
                    AgentEntry::Permission { questions, chosen: Some(name), .. }
                    if questions.is_empty() && name == "Allow")),
                "{entries:?}"
            );
            assert!(entries.iter().any(|entry| matches!(entry, AgentEntry::Agent { text } if text == "chose yes")));
            mgr.shutdown();
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_form_is_answered_declined_or_cancelled_even_when_approvals_are_bypassed() {
    let accept = json!({"strategy": ["bold"], "tests": ["true"]}).to_string();
    for (reply, said, chosen) in [
        (
            Some(accept.as_str()),
            r#"form {"action":"accept","content":{"strategy":"bold","tests":true}}"#,
            "Strategy: Aggressive; Run tests: yes",
        ),
        (Some("decline"), r#"form {"action":"decline"}"#, "Decline"),
        (None, r#"form {"action":"cancel"}"#, "Cancelled"),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = manager(tmp.path(), Arc::new(FakeAgent::default()));
        let task = mgr
            .create(NewAgentTask {
                project_root: None,
                prompt: text("form"),
                provider: "cursor".into(),
                config: vec![AgentConfigChoice { id: config::CURSOR_APPROVAL.into(), value: "bypass".into() }],
                isolation: Isolation::Local,
                base: None,
                ..Default::default()
            })
            .await
            .unwrap();
        wait_for(&mgr, &task.id, AgentStatus::NeedsInput).await;
        let (id, form) = mgr
            .entries(&task.id, None)
            .unwrap()
            .into_iter()
            .find_map(|entry| match entry {
                AgentEntry::Permission { id, title, form: Some(form), chosen: None, .. }
                    if title == "How should I refactor?" =>
                {
                    Some((id, form))
                }
                _ => None,
            })
            .unwrap();
        assert_eq!(form.fields.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["strategy", "tests"]);
        mgr.respond(&task.id, id, reply.map(str::to_owned)).unwrap();
        wait_for(&mgr, &task.id, AgentStatus::Ready).await;
        let entries = mgr.entries(&task.id, None).unwrap();
        assert!(entries.iter().any(|e| matches!(e, AgentEntry::Agent { text } if text == said)), "{entries:?}");
        assert!(
            entries.iter().any(|e| matches!(e, AgentEntry::Permission { chosen: Some(c), .. } if c == chosen)),
            "{entries:?}"
        );
        mgr.shutdown();
    }
}

/// claude-agent-acp asks `AskUserQuestion` as a form: it is shown as the question card, one
/// question at a time, and the card's answers fill the form (#7359).
#[tokio::test(flavor = "multi_thread")]
async fn a_question_tool_form_is_asked_as_questions() {
    let answers = json!({"question_0": ["Grid", "with thumbnails"], "question_1": ["Disk", "GPU"]}).to_string();
    for (reply, said) in [
        (
            answers.as_str(),
            r#"form {"action":"accept","content":{"question_0":"Grid","question_0_custom":"with thumbnails","question_1":["Disk","GPU"]}}"#,
        ),
        ("reject", r#"form {"action":"decline"}"#),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = manager(tmp.path(), Arc::new(FakeAgent::default()));
        let task = mgr
            .create(NewAgentTask {
                project_root: None,
                prompt: text("question form"),
                provider: "cursor".into(),
                isolation: Isolation::Local,
                base: None,
                ..Default::default()
            })
            .await
            .unwrap();
        wait_for(&mgr, &task.id, AgentStatus::NeedsInput).await;
        let (id, questions) = mgr
            .entries(&task.id, None)
            .unwrap()
            .into_iter()
            .find_map(|entry| match entry {
                AgentEntry::Permission { id, questions, form: None, chosen: None, .. } if !questions.is_empty() => {
                    Some((id, questions))
                }
                _ => None,
            })
            .unwrap();
        let asked: Vec<_> =
            questions.iter().map(|q| (q.answer_key.as_deref(), q.question.as_str(), q.multi_select)).collect();
        assert_eq!(asked, [(Some("question_0"), "Which layout?", false), (Some("question_1"), "Which checks?", true)]);
        mgr.respond(&task.id, id, Some(reply.to_owned())).unwrap();
        wait_for(&mgr, &task.id, AgentStatus::Ready).await;
        let entries = mgr.entries(&task.id, None).unwrap();
        assert!(entries.iter().any(|e| matches!(e, AgentEntry::Agent { text } if text == said)), "{entries:?}");
        mgr.shutdown();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn cursor_approval_choice_applies_before_first_prompt() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager(tmp.path(), Arc::new(FakeAgent::default()));
    let task = mgr
        .create(NewAgentTask {
            instructions: None,
            project_root: None,
            prompt: text("Fix"),
            provider: "cursor".into(),
            config: vec![AgentConfigChoice { id: config::CURSOR_APPROVAL.into(), value: "bypass".into() }],
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    mgr.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_access_mode_approves_tool_requests() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    *agent.extra_options.lock() = vec![json!({
        "id": "mode", "category": "mode", "type": "select", "currentValue": "ask",
        "options": [{"value": "ask", "name": "Ask"}, {"value": "full-access", "name": "Full Access"}]
    })];
    let mgr = manager(tmp.path(), agent.clone());
    let task = mgr
        .create(NewAgentTask {
            instructions: None,
            project_root: None,
            prompt: text("Fix"),
            provider: "claude".into(),
            config: vec![AgentConfigChoice { id: "mode".into(), value: "full-access".into() }],
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    assert!(agent.calls.lock().iter().any(|c| c.ends_with("\"full-access\"")));
    assert!(
        mgr.entries(&task.id, None)
            .unwrap()
            .iter()
            .any(|entry| matches!(entry, AgentEntry::Permission { chosen: Some(name), .. } if name == "Allow"))
    );

    // Choosing Full Access while the request is already waiting also approves it.
    let waiting = mgr
        .create(NewAgentTask {
            instructions: None,
            project_root: None,
            prompt: text("Fix"),
            provider: "claude".into(),
            config: Vec::new(),
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &waiting.id, AgentStatus::NeedsInput).await;
    mgr.set_config(&waiting.id, "mode", "full-access".into()).await.unwrap();
    wait_for(&mgr, &waiting.id, AgentStatus::Ready).await;
    assert!(
        mgr.entries(&waiting.id, None)
            .unwrap()
            .iter()
            .any(|entry| matches!(entry, AgentEntry::Permission { chosen: Some(name), .. } if name == "Allow"))
    );
    mgr.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_late_full_access_option_approves_a_pending_request() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent { hold_late_mode: true, ..Default::default() });
    let mgr = manager(tmp.path(), agent.clone());
    let task = mgr
        .create(NewAgentTask {
            instructions: None,
            project_root: None,
            prompt: text("late full access"),
            provider: "claude".into(),
            config: vec![AgentConfigChoice { id: "mode".into(), value: "full-access".into() }],
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let task = mgr.task(&task.id).unwrap();
        let (status, busy) = {
            let s = task.state.lock();
            (s.task.status, s.busy)
        };
        if status == AgentStatus::Ready && !busy {
            break;
        }
        if std::time::Instant::now() > deadline {
            let _ = mgr.cancel(&task.id, None);
            mgr.shutdown();
            panic!("late Full Access did not approve the pending request");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(agent.calls.lock().iter().any(|c| c.ends_with("\"full-access\"")));
    assert!(
        mgr.entries(&task.id, None)
            .unwrap()
            .iter()
            .any(|entry| matches!(entry, AgentEntry::Permission { chosen: Some(name), .. } if name == "Allow"))
    );
    mgr.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_allow_all_permissions_option_approves_tool_requests() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    *agent.extra_options.lock() = vec![json!({
        "id": "allow_all", "name": "Allow All", "category": "permissions", "type": "select", "currentValue": "off",
        "options": [{"value": "off", "name": "Ask"}, {"value": "on", "name": "Full Access"}]
    })];
    let mgr = manager(tmp.path(), agent.clone());
    let task = mgr
        .create(NewAgentTask {
            instructions: None,
            project_root: None,
            prompt: text("Fix"),
            provider: "claude".into(),
            config: vec![AgentConfigChoice { id: "allow_all".into(), value: "on".into() }],
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    assert!(agent.calls.lock().iter().any(|c| c.ends_with("\"on\"")));
    assert!(
        mgr.entries(&task.id, None)
            .unwrap()
            .iter()
            .any(|entry| matches!(entry, AgentEntry::Permission { chosen: Some(name), .. } if name == "Allow"))
    );
    mgr.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn archived_tasks_can_be_restored_and_continue_their_session() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent.clone());
    let task = mgr
        .create(NewAgentTask {
            instructions: None,
            project_root: None,
            prompt: text("again"),
            provider: "claude".into(),
            config: vec![],
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    let entries = mgr.entries(&task.id, None).unwrap();
    mgr.archive(&task.id).unwrap();
    assert!(mgr.prompt(&task.id, text("again"), false).await.is_err());
    mgr.unarchive(&task.id).unwrap();
    assert_eq!(mgr.task(&task.id).unwrap().state.lock().task.status, AgentStatus::Ready);
    assert!(mgr.task(&task.id).unwrap().live.lock().is_none());
    assert_eq!(mgr.entries(&task.id, None).unwrap().len(), entries.len());
    drop(mgr);
    let mgr = manager(tmp.path(), agent.clone());
    assert_eq!(mgr.task(&task.id).unwrap().state.lock().task.status, AgentStatus::Ready);
    mgr.prompt(&task.id, text("again"), false).await.unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    assert!(agent.calls.lock().iter().any(|call| call == "session/load"));
    assert_eq!(mgr.entries(&task.id, None).unwrap().len(), entries.len() + 2);
    mgr.unarchive(&task.id).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn task_project_root_controls_local_and_worktree_repositories() {
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    let member = root.join("project-b");
    std::fs::create_dir(&member).unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(&member)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    git(&["init", "-q", "-b", "member-main"]);
    git(&["config", "core.autocrlf", "false"]);
    std::fs::write(member.join("file.txt"), "original\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "initial"]);
    let mgr = manager(&root, Arc::new(FakeAgent::default()));
    for isolation in [Isolation::Local, Isolation::Worktree] {
        let task = mgr
            .create(NewAgentTask {
                instructions: None,
                project_root: Some(IpcPath(member.clone())),
                prompt: text("member task"),
                provider: "claude".into(),
                config: vec![],
                isolation,
                base: None,
                ..Default::default()
            })
            .await
            .unwrap();
        wait_for(&mgr, &task.id, AgentStatus::NeedsInput).await;
        let permission = mgr
            .entries(&task.id, None)
            .unwrap()
            .iter()
            .find_map(|e| match e {
                AgentEntry::Permission { id, .. } => Some(*id),
                _ => None,
            })
            .unwrap();
        mgr.respond(&task.id, permission, Some("yes".into())).unwrap();
        wait_for(&mgr, &task.id, AgentStatus::Ready).await;
        count_every_change(&mgr, &task.id);
        assert_eq!(task.project_root, Some(IpcPath(member.clone())));
        assert_eq!(task.base.as_deref(), Some("member-main"));
        if isolation == Isolation::Local {
            assert_eq!(task.cwd.0, member);
        } else {
            assert_ne!(task.cwd.0, member);
            assert_eq!(std::fs::read_to_string(task.cwd.0.join("file.txt")).unwrap(), "original\n");
        }
        std::fs::write(task.cwd.0.join("file.txt"), "changed\n").unwrap();
        let changes = mgr.changes(&task.id).await.unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].path.0, task.cwd.0.join("file.txt"));
        assert_eq!(
            mgr.base_text(&task.id, changes[0].path.0.clone(), AgentChangesView::SinceStart).await.unwrap().as_deref(),
            Some("original\n")
        );
        let saved = mgr.shared.sessions.list().unwrap().into_iter().find(|row| row.id == task.id).unwrap();
        assert!(saved.metadata["task"].get("projectRoot").is_some());
        let mut old = serde_json::to_value(&task).unwrap();
        old.as_object_mut().unwrap().remove("projectRoot");
        assert!(serde_json::from_value::<AgentTask>(old).unwrap().project_root.is_none());
        mgr.delete(&task.id, true, false).await.unwrap();
        if isolation == Isolation::Worktree {
            assert!(!task.cwd.0.exists());
        }
        std::fs::write(member.join("file.txt"), "original\n").unwrap();
    }
    assert_eq!(git(&["worktree", "list", "--porcelain"]).matches("worktree ").count(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn reload_providers_updates_registry_install_clears_stale_probes_and_notifies_subscribers() {
    let tmp = tempfile::tempdir().unwrap();
    let agents_dir = tmp.path().join("agents");
    std::fs::create_dir_all(&agents_dir).unwrap();
    let fake_bin = tmp.path().join(if cfg!(windows) { "copilot.cmd" } else { "copilot" });
    std::fs::write(&fake_bin, "").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let agent = Arc::new(FakeAgent::default());
    let connector: Connector = {
        let agent = agent.clone();
        Arc::new(move |_spec, _cwd, client, _stderr| {
            let (a, b) = duplex(1 << 20);
            let (ar, aw) = tokio::io::split(a);
            let (br, bw) = tokio::io::split(b);
            let server = Peer::connect_framed(br, bw, agent.clone(), Framing::Lines);
            agent.servers.lock().push(server);
            Ok(Peer::connect_framed(ar, aw, client, Framing::Lines))
        })
    };
    let mgr = AgentManager::with_connector(
        AgentPaths {
            project_root: tmp.path().to_path_buf(),
            store_dir: tmp.path().join("store"),
            worktrees_dir: tmp.path().join("worktrees"),
            models_file: tmp.path().join("models.json"),
            cli_dir: tmp.path().join("agent-cli"),
            custom_agents_dir: Some(agents_dir.clone()),
            home_dir: None,
            env_secrets: None,
            catalogs: Arc::default(),
        },
        tokio::runtime::Handle::current(),
        connector,
    );

    // Seed a stale failed probe for copilot before installing its custom TOML.
    mgr.shared.probes.lock().insert(
        "copilot".into(),
        AgentProbe {
            provider: "copilot".into(),
            name: None,
            version: None,
            protocol: "ACP".into(),
            capabilities: AgentCapabilities::default(),
            auth_methods: Vec::new(),
            error: Some("copilot --acp was not found on PATH.".into()),
        },
    );

    let events = Arc::new(Mutex::new(Vec::new()));
    let events_sink = events.clone();
    mgr.subscribe(Arc::new(move |ev| events_sink.lock().push(ev)));

    let toml = format!(
        "name = \"GitHub Copilot\"\ncommand = {:?}\nargs = [\"--acp\", \"--stdio\"]\n",
        fake_bin.to_string_lossy()
    );
    std::fs::write(agents_dir.join("copilot.toml"), toml).unwrap();

    mgr.reload_providers();

    assert!(events.lock().iter().any(|ev| matches!(ev, AgentEvent::Providers)));
    assert!(!mgr.shared.probes.lock().contains_key("copilot"));

    let copilot = mgr.providers().into_iter().find(|p| p.id == "copilot").unwrap();
    assert!(copilot.installed);
    assert!(copilot.command.contains(&*fake_bin.to_string_lossy()));

    let probe = mgr.probe("copilot", false).await.unwrap();
    assert!(probe.error.is_none());
}

/// A probe that fails is not remembered, so the next new-task page tries the agent again
/// instead of showing the same startup failure until the IDE restarts.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_probe_is_retried_instead_of_remembered() {
    let tmp = tempfile::tempdir().unwrap();
    let calls = Arc::new(Mutex::new(0usize));
    let connector: Connector = {
        let calls = calls.clone();
        Arc::new(move |_spec, _cwd, _client, _stderr| {
            *calls.lock() += 1;
            Err(std::io::Error::from(std::io::ErrorKind::NotFound))
        })
    };
    let mgr = AgentManager::with_connector(
        AgentPaths {
            project_root: tmp.path().to_path_buf(),
            store_dir: tmp.path().join("store"),
            worktrees_dir: tmp.path().join("worktrees"),
            models_file: tmp.path().join("models.json"),
            cli_dir: tmp.path().join("agent-cli"),
            custom_agents_dir: None,
            home_dir: None,
            env_secrets: None,
            catalogs: Arc::default(),
        },
        tokio::runtime::Handle::current(),
        connector,
    );

    assert!(mgr.probe("claude", false).await.unwrap().error.is_some());
    assert!(mgr.probe("claude", false).await.unwrap().error.is_some());
    assert_eq!(*calls.lock(), 2, "the second call must start the agent again");
    assert!(!mgr.shared.probes.lock().contains_key("claude"));
}

/// A provider that dies during `initialize` says why over several stderr lines (mise's shim prints
/// three, the useful one first): the new-task page shows them all, with the command that ran.
#[tokio::test(flavor = "multi_thread")]
async fn a_probe_failure_shows_the_whole_stderr_tail_and_the_command() {
    let tmp = tempfile::tempdir().unwrap();
    let connector: Connector = Arc::new(|_spec, _cwd, client, on_stderr| {
        on_stderr("mise-shim: failed to execute mise: program not found".into());
        on_stderr("Ensure `mise` is installed and available on your PATH.".into());
        on_stderr("See https://mise.jdx.dev for installation instructions.".into());
        // The process exits without answering `initialize`.
        let (ours, theirs) = duplex(1 << 20);
        drop(theirs);
        let (r, w) = tokio::io::split(ours);
        Ok(Peer::connect_framed(r, w, client, Framing::Lines))
    });
    let mgr = AgentManager::with_connector(
        AgentPaths {
            project_root: tmp.path().to_path_buf(),
            store_dir: tmp.path().join("store"),
            worktrees_dir: tmp.path().join("worktrees"),
            models_file: tmp.path().join("models.json"),
            cli_dir: tmp.path().join("agent-cli"),
            custom_agents_dir: None,
            home_dir: None,
            env_secrets: None,
            catalogs: Arc::default(),
        },
        tokio::runtime::Handle::current(),
        connector,
    );

    let error = mgr.probe("claude", false).await.unwrap().error.expect("the probe reports why it failed");
    assert!(error.contains("program not found"), "the line naming the failure: {error}");
    assert!(error.contains("available on your PATH"), "the hint after it: {error}");
    assert!(error.contains("mise.jdx.dev"), "and the last one: {error}");
    assert!(error.contains("claude"), "the command that ran: {error}");
    assert!(error.lines().count() >= 3, "each line on its own: {error}");
}

#[tokio::test(flavor = "multi_thread")]
async fn idle_agents_stop_and_resume_their_session_on_the_next_message() {
    let new = || NewAgentTask {
        instructions: None,
        project_root: None,
        prompt: text("again"),
        provider: "claude".into(),
        config: Vec::new(),
        isolation: Isolation::Local,
        base: None,
        ..Default::default()
    };
    let live =
        |mgr: &AgentManager, id: &str| mgr.task(id).unwrap().live.lock().as_ref().is_some_and(|l| !l.peer.is_closed());

    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent.clone());
    mgr.set_idle_release(Duration::from_millis(200));
    let task = mgr.create(new()).await.unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    assert!(live(&mgr, &task.id));
    // The process is stopped once the task stays idle…
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(!live(&mgr, &task.id));
    assert!(agent.servers.lock()[0].is_closed(), "its connection is closed");
    assert_eq!(mgr.task(&task.id).unwrap().state.lock().task.status, AgentStatus::Ready, "not an error");
    // …and the next message starts it again on the same session.
    mgr.prompt(&task.id, text("again"), false).await.unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    assert!(agent.calls.lock().contains(&"session/load".to_owned()));
    assert_eq!(
        mgr.entries(&task.id, None).unwrap().iter().filter(|e| matches!(e, AgentEntry::Agent { .. })).count(),
        2
    );

    // A new turn before the delay ran out keeps the agent.
    mgr.prompt(&task.id, text("again"), false).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    assert!(live(&mgr, &task.id));
    mgr.shutdown();

    // Undoing turns or copying the conversation starts a stopped agent: it stops again too.
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent.clone());
    mgr.set_idle_release(Duration::from_millis(200));
    let task = mgr.create(new()).await.unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    mgr.prompt(&task.id, text("again"), false).await.unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(!live(&mgr, &task.id));
    mgr.rollback(&task.id, 1, false).await.unwrap();
    assert!(live(&mgr, &task.id));
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(!live(&mgr, &task.id), "an agent started to undo turns stops too");
    mgr.fork(&task.id, None).await.unwrap();
    assert!(live(&mgr, &task.id));
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(!live(&mgr, &task.id), "an agent started to copy the conversation stops too");
    mgr.shutdown();

    // An agent that can't reload its session keeps running: stopping it would lose the conversation.
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent { no_load: true, ..FakeAgent::default() });
    let mgr = manager(tmp.path(), agent.clone());
    mgr.set_idle_release(Duration::from_millis(200));
    let task = mgr.create(new()).await.unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(live(&mgr, &task.id));
    mgr.shutdown();
}

/// A turn's background tasks outlive it: an idle agent stops only once its last one is
/// done, and the usual delay runs from that report.
#[tokio::test(flavor = "multi_thread")]
async fn an_idle_agent_waits_for_its_background_tasks_before_it_stops() {
    let live =
        |mgr: &AgentManager, id: &str| mgr.task(id).unwrap().live.lock().as_ref().is_some_and(|l| !l.peer.is_closed());
    let new = || NewAgentTask {
        instructions: None,
        project_root: None,
        prompt: text("background"),
        provider: "claude".into(),
        config: Vec::new(),
        isolation: Isolation::Local,
        base: None,
        ..Default::default()
    };

    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent.clone());
    mgr.set_idle_release(Duration::from_millis(200));
    let task = mgr.create(new()).await.unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    // The task runs long past the idle delay: the agent stays up for it.
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(live(&mgr, &task.id));
    // It is done: the delay starts over from this report, then the agent stops.
    agent.update("s1", json!({"sessionUpdate": BACKGROUND_TASKS_UPDATE, "tasks": []}));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(live(&mgr, &task.id), "the delay runs from when the last task is done");
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(!live(&mgr, &task.id));
    assert_eq!(mgr.task(&task.id).unwrap().state.lock().task.status, AgentStatus::Ready, "not an error");
    mgr.shutdown();
}

/// The agent can wake itself after its turn to report a background task: that is a turn
/// too, so the composer shows it running and messages sent meanwhile queue. Its own idle
/// report ends it.
#[tokio::test(flavor = "multi_thread")]
async fn a_background_wake_is_running_until_the_agent_reports_idle() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent.clone());
    let task = mgr
        .create(NewAgentTask {
            project_root: None,
            prompt: text("background"),
            provider: "claude".into(),
            config: Vec::new(),
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    let task_state = || {
        let task = mgr.task(&task.id).unwrap();
        let s = task.state.lock();
        (s.task.status, s.busy)
    };

    agent.update("s1", json!({"sessionUpdate": SESSION_STATE_UPDATE, "state": "running"}));
    tokio::time::timeout(Duration::from_secs(5), async {
        while task_state() != (AgentStatus::Running, true) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    // The agent is busy, so a message sent now is queued rather than racing the stream.
    mgr.prompt(&task.id, text("again"), false).await.unwrap();
    assert_eq!(mgr.task(&task.id).unwrap().state.lock().task.queue.len(), 1);

    agent.update("s1", json!({"sessionUpdate": SESSION_STATE_UPDATE, "state": "idle"}));
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    assert!(agent.prompts.lock().iter().any(|prompt| prompt.to_string().contains("again")));
    mgr.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_a_background_wake_returns_to_ready_without_new_output() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent.clone());
    let task = mgr
        .create(NewAgentTask {
            project_root: None,
            prompt: text("background"),
            provider: "claude".into(),
            config: Vec::new(),
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    agent.update("s1", json!({"sessionUpdate": SESSION_STATE_UPDATE, "state": "running"}));
    tokio::time::timeout(Duration::from_secs(5), async {
        while !mgr.task(&task.id).unwrap().state.lock().busy {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    mgr.cancel(&task.id, None).unwrap();
    agent.update("s1", json!({"sessionUpdate": SESSION_STATE_UPDATE, "state": "idle"}));
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    let s = mgr.task(&task.id).unwrap();
    let s = s.state.lock();
    assert!(!s.busy);
    assert!(!s.task.unread, "a stopped autonomous turn is not new output");
    drop(s);
    mgr.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_task_shows_what_runs_in_the_background() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent.clone());
    let task = mgr
        .create(NewAgentTask {
            instructions: None,
            project_root: None,
            prompt: text("background"),
            provider: "claude".into(),
            config: Vec::new(),
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    let shown = || mgr.task(&task.id).unwrap().state.lock().task.background.clone();
    let first = shown();
    assert_eq!(first.len(), 1);
    assert_eq!(
        (first[0].id.as_str(), first[0].kind.as_str(), first[0].description.as_str()),
        ("bsh1", "local_bash", "sleep 900")
    );

    agent.update(
        "s1",
        json!({"sessionUpdate": BACKGROUND_TASKS_UPDATE, "tasks": [
            {"task_id": "bsh1", "task_type": "local_bash", "description": "sleep 900"},
            {"task_id": "mon1", "task_type": "monitor", "description": "Watch the deploy"},
        ]}),
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        while shown().len() < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(shown()[0].started_ms, first[0].started_ms, "a task keeps when it was first seen");

    agent.update("s1", json!({"sessionUpdate": BACKGROUND_TASKS_UPDATE, "tasks": []}));
    tokio::time::timeout(Duration::from_secs(5), async {
        while !shown().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    mgr.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_background_task_is_stopped_on_its_own() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent.clone());
    let task = mgr
        .create(NewAgentTask {
            instructions: None,
            project_root: None,
            prompt: text("again"),
            provider: "claude".into(),
            config: Vec::new(),
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    mgr.stop_background(&task.id, "b1").await.unwrap();
    assert!(agent.calls.lock().contains(&"_thoughtworks/stop_task \"b1\"".to_owned()));
    mgr.shutdown();
}

/// Deleting a task whose agent still runs in the worktree removes both and leaves no
/// process behind, whether it is waiting for permission or idle without session/load.
#[tokio::test(flavor = "multi_thread")]
async fn deleting_a_task_waits_for_its_agent_to_exit_before_removing_the_worktree() {
    for no_load in [false, true] {
        delete_running_agent(no_load).await;
    }
}

#[tokio::test]
async fn deleting_rejects_invalid_task_ids() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager(tmp.path(), Arc::default());
    let id = uuid::Uuid::new_v4();
    let absolute = tmp.path().join(id.simple().to_string());
    for invalid in [format!("../{}", id.simple()), absolute.display().to_string(), id.to_string(), String::new()] {
        assert!(mgr.delete(&invalid, false, false).await.is_err(), "accepted invalid task id {invalid:?}");
    }
    mgr.shutdown();
}

/// A store file `restore` could not read is skipped, so the id stays in the views with no task
/// behind it: deleting it is the only way out, and it must clear the record and tell the views.
#[tokio::test]
async fn deleting_a_task_the_store_skipped_clears_its_record_and_notifies() {
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().join("store");
    std::fs::create_dir_all(&store).unwrap();
    let id = "b3e27d53bf4546ccb81f8609ceeb9456";
    let file = store.join(format!("{id}.json"));
    std::fs::write(&file, b"{\"task\": {\"id\": ").unwrap();
    let turn = store.join(format!("{id}.turn"));
    std::fs::create_dir(&turn).unwrap();
    let farm = skills::farm_dir(&store, id);
    std::fs::create_dir_all(&farm).unwrap();
    let mgr = manager(tmp.path(), Arc::default());
    assert!(mgr.entries(id, None).is_err(), "the unreadable file leaves no task holding the id");

    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = {
        let events = events.clone();
        Arc::new(move |event| events.lock().push(event))
    };
    mgr.subscribe_as("main", sink);

    mgr.delete(id, false, false).await.unwrap();
    assert!(!file.exists(), "the record of the task that cannot be loaded is gone");
    assert!(!turn.exists());
    assert!(!farm.exists());
    assert!(
        events.lock().iter().any(|e| matches!(e, AgentEvent::Removed { id: removed } if removed == id)),
        "the views are told, or the conversation stays in the dock"
    );

    // Still a no-op: the docked conversation may ask twice.
    mgr.delete(id, false, false).await.unwrap();
    mgr.shutdown();
}

#[cfg(unix)]
#[tokio::test]
async fn deleting_a_skipped_task_leaves_files_outside_the_store() {
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().join("store");
    std::fs::create_dir(&store).unwrap();
    let id = uuid::Uuid::new_v4().simple().to_string();
    let other_store = tmp.path().join("store-backup");
    let other_farm = other_store.join(&id);
    std::fs::create_dir_all(&other_farm).unwrap();
    std::os::unix::fs::symlink(&other_store, store.join("session-skills")).unwrap();

    let mgr = manager(tmp.path(), Arc::default());
    mgr.delete(&id, false, false).await.unwrap();
    assert!(other_farm.is_dir());
    mgr.shutdown();
}

async fn delete_running_agent(no_load: bool) {
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(&root)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "core.autocrlf", "false"]);
    std::fs::write(root.join("file.txt"), "original\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "initial"]);

    let agent = Arc::new(FakeAgent { no_load, ..FakeAgent::default() });
    let pids: Arc<Mutex<Vec<u32>>> = Arc::default();
    let (fake, started) = (agent.clone(), pids.clone());
    // The fake agent, served on behalf of a real process that exits only when killed.
    let connector: Connector = Arc::new(move |_spec, cwd, client, _stderr| {
        #[cfg(unix)]
        let mut cmd = {
            let mut cmd = tokio::process::Command::new("sleep");
            cmd.arg("30");
            cmd
        };
        #[cfg(windows)]
        let mut cmd = {
            let mut cmd = tokio::process::Command::new("cmd");
            cmd.args(["/D", "/C", "echo ready>agent-ready & ping -n 30 127.0.0.1 >nul"]);
            cmd
        };
        ide_core::process::prepare(cmd.as_std_mut());
        ide_core::process::own_group(cmd.as_std_mut());
        cmd.current_dir(cwd).kill_on_drop(true);
        let child = cmd.spawn()?;
        started.lock().push(child.id().unwrap());
        let (a, b) = duplex(1 << 20);
        let (ar, aw) = tokio::io::split(a);
        let (br, bw) = tokio::io::split(b);
        // `connect_with_child` frames with Content-Length.
        fake.servers.lock().push(Peer::connect(br, bw, fake.clone()));
        Ok(Peer::connect_with_child(ar, aw, client, child))
    });
    let mgr = AgentManager::with_connector(
        AgentPaths {
            project_root: root.clone(),
            store_dir: root.join("store"),
            worktrees_dir: root.join("worktrees"),
            models_file: root.join("models.json"),
            cli_dir: root.join("agent-cli"),
            custom_agents_dir: None,
            home_dir: None,
            env_secrets: None,
            catalogs: Arc::default(),
        },
        tokio::runtime::Handle::current(),
        connector,
    );
    let task = mgr
        .create(NewAgentTask {
            instructions: None,
            project_root: None,
            prompt: text(if no_load { "again" } else { "Fix the lexer" }),
            provider: "claude".into(),
            config: vec![],
            isolation: Isolation::Worktree,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, if no_load { AgentStatus::Ready } else { AgentStatus::NeedsInput }).await;
    let pid = *pids.lock().last().expect("the agent was started");

    #[cfg(windows)]
    {
        tokio::time::timeout(Duration::from_secs(5), async {
            while !task.cwd.0.join("agent-ready").exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            std::fs::rename(&task.cwd.0, task.cwd.0.with_extension("moved")).unwrap_err().raw_os_error(),
            Some(32),
            "the running agent really locks its worktree"
        );
    }

    mgr.delete(&task.id, true, false).await.unwrap();
    assert!(!task.cwd.0.exists());
    // Killed and reaped: not even a zombie is left.
    #[cfg(unix)]
    let alive = std::process::Command::new("kill").args(["-0", &pid.to_string()]).status().unwrap().success();
    #[cfg(windows)]
    let alive = {
        let mut cmd = std::process::Command::new("tasklist");
        ide_core::process::prepare(&mut cmd).args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"]);
        String::from_utf8_lossy(&cmd.output().unwrap().stdout).contains(&format!("\"{pid}\""))
    };
    assert!(!alive, "the agent (pid {pid}) is still running");
}

#[test]
fn mcp_servers_follow_server_state_and_agent_capabilities() {
    let root = std::path::Path::new("/project");
    let exe = std::path::Path::new("/app/thoughtworks");
    assert!(super::stdio_mcp_servers(None, true, root, None).is_empty());
    assert!(super::stdio_mcp_servers(Some(exe), false, root, None).is_empty());
    let servers = super::stdio_mcp_servers(Some(exe), true, root, None);
    assert_eq!(
        servers,
        vec![json!({"name":"ThoughtWorks","command":"/app/thoughtworks",
        "args":["--mcp-stdio","--project","/project"],"env":[]})]
    );
    let nonce_servers = super::stdio_mcp_servers(Some(exe), true, root, Some("nonce_secret_abc"));
    assert_eq!(
        nonce_servers,
        vec![json!({"name":"ThoughtWorks","command":"/app/thoughtworks",
        "args":["--mcp-stdio","--project","/project"],
        "env":[{"name": ide_mcp::SESSION_NONCE_ENV, "value":"nonce_secret_abc"}]})]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn provider_reload_does_not_start_acp_discovery() {
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tempfile::tempdir().unwrap().path(), agent.clone());
    mgr.reload_providers();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(agent.calls.lock().is_empty(), "reload must not spawn cursor-agent");
}

#[tokio::test(flavor = "multi_thread")]
async fn composer_commands_discover_cursor_effort_and_fast() {
    let agent = Arc::new(FakeAgent {
        extra_options: Mutex::new(vec![
            json!({"id": "effort", "type": "select", "currentValue": "medium",
                "options": [{"value": "low"}, {"value": "medium"}, {"value": "high"}]}),
            json!({"id": "fast", "type": "select", "currentValue": "false",
                "options": [{"value": "false", "name": "Off"}, {"value": "true", "name": "On"}]}),
        ]),
        ..Default::default()
    });
    let mgr = manager(tempfile::tempdir().unwrap().path(), agent.clone());
    mgr.commands("cursor", None).await.unwrap();
    let calls = agent.calls.lock();
    assert!(calls.iter().any(|m| m.as_str() == "session/new"));
    assert_eq!(calls.iter().filter(|m| m.as_str() == "initialize").count(), 1);
    let cursor = mgr.providers().into_iter().find(|p| p.id == "cursor").unwrap();
    assert!(!cursor.config.iter().any(|o| o.id == "fast"));
    let levels = cursor.thought_levels.values().next().expect("discovered model options");
    assert_eq!(levels.iter().find(|o| o.id == "fast").unwrap().current.as_deref(), Some("false"));
    assert!(levels.iter().any(|o| o.category.as_deref() == Some("thought_level")));
}

#[tokio::test(flavor = "multi_thread")]
async fn config_choice_shows_before_the_agent_answers() {
    let agent = Arc::new(FakeAgent {
        extra_options: Mutex::new(vec![json!({
            "id": "fast", "category": "model_config", "type": "select", "currentValue": "true",
            "options": [{"value": "true", "name": "On"}, {"value": "false", "name": "Off"}]
        })]),
        delay_config: Duration::from_millis(300),
        ..Default::default()
    });
    let mgr = manager(tempfile::tempdir().unwrap().path(), agent.clone());
    let shown: Arc<Mutex<Option<std::time::Instant>>> = Arc::default();
    let mark = shown.clone();
    mgr.subscribe(Arc::new(move |e| {
        if let AgentEvent::Task { task } = e
            && task.config.iter().any(|o| o.id == "fast" && o.current.as_deref() == Some("false"))
            && mark.lock().is_none()
        {
            *mark.lock() = Some(std::time::Instant::now());
        }
    }));
    let task = mgr
        .create(NewAgentTask {
            instructions: None,
            project_root: None,
            prompt: text("again"),
            provider: "claude".into(),
            config: vec![],
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    mgr.set_config(&task.id, "fast", "false".into()).await.unwrap();
    let shown = (*shown.lock()).expect("the switch moved");
    let entered = (*agent.config_entered.lock()).expect("the agent received the change");
    assert!(shown < entered, "the composer updates before the agent answers");
}

#[tokio::test(flavor = "multi_thread")]
async fn discovery_times_out_when_session_new_hangs() {
    let agent = Arc::new(FakeAgent { hold_session_new: AtomicBool::new(true), ..Default::default() });
    let mgr = manager(tempfile::tempdir().unwrap().path(), agent.clone());
    let started = std::time::Instant::now();
    mgr.commands("cursor", None).await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(10), "discovery should time out quickly in tests");
    let cursor = mgr.providers().into_iter().find(|p| p.id == "cursor").unwrap();
    assert!(!cursor.config.iter().any(|o| o.category.as_deref() == Some("model")));
}

#[test]
fn streamed_text_is_sent_as_appends() {
    let mut streamed = Streamed::default();
    let agent = |t: &str| AgentEntry::Agent { text: t.into() };
    let first = entry_event("t", &mut streamed, None, 3, &agent("Hé"));
    assert!(matches!(first, Some(AgentEvent::Entry { index: 3, .. })), "the first sight of a message is whole");
    let next = entry_event("t", &mut streamed, None, 3, &agent("Hé 👋 there"));
    assert!(
        matches!(&next, Some(AgentEvent::Append { subagent: None, index: 3, from: 2, text, .. }) if text == " 👋 there"),
        "{next:?}"
    );
    let sub = entry_event("t", &mut streamed, Some("s".into()), 3, &agent("Hé 👋 there!"));
    assert!(matches!(sub, Some(AgentEvent::Entry { .. })), "each session streams on its own");
    let after = entry_event("t", &mut streamed, None, 3, &agent("Hé 👋 there."));
    assert!(
        matches!(&after, Some(AgentEvent::Append { from: 11, text, .. }) if text == "."),
        "from counts UTF-16 units: {after:?}"
    );
    let replaced = entry_event("t", &mut streamed, None, 3, &agent("Other"));
    assert!(matches!(replaced, Some(AgentEvent::Entry { .. })), "text that doesn't extend the sent text is sent whole");
    let thought = AgentEntry::Thought { text: "hmm…".into(), started_ms: None };
    let thought = entry_event("t", &mut streamed, None, 4, &thought);
    assert!(matches!(thought, Some(AgentEvent::Entry { index: 4, .. })), "a new message starts whole");
    let tool = AgentEntry::Error { message: "x".into() };
    entry_event("t", &mut streamed, None, 4, &tool);
    let again = AgentEntry::Thought { text: "hmm… ok".into(), started_ms: None };
    let again = entry_event("t", &mut streamed, None, 4, &again);
    assert!(matches!(again, Some(AgentEvent::Entry { .. })), "an entry replaced by another kind forgets its text");

    let long = "é".repeat(5000);
    entry_event("t", &mut streamed, None, 5, &agent(&long));
    let on = entry_event("t", &mut streamed, None, 5, &agent(&format!("{long}!")));
    assert!(matches!(&on, Some(AgentEvent::Append { from: 5000, text, .. }) if text == "!"), "{on:?}");
    let rewritten = entry_event("t", &mut streamed, None, 5, &agent(&format!("{}x!??", "é".repeat(4999))));
    assert!(matches!(rewritten, Some(AgentEvent::Entry { .. })), "a rewritten end is sent whole");
    // A text that goes on with its end as sent but an edited start is not an append.
    let kept_end =
        entry_event("t", &mut streamed, None, 5, &agent(&format!("{}{}", "e".repeat(5000), "é".repeat(5000))));
    assert!(matches!(kept_end, Some(AgentEvent::Entry { .. })), "{kept_end:?}");
    let edited_start =
        entry_event("t", &mut streamed, None, 5, &agent(&format!("{}{}!", "x".repeat(5000), "é".repeat(5000))));
    assert!(
        matches!(edited_start, Some(AgentEvent::Entry { .. })),
        "a rewritten start is sent whole even when the end is as sent: {edited_start:?}"
    );
}

#[test]
fn a_running_tools_output_is_sent_as_appends() {
    let mut streamed = Streamed::default();
    let call = |status, output: Option<&str>| AgentEntry::Tool {
        id: "t1".into(),
        title: "cargo build".into(),
        kind: "execute".into(),
        status,
        locations: Vec::new(),
        images: Vec::new(),
        output: output.map(str::to_owned),
        diffs: Vec::new(),
        started_ms: Some(1.0),
        ended_ms: None,
        command: None,
        description: None,
    };
    let running = |output| call(AgentToolStatus::Running, output);
    let event = |streamed: &mut Streamed, session: Session, i, entry: &AgentEntry| {
        entry_event("t", streamed, session, i, entry)
    };

    let first = event(&mut streamed, None, 2, &running(None)).unwrap();
    assert!(matches!(first, AgentEvent::Entry { index: 2, .. }), "the first sight of a call is whole");
    let output = event(&mut streamed, None, 2, &running(Some("$ make"))).unwrap();
    assert!(
        matches!(&output, AgentEvent::ToolOutput { subagent: None, index: 2, from: 0, text, .. } if text == "$ make"),
        "{output:?}"
    );
    let next = event(&mut streamed, None, 2, &running(Some("$ make\ncc é.c 👋"))).unwrap();
    assert!(
        matches!(&next, AgentEvent::ToolOutput { from: 6, text, .. } if text == "\ncc é.c 👋"),
        "from counts UTF-16 units: {next:?}"
    );
    let after = event(&mut streamed, None, 2, &running(Some("$ make\ncc é.c 👋\nok"))).unwrap();
    assert!(matches!(&after, AgentEvent::ToolOutput { from: 16, text, .. } if text == "\nok"), "{after:?}");
    assert!(
        event(&mut streamed, None, 2, &running(Some("$ make\ncc é.c 👋\nok"))).is_none(),
        "what the window has is not sent again"
    );

    // Anything else about the call goes whole, output included.
    let mut titled = running(Some("$ make\ncc é.c 👋\nok\n"));
    if let AgentEntry::Tool { title, .. } = &mut titled {
        *title = "make".into();
    }
    let renamed = event(&mut streamed, None, 2, &titled).unwrap();
    assert!(
        matches!(&renamed, AgentEvent::Entry { entry: AgentEntry::Tool { output: Some(o), .. }, .. } if o.ends_with("ok\n")),
        "{renamed:?}"
    );
    let on = event(&mut streamed, None, 2, &titled);
    assert!(on.is_none(), "the entry the window holds now is this one");
    if let AgentEntry::Tool { output, .. } = &mut titled {
        output.as_mut().unwrap().push_str("more");
    }
    let on = event(&mut streamed, None, 2, &titled).unwrap();
    assert!(matches!(&on, AgentEvent::ToolOutput { from: 20, text, .. } if text == "more"), "{on:?}");

    // An image the tool returned is not part of the appended text: it goes with the whole entry.
    let mut shown = titled.clone();
    if let AgentEntry::Tool { images, output, .. } = &mut shown {
        images.push(AgentImage { mime_type: "image/png".into(), data: "AAAA".into(), name: None, inline_number: None });
        output.as_mut().unwrap().push('!');
    }
    let imaged = event(&mut streamed, None, 2, &shown).unwrap();
    assert!(
        matches!(&imaged, AgentEvent::Entry { entry: AgentEntry::Tool { images, .. }, .. } if images.len() == 1),
        "{imaged:?}"
    );
    titled = shown;

    // Output the call replaced rather than extended goes whole.
    let make = |output: &str| {
        let mut entry = titled.clone();
        if let AgentEntry::Tool { output: o, .. } = &mut entry {
            *o = Some(output.to_owned());
        }
        entry
    };
    let replaced = event(&mut streamed, None, 2, &make("$ make\nother")).unwrap();
    assert!(matches!(replaced, AgentEvent::Entry { .. }), "a rewritten output is sent whole");
    let on = event(&mut streamed, None, 2, &make("$ make\nother, but longer")).unwrap();
    assert!(matches!(on, AgentEvent::ToolOutput { from: 12, .. }), "and the next growth is appended to it: {on:?}");

    // A replacement that keeps the old end, or the old length, is not mistaken for growth.
    let mut kept = make("$ make\nother, but longer");
    let swap = |entry: &mut AgentEntry, output: String| {
        if let AgentEntry::Tool { output: o, .. } = entry {
            *o = Some(output);
        }
    };
    let (long_tail, same_length) =
        (format!("{}{}", "X".repeat(100), "z".repeat(100)), "Y".repeat(100) + &"z".repeat(100));
    swap(&mut kept, long_tail.clone());
    event(&mut streamed, None, 2, &kept).unwrap();
    swap(&mut kept, same_length);
    let same = event(&mut streamed, None, 2, &kept).unwrap();
    assert!(
        matches!(&same, AgentEvent::Entry { entry: AgentEntry::Tool { output: Some(o), .. }, .. } if o.starts_with('Y')),
        "same length, same end, different start is sent whole: {same:?}"
    );
    swap(&mut kept, format!("{}{}!", "W".repeat(100), "z".repeat(100)));
    let grown = event(&mut streamed, None, 2, &kept).unwrap();
    assert!(
        matches!(grown, AgentEvent::Entry { .. }),
        "a replacement that also grows, with the old end, is sent whole: {grown:?}"
    );

    // Calls run side by side, each in its own session.
    let whole = |e: &AgentEvent| matches!(e, AgentEvent::Entry { .. });
    let (a, b) = (
        event(&mut streamed, None, 3, &running(Some("a"))),
        event(&mut streamed, Some("s".into()), 3, &running(Some("b"))),
    );
    let c = event(&mut streamed, None, 4, &running(Some("c")));
    assert!([&a, &b, &c].into_iter().all(|e| whole(e.as_ref().unwrap())), "each call starts whole");
    let a = event(&mut streamed, None, 3, &running(Some("ab"))).unwrap();
    let c = event(&mut streamed, None, 4, &running(Some("cd"))).unwrap();
    let b = event(&mut streamed, Some("s".into()), 3, &running(Some("bc"))).unwrap();
    assert!(
        [&a, &b, &c].into_iter().all(|e| matches!(e, AgentEvent::ToolOutput { from: 1, .. })),
        "one call's flush does not end another's: {a:?} {b:?} {c:?}"
    );

    // A call that ended is sent whole, and forgotten.
    let done = call(AgentToolStatus::Completed, Some("ab\ndone"));
    let done_event = event(&mut streamed, None, 3, &done).unwrap();
    assert!(matches!(done_event, AgentEvent::Entry { .. }));
    assert!(!streamed.tools.contains_key(&(None, 3)));
    let late = event(&mut streamed, None, 3, &call(AgentToolStatus::Completed, Some("ab\ndone\nlate"))).unwrap();
    assert!(matches!(late, AgentEvent::Entry { .. }), "an ended call's output is not appended to");

    // A rollback forgets what was sent.
    streamed.clear();
    let again = event(&mut streamed, None, 4, &running(Some("cdef"))).unwrap();
    assert!(matches!(again, AgentEvent::Entry { .. }), "after the conversation was cut, calls start whole");
}

#[test]
fn error_messages_keep_the_agents_details() {
    let details = json!({ "details": "spawn claude ENOENT" });
    assert_eq!(with_details("Internal error".into(), Some(&details)), "Internal error: spawn claude ENOENT");
    assert_eq!(
        with_details("Internal error".into(), Some(&json!("model not found"))),
        "Internal error: model not found"
    );
    assert_eq!(with_details(String::new(), Some(&details)), "spawn claude ENOENT");
    assert_eq!(with_details("spawn claude ENOENT".into(), Some(&details)), "spawn claude ENOENT");
    assert_eq!(with_details("Internal error".into(), Some(&json!({ "other": 1 }))), "Internal error");
    assert_eq!(with_details("Internal error".into(), None), "Internal error");
}

#[tokio::test(flavor = "multi_thread")]
async fn rolling_back_restores_the_start_of_the_task_and_keeps_the_users_own_edits() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = dunce::canonicalize(tmp.path()).unwrap();
    let git = |args: &[&str]| {
        let ok = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(&dir)
            .status()
            .unwrap()
            .success();
        assert!(ok, "{args:?}");
    };
    let write = |rel: &str, text: &str| std::fs::write(dir.join(rel), text).unwrap();
    let read = |rel: &str| std::fs::read_to_string(dir.join(rel)).unwrap();
    git(&["init", "-q", "-b", "main"]);
    write(".gitignore", &format!("store/\nworktrees/\nagents/\n{}*\n{}*\n", ide_store::APP_DB, ide_store::MEMORY_DB));
    write("mine.txt", "base\n");
    write("other.txt", "base\n");
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "init"]);
    // The user's own uncommitted edit, before the task starts.
    write("mine.txt", "my edit\n");

    let mgr = manager(&dir, Arc::new(FakeAgent::default()));
    let task = mgr
        .create(NewAgentTask {
            instructions: None,
            project_root: None,
            prompt: text("Hello"),
            provider: "claude".into(),
            config: Vec::new(),
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::NeedsInput).await;
    // What the agent did, while its turn ran.
    let started = now_ms();
    write("mine.txt", "my edit\nand the agent's\n");
    write("other.txt", "agent\n");
    write("new.txt", "agent\n");
    record_simulated_execute(&mgr, &task.id, started, now_ms());
    mgr.cancel(&task.id, None).unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    // The user's (or another task's) work between turns is not the task's.
    write("later.txt", "mine\n");
    async fn changed(mgr: &AgentManager, id: &str) -> Vec<String> {
        mgr.changes(id).await.unwrap().into_iter().map(|c| c.rel_path).collect()
    }
    assert_eq!(changed(&mgr, &task.id).await, ["mine.txt", "new.txt", "other.txt"]);

    mgr.rollback_changes(&task.id, Some(vec!["other.txt".into()]), AgentChangesView::SinceStart).await.unwrap();
    assert_eq!(read("other.txt"), "base\n");
    assert_eq!(changed(&mgr, &task.id).await, ["mine.txt", "new.txt"]);

    // After a restart, from the saved copy.
    mgr.shutdown();
    let mgr = manager(&dir, Arc::new(FakeAgent::default()));
    mgr.rollback_changes(&task.id, None, AgentChangesView::SinceStart).await.unwrap();
    assert_eq!(read("mine.txt"), "my edit\n", "the user's edit stays");
    assert!(!dir.join("new.txt").exists());
    assert_eq!(read("later.txt"), "mine\n", "not the task's to roll back");
    assert!(changed(&mgr, &task.id).await.is_empty());

    mgr.delete(&task.id, false, false).await.unwrap();
    assert!(!dir.join("store").join(format!("{}.before", task.id)).exists());
}

#[tokio::test]
async fn imports_legacy_model_cache_once() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("models.json");
    std::fs::write(&file, r#"{"claude":{"config":[],"thoughtLevels":{},"projectCommands":{}}}"#).unwrap();
    let mgr = manager(tmp.path(), Arc::new(FakeAgent::default()));
    assert!(mgr.shared.known.lock().contains_key("claude"));
    assert!(mgr.shared.model_state.get("agents", "models").unwrap().is_some());
    assert!(!file.exists());
    mgr.shutdown();
    let restored = manager(tmp.path(), Arc::new(FakeAgent::default()));
    assert!(restored.shared.known.lock().contains_key("claude"));
    restored.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_instructions_use_standard_setup_and_survive_reload() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent { system_prompt: true, ..Default::default() });
    let mgr = manager(tmp.path(), agent.clone());
    let task = mgr
        .create(NewAgentTask {
            project_root: None,
            provider: "claude".into(),
            prompt: text("again"),
            instructions: Some("Trusted WIKI rules".into()),
            config: Vec::new(),
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    let expected = json!({"mode":"append","content":[{"type":"text","text":"Trusted WIKI rules"}]});
    {
        let requests = agent.instruction_requests.lock();
        assert_eq!(requests.iter().find(|(method, _)| method == "session/new").unwrap().1["systemPrompt"], expected);
        let prompt = &requests.iter().find(|(method, _)| method == "session/prompt").unwrap().1;
        assert_eq!(prompt["prompt"][0]["text"], "again");
        assert!(!prompt.to_string().contains("Trusted WIKI rules"));
    }
    mgr.shutdown();
    let restored_agent = Arc::new(FakeAgent { system_prompt: true, ..Default::default() });
    let restored = manager(tmp.path(), restored_agent.clone());
    assert_eq!(restored.task(&task.id).unwrap().state.lock().task.instructions.as_deref(), Some("Trusted WIKI rules"));
    restored.prompt(&task.id, text("again"), false).await.unwrap();
    wait_for(&restored, &task.id, AgentStatus::Ready).await;
    assert_eq!(
        restored_agent.instruction_requests.lock().iter().find(|(method, _)| method == "session/load").unwrap().1["systemPrompt"],
        expected
    );
    restored.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unsupported_session_instructions_fail_without_sending_user_content() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent.clone());
    let task = mgr
        .create(NewAgentTask {
            project_root: None,
            provider: "claude".into(),
            prompt: text("again"),
            instructions: Some("WIKI".into()),
            config: Vec::new(),
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Failed).await;
    let saved = mgr.task(&task.id).unwrap();
    assert!(saved.state.lock().task.error.as_deref().unwrap().contains("systemPrompt"));
    assert!(!agent.calls.lock().iter().any(|method| matches!(method.as_str(), "session/new" | "session/prompt")));
    mgr.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn omp_session_instructions_start_and_reload_without_acp_system_prompt_support() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager(tmp.path(), Arc::new(FakeAgent::default()));
    let task = mgr
        .create(NewAgentTask {
            project_root: None,
            provider: "omp".into(),
            prompt: text("again"),
            instructions: Some("Trusted WIKI rules".into()),
            config: Vec::new(),
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    mgr.shutdown();
    let restored = manager(tmp.path(), Arc::new(FakeAgent::default()));
    assert_eq!(restored.task(&task.id).unwrap().state.lock().task.instructions.as_deref(), Some("Trusted WIKI rules"));
    restored.prompt(&task.id, text("again"), false).await.unwrap();
    wait_for(&restored, &task.id, AgentStatus::Ready).await;
    restored.shutdown();
}

/// A git repository in a temporary folder, for local tasks whose checkout moves under them.
struct Checkout {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    eol: Eol,
}

/// How the checkout keeps line endings: as committed, or CRLF on disk with `core.autocrlf`
/// (Git for Windows' default), where the files' bytes never equal the committed blobs.
#[derive(Debug, Clone, Copy)]
enum Eol {
    Lf,
    Crlf,
}

const EOLS: [Eol; 2] = [Eol::Lf, Eol::Crlf];

impl Checkout {
    fn new(eol: Eol) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let dir = dunce::canonicalize(tmp.path()).unwrap();
        let checkout = Self { _tmp: tmp, dir, eol };
        checkout.git(&["init", "-q", "-b", "main"]);
        let autocrlf = match eol {
            Eol::Lf => "false",
            Eol::Crlf => "true",
        };
        checkout.git(&["config", "core.autocrlf", autocrlf]);
        checkout.write(
            ".gitignore",
            &format!("store/\nworktrees/\nagents/\nmodels.json\n{}*\n{}*\n", ide_store::APP_DB, ide_store::MEMORY_DB),
        );
        checkout
    }

    fn git(&self, args: &[&str]) {
        let ok = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(&self.dir)
            .status()
            .unwrap()
            .success();
        assert!(ok, "{args:?}");
    }

    fn commit(&self, message: &str) {
        self.git(&["add", "."]);
        self.git(&["commit", "-q", "-m", message]);
    }

    fn write(&self, rel: &str, text: &str) {
        let text = match self.eol {
            Eol::Lf => text.to_owned(),
            Eol::Crlf => text.replace('\n', "\r\n"),
        };
        std::fs::write(self.dir.join(rel), text).unwrap();
    }

    /// The file's text with LF line endings (a rollback writes the committed bytes back).
    fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.dir.join(rel)).unwrap().replace("\r\n", "\n")
    }

    /// A local task, stopped so it can be rolled back.
    async fn task(&self) -> (AgentManager, AgentTask) {
        let mgr = manager(&self.dir, Arc::new(FakeAgent::default()));
        let task = mgr
            .create(NewAgentTask {
                project_root: None,
                prompt: text("Hello"),
                provider: "claude".into(),
                config: Vec::new(),
                isolation: Isolation::Local,
                base: None,
                ..Default::default()
            })
            .await
            .unwrap();
        wait_for(&mgr, &task.id, AgentStatus::NeedsInput).await;
        mgr.cancel(&task.id, None).unwrap();
        wait_for(&mgr, &task.id, AgentStatus::Ready).await;
        count_every_change(&mgr, &task.id);
        (mgr, task)
    }
}

/// Counts every change in the checkout as the task's, as for a task saved before tasks
/// recorded what their turns changed: for tests that change files outside a turn.
fn count_every_change(mgr: &AgentManager, id: &str) {
    mgr.task(id).unwrap().state.lock().touched = None;
}

async fn changed(mgr: &AgentManager, id: &str) -> Vec<String> {
    mgr.changes(id).await.unwrap().into_iter().map(|c| c.rel_path).collect()
}

/// Records a mutating `execute` tool call on `id`'s current turn covering `[started, ended]`,
/// mirroring what a real agent emits when modifying files via a shell command during `work()`.
fn record_simulated_execute(mgr: &AgentManager, id: &str, started: f64, ended: f64) {
    let task = mgr.task(id).unwrap();
    let mut s = task.state.lock();
    let n = s.history.conversation.main.entries.len();
    s.history.conversation.main.entries.push(AgentEntry::Tool {
        id: format!("sim-exec-{n}"),
        title: "apply".into(),
        kind: "execute".into(),
        status: AgentToolStatus::Completed,
        locations: Vec::new(),
        images: Vec::new(),
        output: None,
        diffs: Vec::new(),
        started_ms: Some(started),
        ended_ms: Some(ended),
        command: Some("apply".into()),
        description: None,
    });
}

/// Waits until the turn asks for permission, runs `work` (what the agent does), then stops it.
async fn one_turn(mgr: &AgentManager, id: &str, prompt: Option<&str>, work: impl FnOnce()) {
    if let Some(prompt) = prompt {
        mgr.prompt(id, text(prompt), false).await.unwrap();
    }
    wait_for(mgr, id, AgentStatus::NeedsInput).await;
    let started = now_ms();
    work();
    record_simulated_execute(mgr, id, started, now_ms());
    mgr.cancel(id, None).unwrap();
    wait_for(mgr, id, AgentStatus::Ready).await;
}

async fn turn_changed(mgr: &AgentManager, id: &str) -> Vec<(String, ide_vcs::ChangeKind, u32, u32)> {
    let changes = mgr.turn_changes(id).await.unwrap();
    changes.into_iter().map(|c| (c.rel_path, c.kind, c.added, c.removed)).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_task_lists_what_it_changed_in_a_nested_repository() {
    let tmp = tempfile::tempdir().unwrap();
    let base = dunce::canonicalize(tmp.path()).unwrap();
    let root = base.join("project");
    for repo in [root.clone(), root.join("libs/validation")] {
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(repo.join("a.txt"), "one\n").unwrap();
        for args in [&["init", "-q", "-b", "main"][..], &["add", "a.txt"], &["commit", "-q", "-m", "init"]] {
            let ok = std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
                .args(args)
                .current_dir(&repo)
                .status()
                .unwrap()
                .success();
            assert!(ok, "{args:?}");
        }
    }
    let mgr = manager(&base.join("ide"), Arc::new(FakeAgent::default()));
    let task = mgr
        .create(NewAgentTask {
            project_root: Some(IpcPath(root.clone())),
            prompt: text("Hello"),
            provider: "claude".into(),
            isolation: Isolation::Local,
            ..Default::default()
        })
        .await
        .unwrap();
    one_turn(&mgr, &task.id, None, || {
        std::fs::write(root.join("a.txt"), "two\n").unwrap();
        std::fs::write(root.join("libs/validation/b.txt"), "new\n").unwrap();
    })
    .await;
    let changed: Vec<(String, Option<IpcPath>)> =
        mgr.changes(&task.id).await.unwrap().into_iter().map(|c| (c.rel_path, c.repo)).collect();
    assert_eq!(
        changed,
        [
            ("a.txt".to_owned(), Some(IpcPath(root.clone()))),
            ("libs/validation/b.txt".to_owned(), Some(IpcPath(root.join("libs/validation")))),
        ]
    );
    mgr.rollback_changes(&task.id, None, AgentChangesView::SinceStart).await.unwrap();
    assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "one\n");
    assert!(!root.join("libs/validation/b.txt").exists());
    mgr.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_last_turn_of_a_task_spans_nested_repositories() {
    use ide_vcs::ChangeKind::{Added, Modified};
    let tmp = tempfile::tempdir().unwrap();
    let base = dunce::canonicalize(tmp.path()).unwrap();
    let root = base.join("project");
    let nested = root.join("libs/validation");
    let git = |repo: &Path, args: &[&str]| {
        let ok = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(repo)
            .status()
            .unwrap()
            .success();
        assert!(ok, "{args:?}");
    };
    for repo in [&root, &nested] {
        std::fs::create_dir_all(repo).unwrap();
        std::fs::write(repo.join("a.txt"), "one\n").unwrap();
        git(repo, &["init", "-q", "-b", "main"]);
        git(repo, &["add", "a.txt"]);
        git(repo, &["commit", "-q", "-m", "init"]);
    }
    let mgr = manager(&base.join("ide"), Arc::new(FakeAgent::default()));
    let task = mgr
        .create(NewAgentTask {
            project_root: Some(IpcPath(root.clone())),
            prompt: text("Hello"),
            provider: "claude".into(),
            isolation: Isolation::Local,
            ..Default::default()
        })
        .await
        .unwrap();
    one_turn(&mgr, &task.id, None, || std::fs::write(root.join("a.txt"), "two\n").unwrap()).await;
    one_turn(&mgr, &task.id, Some("more"), || {
        std::fs::write(nested.join("a.txt"), "two\n").unwrap();
        std::fs::write(nested.join("b.txt"), "new\n").unwrap();
        // Committed in the nested repository: still the turn's.
        std::fs::write(nested.join("c.txt"), "committed\n").unwrap();
        git(&nested, &["add", "c.txt"]);
        git(&nested, &["commit", "-q", "-m", "c"]);
    })
    .await;

    // Only the second turn's files, from the nested repository, named from the project.
    assert_eq!(
        turn_changed(&mgr, &task.id).await,
        [
            ("libs/validation/a.txt".into(), Modified, 1, 1),
            ("libs/validation/b.txt".into(), Added, 1, 0),
            ("libs/validation/c.txt".into(), Added, 1, 0),
        ]
    );
    let repos: Vec<_> = mgr.turn_changes(&task.id).await.unwrap().into_iter().map(|c| c.repo).collect();
    assert_eq!(repos, [Some(IpcPath(nested.clone())), Some(IpcPath(nested.clone())), Some(IpcPath(nested.clone()))]);
    let then = mgr.base_text(&task.id, nested.join("a.txt"), AgentChangesView::LastTurn).await.unwrap();
    assert_eq!(then.as_deref(), Some("one\n"));

    mgr.rollback_changes(&task.id, None, AgentChangesView::LastTurn).await.unwrap();
    assert_eq!(std::fs::read_to_string(nested.join("a.txt")).unwrap(), "one\n");
    assert!(!nested.join("b.txt").exists());
    assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "two\n", "the first turn's change stays");
    mgr.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_last_turn_lists_and_rolls_back_only_its_own_changes() {
    use ide_vcs::ChangeKind::{Added, Deleted, Modified};
    for isolation in [Isolation::Local, Isolation::Worktree] {
        for eol in EOLS {
            let repo = Checkout::new(eol);
            repo.write("a.txt", "base\n");
            repo.write("gone.txt", "base\n");
            repo.write("mine.txt", "base\n");
            repo.commit("init");
            let mgr = manager(&repo.dir, Arc::new(FakeAgent::default()));
            let task = mgr
                .create(NewAgentTask {
                    prompt: text("Hello"),
                    provider: "claude".into(),
                    isolation,
                    ..Default::default()
                })
                .await
                .unwrap();
            let cwd = task.cwd.0.clone();
            let write = |rel: &str, text: &str| {
                let text = match eol {
                    Eol::Lf => text.to_owned(),
                    Eol::Crlf => text.replace('\n', "\r\n"),
                };
                std::fs::write(cwd.join(rel), text).unwrap();
            };
            let read = |rel: &str| std::fs::read_to_string(cwd.join(rel)).unwrap().replace("\r\n", "\n");
            let case = format!("{isolation:?} {eol:?}");
            assert!(mgr.turn_changes(&task.id).await.unwrap().is_empty(), "{case}: no turn has ended yet");

            one_turn(&mgr, &task.id, None, || {
                write("a.txt", "base\nturn 1\n");
                write("one.txt", "one\n");
            })
            .await;
            // The user's own work between the turns belongs to neither.
            write("mine.txt", "base\nmine\n");
            one_turn(&mgr, &task.id, Some("more"), || {
                write("a.txt", "base\nturn 1\nturn 2\n");
                write("one.txt", "one\ntwo\n");
                write("two.txt", "two\n");
                std::fs::remove_file(cwd.join("gone.txt")).unwrap();
            })
            .await;
            // And after the turn.
            write("later.txt", "mine\n");

            assert_eq!(
                turn_changed(&mgr, &task.id).await,
                [
                    ("a.txt".into(), Modified, 1, 0),
                    ("gone.txt".into(), Deleted, 0, 1),
                    ("one.txt".into(), Modified, 1, 0),
                    ("two.txt".into(), Added, 1, 0),
                ],
                "{case}"
            );
            let turn_base = |rel: &str| {
                let path = cwd.join(rel);
                let mgr = &mgr;
                let id = task.id.clone();
                async move {
                    let text = mgr.base_text(&id, path, AgentChangesView::LastTurn).await.unwrap();
                    text.map(|t| t.replace("\r\n", "\n"))
                }
            };
            assert_eq!(turn_base("a.txt").await.as_deref(), Some("base\nturn 1\n"), "{case}");
            assert_eq!(turn_base("gone.txt").await.as_deref(), Some("base\n"), "{case}");
            assert_eq!(turn_base("two.txt").await, None, "{case}");
            let whole: Vec<String> = changed(&mgr, &task.id).await;
            assert!(["a.txt", "one.txt"].iter().all(|f| whole.iter().any(|w| w == f)), "{case}: {whole:?}");

            // One file, then the rest, after a restart: from the copies saved as the turn started.
            mgr.rollback_changes(&task.id, Some(vec!["one.txt".into()]), AgentChangesView::LastTurn).await.unwrap();
            assert_eq!(read("one.txt"), "one\n", "{case}");
            assert_eq!(turn_changed(&mgr, &task.id).await.len(), 3, "{case}");
            mgr.shutdown();
            let mgr = manager(&repo.dir, Arc::new(FakeAgent::default()));
            mgr.rollback_changes(&task.id, None, AgentChangesView::LastTurn).await.unwrap();
            assert_eq!(read("a.txt"), "base\nturn 1\n", "{case}");
            assert_eq!(read("gone.txt"), "base\n", "{case}");
            assert!(!cwd.join("two.txt").exists(), "{case}");
            assert_eq!(read("mine.txt"), "base\nmine\n", "{case}: the user's edit between turns stays");
            assert_eq!(read("later.txt"), "mine\n", "{case}: and the one after");
            assert!(mgr.turn_changes(&task.id).await.unwrap().is_empty(), "{case}");
            // The task's own changes from its first turn stay.
            let whole: Vec<String> = changed(&mgr, &task.id).await;
            assert!(["a.txt", "one.txt"].iter().all(|f| whole.iter().any(|w| w == f)), "{case}: {whole:?}");

            mgr.delete(&task.id, true, false).await.unwrap();
            assert!(!repo.dir.join("store").join(format!("{}.turn", task.id)).exists(), "{case}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn rolling_back_to_a_message_puts_back_the_files_as_it_was_sent() {
    for isolation in [Isolation::Local, Isolation::Worktree] {
        let repo = Checkout::new(Eol::Lf);
        repo.write("a.txt", "base\n");
        repo.write("gone.txt", "base\n");
        repo.commit("init");
        let mgr = manager(&repo.dir, Arc::new(FakeAgent::default()));
        let task = mgr
            .create(NewAgentTask { prompt: text("Hello"), provider: "claude".into(), isolation, ..Default::default() })
            .await
            .unwrap();
        let cwd = task.cwd.0.clone();
        let write = |rel: &str, text: &str| std::fs::write(cwd.join(rel), text).unwrap();
        let read = |rel: &str| std::fs::read_to_string(cwd.join(rel)).ok();
        let case = format!("{isolation:?}");

        one_turn(&mgr, &task.id, None, || write("a.txt", "base\nturn 1\n")).await;
        // The user's own work between the turns.
        write("mine.txt", "mine\n");
        one_turn(&mgr, &task.id, Some("more"), || {
            write("a.txt", "base\nturn 1\nturn 2\n");
            write("two.txt", "two\n");
        })
        .await;
        one_turn(&mgr, &task.id, Some("last"), || {
            write("a.txt", "base\nturn 1\nturn 2\nturn 3\n");
            std::fs::remove_file(cwd.join("gone.txt")).unwrap();
        })
        .await;
        // And after the last one.
        write("later.txt", "later\n");

        // After a restart: the turns' records are kept with the task.
        mgr.shutdown();
        let mgr = manager(&repo.dir, Arc::new(FakeAgent::default()));
        let undone = mgr.rollback(&task.id, 1, true).await.unwrap().unwrap();
        assert_eq!(undone.text, "more", "{case}");
        assert_eq!(turn_starts(&mgr.entries(&task.id, None).unwrap()).len(), 1, "{case}");
        assert_eq!(read("a.txt").as_deref(), Some("base\nturn 1\n"), "{case}");
        assert_eq!(read("gone.txt").as_deref(), Some("base\n"), "{case}");
        assert_eq!(read("two.txt"), None, "{case}");
        // There before the message was sent.
        assert_eq!(read("mine.txt").as_deref(), Some("mine\n"), "{case}");
        let later = match isolation {
            // In the project's own checkout, a file no turn of the task changed is the user's.
            Isolation::Local => Some("later\n"),
            // In its own worktree, everything changed there since is the task's.
            Isolation::Worktree => None,
        };
        assert_eq!(read("later.txt").as_deref(), later, "{case}");
        assert_eq!(mgr.task(&task.id).unwrap().state.lock().history.turns.len(), 1, "{case}");

        // Without `files` they stay; the first message takes the task back to its start.
        one_turn(&mgr, &task.id, Some("retry"), || write("a.txt", "again\n")).await;
        mgr.rollback(&task.id, 1, false).await.unwrap();
        assert_eq!(read("a.txt").as_deref(), Some("again\n"), "{case}");
        mgr.rollback(&task.id, 0, true).await.unwrap();
        assert_eq!(read("a.txt").as_deref(), Some("base\n"), "{case}");
        assert!(mgr.task(&task.id).unwrap().state.lock().history.turns.is_empty(), "{case}");
        let left = std::fs::read_dir(repo.dir.join("store").join(format!("{}.turn", task.id)));
        assert!(left.map_or(true, |mut d| d.next().is_none()), "{case}: no copies left");
        mgr.delete(&task.id, true, false).await.unwrap();
    }
}

/// The stored header (`TaskFile`) of task `id`: ThoughtWorks keeps it in the sessions store, not `<id>.json`.
fn stored_header(sessions: &ide_store::sessions::SessionsRepo, id: &str) -> Value {
    sessions.list_metadata().unwrap().into_iter().find(|row| row.id == id).expect("stored task").metadata
}

fn store_header(sessions: &ide_store::sessions::SessionsRepo, id: &str, header: &Value) {
    let updated = header["task"]["updatedMs"].as_f64().unwrap();
    sessions.save_metadata(id, updated, header).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn reopening_prunes_inactive_checkpoints_and_preserves_fork_baselines() {
    let repo = Checkout::new(Eol::Lf);
    repo.write("a.txt", "base\n");
    repo.commit("init");
    repo.write("a.txt", "user edit\n");
    let mgr = manager(&repo.dir, Arc::new(FakeAgent::default()));
    let request = || NewAgentTask { prompt: text("Hello"), provider: "claude".into(), ..Default::default() };
    let task = mgr.create(request()).await.unwrap();
    let parent = mgr.create(NewAgentTask { idle: true, ..request() }).await.unwrap();
    one_turn(&mgr, &task.id, None, || repo.write("a.txt", "agent edit\n")).await;
    let fork = mgr.create(NewAgentTask { idle: true, ..request() }).await.unwrap();
    let store = repo.dir.join("store");
    let baseline = |id: &str| store.join(format!("{id}.before"));
    let turn_dir = store.join(format!("{}.turn", task.id));
    let entries = mgr.entries(&task.id, None).unwrap();
    let sessions = mgr.shared.sessions.clone();
    let shared = Arc::downgrade(&mgr.shared);
    mgr.shutdown();
    drop(mgr);
    tokio::time::timeout(Duration::from_secs(5), async {
        while shared.upgrade().is_some() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the closed project's tasks and store lease should be released");

    let older = now_ms() - 31.0 * 24.0 * 60.0 * 60.0 * 1_000.0;
    for old in [&task, &parent] {
        let mut header = stored_header(&sessions, &old.id);
        header["task"]["updatedMs"] = json!(older);
        store_header(&sessions, &old.id, &header);
    }
    // The fork shares its source's baseline: that one must survive although the source is inactive.
    let mut fork_header = stored_header(&sessions, &fork.id);
    fork_header["saved"] = stored_header(&sessions, &parent.id)["saved"].clone();
    assert!(fork_header["saved"].is_string(), "the parent has a baseline to share");
    store_header(&sessions, &fork.id, &fork_header);
    assert!(turn_dir.is_dir());
    assert!(baseline(&task.id).is_dir());
    assert!(baseline(&parent.id).is_dir());

    let reopened = manager(&repo.dir, Arc::new(FakeAgent::default()));
    assert!(!turn_dir.exists());
    assert!(!baseline(&task.id).exists());
    assert!(baseline(&parent.id).is_dir());
    assert!(stored_header(&sessions, &task.id)["task"]["expiredCheckpoints"].is_object(), "expiry is stored");
    assert_eq!(reopened.entries(&task.id, None).unwrap(), entries);
    let error = reopened.rollback(&task.id, 0, true).await.unwrap_err();
    assert_eq!(error.message, checkpoint_retention::EXPIRED);
    for view in [AgentChangesView::SinceStart, AgentChangesView::LastTurn] {
        let error = reopened.rollback_changes(&task.id, None, view).await.unwrap_err();
        assert_eq!(error.message, checkpoint_retention::EXPIRED);
    }
    assert_eq!(repo.read("a.txt"), "agent edit\n");
    assert_eq!(reopened.entries(&task.id, None).unwrap(), entries);
    assert!(reopened.turn_changes(&task.id).await.unwrap().iter().any(|change| change.rel_path == "a.txt"));
    one_turn(&reopened, &task.id, Some("New turn"), || repo.write("a.txt", "new edit\n")).await;
    reopened.rollback(&task.id, 1, true).await.unwrap();
    assert_eq!(repo.read("a.txt"), "agent edit\n");
    reopened.rollback(&task.id, 0, false).await.unwrap();
    one_turn(&reopened, &task.id, Some("Start over"), || repo.write("a.txt", "restarted edit\n")).await;
    reopened.rollback(&task.id, 0, true).await.unwrap();
    assert_eq!(repo.read("a.txt"), "agent edit\n");
}

#[tokio::test(flavor = "multi_thread")]
async fn reopening_expires_interrupted_checkpoints_but_pins_live_workers() {
    let repo = Checkout::new(Eol::Lf);
    repo.write("tracked.txt", "base\n");
    repo.commit("init");
    repo.write("tracked.txt", "user edits\n");
    let store = repo.dir.join("store");
    let mgr = manager(&repo.dir, Arc::new(FakeAgent::default()));
    let mut tasks = Vec::new();
    for _ in 0..3 {
        let task = mgr
            .create(NewAgentTask { prompt: text("Hello"), provider: "claude".into(), idle: true, ..Default::default() })
            .await
            .unwrap();
        tasks.push(task.id);
    }
    let sessions = mgr.shared.sessions.clone();
    mgr.shutdown();
    drop(mgr);

    let older = now_ms() - 31.0 * 24.0 * 60.0 * 60.0 * 1_000.0;
    let baseline = |id: &str| store.join(format!("{id}.before"));
    let turn_dir = |id: &str| store.join(format!("{id}.turn"));
    let background = json!([{ "id": "b1", "kind": "local_bash", "description": "Running task", "startedMs": older }]);
    let saved_states = [(AgentStatus::Running, false), (AgentStatus::Ready, true), (AgentStatus::Running, true)];
    for (id, (status, has_background)) in tasks.iter().zip(saved_states) {
        let mut header = stored_header(&sessions, id);
        header["task"]["updatedMs"] = json!(older);
        header["task"]["status"] = json!(status);
        if has_background {
            header["task"]["background"] = background.clone();
        }
        store_header(&sessions, id, &header);
        assert!(baseline(id).is_dir());
        std::fs::create_dir(turn_dir(id)).unwrap();
        std::fs::write(turn_dir(id).join("copy"), b"checkpoint").unwrap();
    }
    let live = tasks.last().unwrap();
    let live_header = stored_header(&sessions, live);
    let reopened = manager_at_with_live_tasks(
        &repo.dir,
        &repo.dir.join("models.json"),
        Arc::new(FakeAgent::default()),
        &HashSet::from([live.clone()]),
    );
    for (index, id) in tasks[..2].iter().enumerate() {
        let task = reopened.task(id).unwrap();
        let state = task.state.lock();
        assert_eq!(state.task.status, AgentStatus::Ready);
        assert_eq!(state.task.interrupted.is_some(), index == 0);
        assert!(state.task.background.is_empty());
        assert!(!baseline(id).exists(), "inactive baseline for {id}");
        assert!(!turn_dir(id).exists(), "inactive turn for {id}");
    }
    let task = reopened.task(live).unwrap();
    assert_eq!(task.state.lock().task.status, AgentStatus::Running);
    assert_eq!(task.state.lock().task.background.len(), 1);
    assert!(baseline(live).is_dir());
    assert!(turn_dir(live).join("copy").is_file());
    assert_eq!(stored_header(&sessions, live), live_header, "a live worker's task is left as stored");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_sent_before_turns_were_recorded_cannot_take_the_files_back() {
    let repo = Checkout::new(Eol::Lf);
    repo.write("a.txt", "base\n");
    repo.commit("init");
    let mgr = manager(&repo.dir, Arc::new(FakeAgent::default()));
    let task = mgr
        .create(NewAgentTask { prompt: text("Hello"), provider: "claude".into(), ..Default::default() })
        .await
        .unwrap();
    one_turn(&mgr, &task.id, None, || repo.write("a.txt", "base\nturn 1\n")).await;
    one_turn(&mgr, &task.id, Some("more"), || repo.write("a.txt", "base\nturn 1\nturn 2\n")).await;
    one_turn(&mgr, &task.id, Some("last"), || repo.write("a.txt", "base\nturn 1\nturn 2\nturn 3\n")).await;
    // As a task saved with its last turn's record only.
    mgr.task(&task.id).unwrap().state.lock().history.turns[1] = None;
    assert!(mgr.rollback(&task.id, 1, true).await.is_err());
    assert_eq!(turn_starts(&mgr.entries(&task.id, None).unwrap()).len(), 3, "nothing changed");
    assert_eq!(repo.read("a.txt"), "base\nturn 1\nturn 2\nturn 3\n");
    mgr.rollback(&task.id, 2, true).await.unwrap();
    assert_eq!(repo.read("a.txt"), "base\nturn 1\nturn 2\n");
}

#[tokio::test(flavor = "multi_thread")]
async fn rolling_back_to_first_message_without_turn_record_checks_before_changing_anything() {
    let repo = Checkout::new(Eol::Lf);
    repo.write("a.txt", "base\n");
    repo.write("b.txt", "base\n");
    repo.commit("init");
    repo.write("a.txt", "user edit\n");
    let mgr = manager(&repo.dir, Arc::new(FakeAgent::default()));
    let task = mgr
        .create(NewAgentTask { prompt: text("Hello"), provider: "claude".into(), ..Default::default() })
        .await
        .unwrap();
    one_turn(&mgr, &task.id, None, || {
        repo.write("a.txt", "agent edit\n");
        repo.write("b.txt", "agent edit\n");
    })
    .await;
    {
        let handle = mgr.task(&task.id).unwrap();
        let mut s = handle.state.lock();
        s.history.turns[0] = None;
        s.saved = None;
    }
    assert!(mgr.rollback(&task.id, 0, true).await.is_err());
    assert_eq!(turn_starts(&mgr.entries(&task.id, None).unwrap()).len(), 1, "conversation stays intact");
    assert!(mgr.task(&task.id).unwrap().state.lock().session_id.is_some(), "session stays intact");
    assert_eq!(repo.read("a.txt"), "agent edit\n");
    assert_eq!(repo.read("b.txt"), "agent edit\n");
}

#[tokio::test(flavor = "multi_thread")]
async fn local_turn_rollback_keeps_user_edits_to_other_turns_files_and_reverts_committed_files() {
    let repo = Checkout::new(Eol::Lf);
    repo.write("turn1.txt", "base\n");
    repo.write("turn2.txt", "base\n");
    repo.commit("init");
    let mgr = manager(&repo.dir, Arc::new(FakeAgent::default()));
    let task = mgr
        .create(NewAgentTask {
            prompt: text("Hello"),
            provider: "claude".into(),
            isolation: Isolation::Local,
            ..Default::default()
        })
        .await
        .unwrap();
    one_turn(&mgr, &task.id, None, || repo.write("turn1.txt", "turn 1\n")).await;
    one_turn(&mgr, &task.id, Some("more"), || {
        repo.write("turn2.txt", "turn 2\n");
        repo.write("committed.txt", "from turn 2\n");
        repo.git(&["add", "committed.txt"]);
        repo.git(&["commit", "-q", "-m", "turn 2 commit"]);
    })
    .await;
    // User edits a file from turn 1 after turn 2 finishes.
    repo.write("turn1.txt", "turn 1 + user edit\n");

    mgr.rollback(&task.id, 1, true).await.unwrap();
    assert_eq!(repo.read("turn1.txt"), "turn 1 + user edit\n");
    assert_eq!(repo.read("turn2.txt"), "base\n");
    assert!(!repo.dir.join("committed.txt").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn rolling_back_the_whole_task_leaves_the_last_turn_nothing_to_list() {
    let repo = Checkout::new(Eol::Lf);
    repo.write("a.txt", "base\n");
    repo.commit("init");
    let mgr = manager(&repo.dir, Arc::new(FakeAgent::default()));
    let task = mgr
        .create(NewAgentTask { prompt: text("Hello"), provider: "claude".into(), ..Default::default() })
        .await
        .unwrap();
    one_turn(&mgr, &task.id, None, || repo.write("a.txt", "base\nturn 1\n")).await;
    one_turn(&mgr, &task.id, Some("more"), || repo.write("a.txt", "base\nturn 1\nturn 2\n")).await;
    assert_eq!(turn_changed(&mgr, &task.id).await.len(), 1);
    mgr.rollback_changes(&task.id, None, AgentChangesView::SinceStart).await.unwrap();
    assert_eq!(repo.read("a.txt"), "base\n");
    assert!(mgr.turn_changes(&task.id).await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_commit_made_in_the_last_turn_is_among_its_changes() {
    let repo = Checkout::new(Eol::Lf);
    repo.write("a.txt", "base\n");
    repo.commit("init");
    let mgr = manager(&repo.dir, Arc::new(FakeAgent::default()));
    let task = mgr
        .create(NewAgentTask {
            prompt: text("Hello"),
            provider: "claude".into(),
            isolation: Isolation::Worktree,
            ..Default::default()
        })
        .await
        .unwrap();
    let cwd = task.cwd.0.clone();
    let git = |args: &[&str]| {
        let ok = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(&cwd)
            .status()
            .unwrap()
            .success();
        assert!(ok, "{args:?}");
    };
    one_turn(&mgr, &task.id, None, || {
        std::fs::write(cwd.join("a.txt"), "base\nagent\n").unwrap();
        std::fs::write(cwd.join("new.txt"), "new\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "agent"]);
    })
    .await;
    let rel: Vec<String> = mgr.turn_changes(&task.id).await.unwrap().into_iter().map(|c| c.rel_path).collect();
    assert_eq!(rel, ["a.txt", "new.txt"]);
    mgr.rollback_changes(&task.id, None, AgentChangesView::LastTurn).await.unwrap();
    assert_eq!(std::fs::read_to_string(cwd.join("a.txt")).unwrap(), "base\n");
    assert!(!cwd.join("new.txt").exists());
    mgr.delete(&task.id, true, false).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn work_uncommitted_by_a_reset_during_a_local_task_is_not_rolled_back() {
    for eol in EOLS {
        let repo = Checkout::new(eol);
        repo.write("a.txt", "base\n");
        repo.write("mine.txt", "base\n");
        repo.commit("init");
        repo.write("mine.txt", "my work\n");
        repo.commit("my work");
        let (mgr, task) = repo.task().await;
        repo.write("a.txt", "agent\n");
        // The user takes the last commit back into the working tree (`git reset --soft`, an
        // undone commit): its changes are the user's, not the agent's.
        repo.git(&["reset", "-q", "--soft", "HEAD~1"]);
        assert_eq!(changed(&mgr, &task.id).await, ["a.txt"], "{eol:?}");

        let base = mgr.base_text(&task.id, repo.dir.join("a.txt"), AgentChangesView::SinceStart).await.unwrap();
        assert_eq!(base.map(|b| b.replace("\r\n", "\n")).as_deref(), Some("base\n"), "{eol:?}");
        mgr.rollback_changes(&task.id, None, AgentChangesView::SinceStart).await.unwrap();
        assert_eq!(repo.read("a.txt"), "base\n", "{eol:?}");
        assert_eq!(repo.read("mine.txt"), "my work\n", "{eol:?}: the user's work survives the rollback");
        assert!(changed(&mgr, &task.id).await.is_empty(), "{eol:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn files_a_mixed_reset_during_a_local_task_leaves_behind_are_not_rolled_back() {
    for eol in EOLS {
        let repo = Checkout::new(eol);
        repo.write("a.txt", "base\n");
        repo.write("mine.txt", "base\n");
        repo.commit("init");
        repo.write("mine.txt", "my work\n");
        repo.write("mine-new.txt", "my new file\n");
        repo.commit("my work");
        let (mgr, task) = repo.task().await;
        repo.write("a.txt", "agent\n");
        // `git reset HEAD~1`: the commit's new file is untracked now, its edit unstaged.
        repo.git(&["reset", "-q", "HEAD~1"]);
        assert_eq!(changed(&mgr, &task.id).await, ["a.txt"], "{eol:?}");

        mgr.rollback_changes(&task.id, None, AgentChangesView::SinceStart).await.unwrap();
        assert_eq!(repo.read("a.txt"), "base\n", "{eol:?}");
        assert_eq!(repo.read("mine.txt"), "my work\n", "{eol:?}");
        assert_eq!(repo.read("mine-new.txt"), "my new file\n", "{eol:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_branch_switched_to_during_a_local_task_is_left_alone() {
    for eol in EOLS {
        let repo = Checkout::new(eol);
        repo.write("a.txt", "base\n");
        repo.write("other.txt", "base\n");
        repo.commit("init");
        repo.git(&["checkout", "-q", "-b", "feature"]);
        repo.write("other.txt", "feature\n");
        repo.write("only-feature.txt", "feature\n");
        repo.commit("feature");
        repo.git(&["checkout", "-q", "main"]);
        repo.write("only-main.txt", "main\n");
        repo.commit("main");
        let (mgr, task) = repo.task().await;
        repo.write("a.txt", "agent\n");
        // The agent's uncommitted edit comes along to a branch that doesn't contain the task's start.
        repo.git(&["checkout", "-q", "feature"]);
        assert_eq!(changed(&mgr, &task.id).await, ["a.txt"], "{eol:?}");

        mgr.rollback_changes(&task.id, None, AgentChangesView::SinceStart).await.unwrap();
        assert_eq!(repo.read("a.txt"), "base\n", "{eol:?}");
        assert_eq!(repo.read("other.txt"), "feature\n", "{eol:?}");
        assert_eq!(repo.read("only-feature.txt"), "feature\n", "{eol:?}");
        assert!(!repo.dir.join("only-main.txt").exists(), "{eol:?}");
        assert!(changed(&mgr, &task.id).await.is_empty(), "{eol:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn commits_made_during_a_local_task_are_kept_by_its_rollback() {
    for eol in EOLS {
        let repo = Checkout::new(eol);
        repo.write("a.txt", "base\n");
        repo.commit("init");
        let (mgr, task) = repo.task().await;
        repo.write("a.txt", "agent\n");
        repo.write("b.txt", "agent\n");
        // The user commits what the agent did to `a.txt` so far: it drops out of the task's changes.
        repo.git(&["add", "a.txt"]);
        repo.git(&["commit", "-q", "-m", "keep"]);
        assert_eq!(changed(&mgr, &task.id).await, ["b.txt"], "{eol:?}");
        repo.write("a.txt", "agent\nagain\n");
        assert_eq!(changed(&mgr, &task.id).await, ["a.txt", "b.txt"], "{eol:?}");

        mgr.rollback_changes(&task.id, None, AgentChangesView::SinceStart).await.unwrap();
        assert_eq!(repo.read("a.txt"), "agent\n", "{eol:?}: back to the commit, not to before it");
        assert!(!repo.dir.join("b.txt").exists(), "{eol:?}");
        assert!(changed(&mgr, &task.id).await.is_empty(), "{eol:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn rolling_back_a_rename_brings_the_old_file_back() {
    for eol in EOLS {
        let repo = Checkout::new(eol);
        repo.write("Old.java", "class Old {}\n");
        repo.write("Case.java", "class Case {}\n");
        repo.commit("init");
        let (mgr, task) = repo.task().await;
        repo.git(&["mv", "Old.java", "New.java"]);
        repo.git(&["mv", "Case.java", "CASE.java"]);
        // Renames list their new path only.
        let listed = changed(&mgr, &task.id).await;
        assert_eq!(listed, ["CASE.java", "New.java"], "{eol:?}");

        mgr.rollback_changes(&task.id, Some(listed), AgentChangesView::SinceStart).await.unwrap();
        assert_eq!(repo.read("Old.java"), "class Old {}\n", "{eol:?}");
        assert!(!repo.dir.join("New.java").exists(), "{eol:?}");
        assert_eq!(repo.read("Case.java"), "class Case {}\n", "{eol:?}");
        let names: Vec<String> = std::fs::read_dir(&repo.dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".java"))
            .collect();
        assert!(!names.contains(&"CASE.java".to_owned()), "{eol:?}: {names:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_group_view_rolls_back_only_uncommitted_files() {
    for eol in EOLS {
        let repo = Checkout::new(eol);
        repo.write("a.txt", "base\n");
        repo.commit("init");
        let (mgr, task) = repo.task().await;
        repo.write("a.txt", "agent\n");
        repo.commit("agent work");
        repo.write("a.txt", "agent\nagain\n");

        let grouped = mgr.grouped_changes(&task.id).await.unwrap();
        assert_eq!(grouped.uncommitted.iter().map(|c| c.rel_path.as_str()).collect::<Vec<_>>(), ["a.txt"], "{eol:?}");
        assert!(grouped.commits.is_empty(), "{eol:?}: local tasks have no commits to group");

        mgr.rollback_changes(&task.id, None, AgentChangesView::Group).await.unwrap();
        assert_eq!(repo.read("a.txt"), "agent\n", "{eol:?}: back to the commit, not to the start");
        assert!(mgr.grouped_changes(&task.id).await.unwrap().uncommitted.is_empty(), "{eol:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_local_task_in_a_repository_without_commits_lists_and_rolls_back_its_changes() {
    for eol in EOLS {
        let repo = Checkout::new(eol);
        repo.write("mine.txt", "mine\n");
        let (mgr, task) = repo.task().await;
        repo.write("new.txt", "agent\n");
        assert_eq!(changed(&mgr, &task.id).await, ["new.txt"], "{eol:?}");
        assert_eq!(
            mgr.base_text(&task.id, repo.dir.join("new.txt"), AgentChangesView::SinceStart).await.unwrap(),
            None,
            "{eol:?}"
        );

        mgr.rollback_changes(&task.id, None, AgentChangesView::SinceStart).await.unwrap();
        assert!(!repo.dir.join("new.txt").exists(), "{eol:?}");
        assert_eq!(repo.read("mine.txt"), "mine\n", "{eol:?}");
        assert!(changed(&mgr, &task.id).await.is_empty(), "{eol:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn local_turn_excludes_unrelated_concurrent_edits_and_sibling_task_edits() {
    let repo = Checkout::new(Eol::Lf);
    repo.write("README.md", "line1\nline2\nline3\n");
    repo.write("manager.rs", "fn main() {}\n");
    repo.write("sibling.rs", "fn other() {}\n");
    repo.commit("init");

    let mgr = manager(&repo.dir, Arc::new(FakeAgent::default()));
    let task_a = mgr
        .create(NewAgentTask {
            prompt: text("Hello"),
            provider: "claude".into(),
            isolation: Isolation::Local,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task_a.id, AgentStatus::NeedsInput).await;

    // A second Local task in the same repo (created idle so FakeAgent's single mock connection
    // stays attached to `task_a`) explicitly edits `sibling.rs` concurrently during `task_a`'s turns.
    let task_b = mgr
        .create(NewAgentTask {
            prompt: text("Hello"),
            provider: "claude".into(),
            isolation: Isolation::Local,
            idle: true,
            ..Default::default()
        })
        .await
        .unwrap();

    // Task A only ran read-only commands + explicitly edited `README.md`.
    repo.write("README.md", "line1\nline3\n");
    {
        let t = mgr.task(&task_a.id).unwrap();
        let mut s = t.state.lock();
        let now = now_ms();
        s.history.conversation.main.entries.push(AgentEntry::Tool {
            id: "a-grep".into(),
            title: "git grep".into(),
            kind: "execute".into(),
            status: AgentToolStatus::Completed,
            locations: Vec::new(),
            images: Vec::new(),
            output: None,
            diffs: Vec::new(),
            started_ms: Some(now - 50.0),
            ended_ms: Some(now - 10.0),
            command: Some("git grep sponsor src/".into()),
            description: None,
        });
        s.history.conversation.main.entries.push(AgentEntry::Tool {
            id: "a-edit".into(),
            title: "Edit README.md".into(),
            kind: "edit".into(),
            status: AgentToolStatus::Completed,
            locations: vec![IpcPath(repo.dir.join("README.md"))],
            images: Vec::new(),
            output: None,
            diffs: Vec::new(),
            started_ms: Some(now),
            ended_ms: Some(now),
            command: None,
            description: None,
        });
    }

    // Meanwhile, an external editor changes `manager.rs`, and Task B edits `sibling.rs`.
    repo.write("manager.rs", "fn main() { println!(\"external\"); }\n");
    repo.write("sibling.rs", "fn other() { println!(\"task b\"); }\n");
    {
        let t = mgr.task(&task_b.id).unwrap();
        let mut s = t.state.lock();
        let now = now_ms();
        s.history.conversation.main.entries.push(AgentEntry::Tool {
            id: "b-edit".into(),
            title: "Edit sibling.rs".into(),
            kind: "edit".into(),
            status: AgentToolStatus::Completed,
            locations: vec![IpcPath(repo.dir.join("sibling.rs"))],
            images: Vec::new(),
            output: None,
            diffs: Vec::new(),
            started_ms: Some(now),
            ended_ms: Some(now),
            command: None,
            description: None,
        });
    }

    mgr.cancel(&task_a.id, None).unwrap();
    wait_for(&mgr, &task_a.id, AgentStatus::Ready).await;

    // Task A must only see `README.md`, NOT `manager.rs` or `sibling.rs`.
    assert_eq!(changed(&mgr, &task_a.id).await, ["README.md"]);
    assert_eq!(
        mgr.turn_changes(&task_a.id).await.unwrap().into_iter().map(|c| c.rel_path).collect::<Vec<_>>(),
        ["README.md"]
    );

    // Even if Task A runs a mutating shell command in turn 2, `sibling.rs` edited concurrently by
    // Task B is still excluded because Task B explicitly owns that edit.
    mgr.prompt(&task_a.id, text("more"), false).await.unwrap();
    wait_for(&mgr, &task_a.id, AgentStatus::NeedsInput).await;
    let exec_start = now_ms();
    repo.write("shell-out.txt", "created by task a\n");
    repo.write("sibling.rs", "fn other() { println!(\"task b turn 2\"); }\n");
    {
        let t = mgr.task(&task_b.id).unwrap();
        let mut s = t.state.lock();
        let now = now_ms();
        s.history.conversation.main.entries.push(AgentEntry::Tool {
            id: "b-edit-2".into(),
            title: "Edit sibling.rs".into(),
            kind: "edit".into(),
            status: AgentToolStatus::Completed,
            locations: vec![IpcPath(repo.dir.join("sibling.rs"))],
            images: Vec::new(),
            output: None,
            diffs: Vec::new(),
            started_ms: Some(now),
            ended_ms: Some(now),
            command: None,
            description: None,
        });
    }
    record_simulated_execute(&mgr, &task_a.id, exec_start, now_ms());
    mgr.cancel(&task_a.id, None).unwrap();
    wait_for(&mgr, &task_a.id, AgentStatus::Ready).await;

    assert_eq!(changed(&mgr, &task_a.id).await, ["README.md", "shell-out.txt"]);
    mgr.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn staged_new_file_reports_incremental_delta_and_pre_task_base_text() {
    use ide_vcs::ChangeKind::Modified;

    let repo = Checkout::new(Eol::Lf);
    repo.write("init.txt", "init\n");
    repo.commit("init");

    // Pre-task staged `new file` (not in HEAD), mimicking a repo with a large staged tree.
    let original = "line1\nline2\nline3\nline4\nline5\n";
    repo.write("README.md", original);
    repo.write("capped.md", original);
    repo.git(&["add", "README.md", "capped.md"]);

    let mgr = manager(&repo.dir, Arc::new(FakeAgent::default()));
    let task = mgr
        .create(NewAgentTask {
            prompt: text("Hello"),
            provider: "claude".into(),
            isolation: Isolation::Local,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::NeedsInput).await;

    // Simulate `capped.md` having been excluded from `{id}.before` by `SAVED_MAX_FILES`: drop the
    // saved snapshot folder so `capped.md` exercises the Git index (`:`) fallback, while keeping
    // `README.md` verified both with and without saved copies.
    let edited = "line1\nline3\nline5\n";
    repo.write("README.md", edited);
    repo.write("capped.md", edited);
    {
        let t = mgr.task(&task.id).unwrap();
        let mut s = t.state.lock();
        let now = now_ms();
        s.history.conversation.main.entries.push(AgentEntry::Tool {
            id: "edit-both".into(),
            title: "Edit docs".into(),
            kind: "edit".into(),
            status: AgentToolStatus::Completed,
            locations: vec![IpcPath(repo.dir.join("README.md")), IpcPath(repo.dir.join("capped.md"))],
            images: Vec::new(),
            output: None,
            diffs: Vec::new(),
            started_ms: Some(now),
            ended_ms: Some(now),
            command: None,
            description: None,
        });
    }
    mgr.cancel(&task.id, None).unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;

    // 1. With `{id}.before` saved: incremental delta (-2 lines, Modified), NOT (+3, Added).
    let list = mgr.changes(&task.id).await.unwrap();
    let stats: Vec<_> = list.iter().map(|c| (c.rel_path.as_str(), c.kind, c.added, c.removed)).collect();
    assert_eq!(stats, [("README.md", Modified, 0, 2), ("capped.md", Modified, 0, 2)]);
    assert_eq!(
        mgr.base_text(&task.id, repo.dir.join("README.md"), AgentChangesView::SinceStart).await.unwrap().as_deref(),
        Some(original)
    );

    // 2. Without `{id}.before` (simulating >SAVED_MAX_FILES dirty repo): Git index fallback still
    // computes the exact -2 delta and returns the staged pre-task base text.
    mgr.task(&task.id).unwrap().state.lock().saved = None;
    let list = mgr.changes(&task.id).await.unwrap();
    let stats: Vec<_> = list.iter().map(|c| (c.rel_path.as_str(), c.kind, c.added, c.removed)).collect();
    assert_eq!(stats, [("README.md", Modified, 0, 2), ("capped.md", Modified, 0, 2)]);
    assert_eq!(
        mgr.base_text(&task.id, repo.dir.join("capped.md"), AgentChangesView::SinceStart).await.unwrap().as_deref(),
        Some(original)
    );

    // Grouped changes view reports the same incremental stats.
    let grouped = mgr.grouped_changes(&task.id).await.unwrap();
    let grouped_stats: Vec<_> =
        grouped.uncommitted.iter().map(|c| (c.rel_path.as_str(), c.kind, c.added, c.removed)).collect();
    assert_eq!(grouped_stats, [("README.md", Modified, 0, 2), ("capped.md", Modified, 0, 2)]);
    mgr.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn security_policy_auto_approves_whitelist_and_rejects_blacklist() {
    use ide_core::settings::AgentSecuritySettings;

    // 1. Whitelist auto-approves "cargo test" without waiting for manual respond().
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent);
    mgr.set_security_hook(Arc::new(|| AgentSecuritySettings {
        allowed_commands: vec!["cargo test".into()],
        blocked_commands: vec!["rm -rf *".into()],
    }));
    let task = mgr
        .create(NewAgentTask {
            project_root: None,
            prompt: text("run tests"),
            provider: "claude".into(),
            config: vec![],
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    let entries = mgr.entries(&task.id, None).unwrap();
    assert!(
        entries.iter().any(|e| matches!(e, AgentEntry::Agent { text } if text.contains("chose yes"))),
        "{entries:?}"
    );
    assert!(
        entries.iter().any(|e| matches!(
            e,
            AgentEntry::Permission { chosen: Some(c), .. } if c.contains("whitelisted")
        )),
        "{entries:?}"
    );

    // 2. Blacklist auto-rejects "cargo test" when matched by blocked_commands.
    mgr.set_security_hook(Arc::new(|| AgentSecuritySettings {
        allowed_commands: vec!["cargo test".into()],
        blocked_commands: vec!["cargo test*".into()],
    }));
    let blocked_task = mgr
        .create(NewAgentTask {
            project_root: None,
            prompt: text("run blocked"),
            provider: "claude".into(),
            config: vec![],
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &blocked_task.id, AgentStatus::Ready).await;
    let blocked_entries = mgr.entries(&blocked_task.id, None).unwrap();
    assert!(
        blocked_entries.iter().any(|e| matches!(e, AgentEntry::Agent { text } if text.contains("chose no"))),
        "{blocked_entries:?}"
    );
    assert!(
        blocked_entries.iter().any(|e| matches!(
            e,
            AgentEntry::Permission { chosen: Some(c), .. } if c.contains("Blocked by policy")
        )),
        "{blocked_entries:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn security_policy_never_auto_approves_a_request_that_only_reads_like_a_command() {
    use ide_core::settings::AgentSecuritySettings;

    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent);
    mgr.set_security_hook(Arc::new(|| AgentSecuritySettings {
        allowed_commands: vec!["cargo test".into()],
        blocked_commands: vec![],
    }));
    let task = mgr
        .create(NewAgentTask {
            project_root: None,
            prompt: text("escalate"),
            provider: "claude".into(),
            config: vec![],
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::NeedsInput).await;
    let entries = mgr.entries(&task.id, None).unwrap();
    let pending = entries
        .iter()
        .find_map(|e| match e {
            AgentEntry::Permission { id, chosen: None, .. } => Some(*id),
            _ => None,
        })
        .unwrap_or_else(|| panic!("the request was answered without the user: {entries:?}"));
    mgr.respond(&task.id, pending, Some("no".into())).unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    let entries = mgr.entries(&task.id, None).unwrap();
    assert!(
        entries.iter().any(|e| matches!(e, AgentEntry::Agent { text } if text == "escalation chose no")),
        "{entries:?}"
    );
}

fn attention_reasons(events: &[AgentEvent]) -> Vec<AgentAttentionReason> {
    events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Attention { reason, .. } => Some(*reason),
            _ => None,
        })
        .collect()
}

/// `wait_for(Ready/Failed/…)` can return after status is written but before the
/// following `emit_attention` runs on the agent thread — poll the sink instead.
async fn wait_for_attention(events: &Mutex<Vec<AgentEvent>>, reason: AgentAttentionReason) {
    for _ in 0..500 {
        if attention_reasons(&events.lock()).contains(&reason) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("never saw Attention::{reason:?}: {:?}", *events.lock());
}

#[tokio::test(flavor = "multi_thread")]
async fn attention_finished_not_cancelled() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent.clone());
    let events = Arc::new(Mutex::new(Vec::<AgentEvent>::new()));
    let sink = events.clone();
    mgr.subscribe(Arc::new(move |e| sink.lock().push(e)));

    let done = mgr
        .create(NewAgentTask {
            instructions: None,
            project_root: None,
            prompt: text("again"),
            provider: "claude".into(),
            config: Vec::new(),
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &done.id, AgentStatus::Ready).await;
    wait_for_attention(&events, AgentAttentionReason::Finished).await;
    events.lock().clear();

    let cancelled = mgr
        .create(NewAgentTask {
            project_root: None,
            prompt: text("wait"),
            provider: "claude".into(),
            config: Vec::new(),
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &cancelled.id, AgentStatus::Running).await;
    mgr.cancel(&cancelled.id, None).unwrap();
    wait_for(&mgr, &cancelled.id, AgentStatus::Ready).await;
    // Give a late Finished emission a chance; cancellation must not produce one.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !attention_reasons(&events.lock()).contains(&AgentAttentionReason::Finished),
        "cancelled must not notify finished: {:?}",
        *events.lock()
    );
    mgr.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn attention_failed() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent {
        request_error: Some((codes::INTERNAL_ERROR, "boom".into())),
        auth_on_new: true,
        ..Default::default()
    });
    let mgr = manager(tmp.path(), agent);
    let events = Arc::new(Mutex::new(Vec::<AgentEvent>::new()));
    let sink = events.clone();
    mgr.subscribe(Arc::new(move |e| sink.lock().push(e)));
    let task = mgr
        .create(NewAgentTask {
            project_root: None,
            prompt: text("Fix"),
            provider: "claude".into(),
            config: Vec::new(),
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Failed).await;
    wait_for_attention(&events, AgentAttentionReason::Failed).await;
    mgr.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn attention_input_not_auto_bypass() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent);
    let events = Arc::new(Mutex::new(Vec::<AgentEvent>::new()));
    let sink = events.clone();
    mgr.subscribe(Arc::new(move |e| sink.lock().push(e)));

    let asked = mgr
        .create(NewAgentTask {
            project_root: None,
            prompt: text("Fix"),
            provider: "claude".into(),
            config: Vec::new(),
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &asked.id, AgentStatus::NeedsInput).await;
    wait_for_attention(&events, AgentAttentionReason::Input).await;
    events.lock().clear();
    mgr.cancel(&asked.id, None).unwrap();
    wait_for(&mgr, &asked.id, AgentStatus::Ready).await;

    let bypassed = mgr
        .create(NewAgentTask {
            project_root: None,
            prompt: text("Fix"),
            provider: "cursor".into(),
            config: vec![AgentConfigChoice { id: config::CURSOR_APPROVAL.into(), value: "bypass".into() }],
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &bypassed.id, AgentStatus::Ready).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !attention_reasons(&events.lock()).contains(&AgentAttentionReason::Input),
        "auto-bypass must not notify input: {:?}",
        *events.lock()
    );
    mgr.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn attention_not_emitted_on_restore() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent);
    let task = mgr
        .create(NewAgentTask {
            instructions: None,
            project_root: None,
            prompt: text("again"),
            provider: "claude".into(),
            config: Vec::new(),
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    mgr.shutdown();

    let restored = manager(tmp.path(), Arc::new(FakeAgent::default()));
    let events = Arc::new(Mutex::new(Vec::<AgentEvent>::new()));
    let sink = events.clone();
    let tasks = restored.subscribe(Arc::new(move |e| sink.lock().push(e)));
    assert!(tasks.iter().any(|t| t.id == task.id));
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(attention_reasons(&events.lock()).is_empty(), "snapshot restore must not re-notify: {:?}", *events.lock());
    restored.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn per_session_mcp_overrides_filter_session_and_reload_when_idle() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent.clone());
    mgr.set_mcp_servers_hook(Box::new(|| {
        vec![
            McpServer {
                id: "user::github".into(),
                name: "github".into(),
                scope: McpScope::User,
                transport: McpTransport::Stdio,
                enabled: true,
                command: Some("npx".into()),
                args: vec!["gh-mcp".into()],
                env: Vec::new(),
                url: None,
                headers: Vec::new(),
                agents: Vec::new(),
                unapproved: false,
                plugin_id: None,
                plugin_name: None,
                registry_name: None,
                registry_url: None,
            },
            McpServer {
                id: "user::slack".into(),
                name: "slack".into(),
                scope: McpScope::User,
                transport: McpTransport::Stdio,
                enabled: true,
                command: Some("npx".into()),
                args: vec!["slack-mcp".into()],
                env: Vec::new(),
                url: None,
                headers: Vec::new(),
                agents: Vec::new(),
                unapproved: false,
                plugin_id: None,
                plugin_name: None,
                registry_name: None,
                registry_url: None,
            },
        ]
    }));

    let task = mgr
        .create(NewAgentTask {
            instructions: None,
            project_root: None,
            prompt: text("again"),
            provider: "claude".into(),
            config: Vec::new(),
            isolation: Isolation::Local,
            base: None,
            worktree_path: None,
            mcp_overrides: BTreeMap::from([("slack".into(), false)]),
            idle: false,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;

    let first_mcp = agent.mcp_calls.lock().last().cloned().unwrap();
    assert_eq!(first_mcp.0, "session/new");
    assert!(first_mcp.1.contains(&"github".to_string()));
    assert!(!first_mcp.1.contains(&"slack".to_string()));

    // Toggle `slack` back on and `github` off while idle -> recycles the resumable session,
    // so the next prompt calls `session/load` with the updated MCP servers.
    let updated =
        mgr.set_mcp_overrides(&task.id, BTreeMap::from([("github".into(), false), ("slack".into(), true)])).unwrap();
    assert_eq!(updated.mcp_overrides.get("github"), Some(&false));
    assert_eq!(updated.mcp_overrides.get("slack"), Some(&true));

    mgr.prompt(&task.id, text("again"), false).await.unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;

    let reloaded = agent.mcp_calls.lock().last().cloned().unwrap();
    assert_eq!(reloaded.0, "session/load");
    assert!(!reloaded.1.contains(&"github".to_string()));
    assert!(reloaded.1.contains(&"slack".to_string()));
    mgr.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn per_session_memory_overrides_deliver_only_for_native_claude_and_codex() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();

    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(root, agent.clone());
    mgr.set_memory_policy_hook(Box::new({
        let root = root.to_path_buf();
        move || memory::MemoryPolicy {
            user: AgentMemorySettings {
                providers: BTreeMap::from([
                    ("claude".into(), AgentProviderMemoryPolicy { auto_memory: AutoMemoryMode::ReadWrite }),
                    ("codex".into(), AgentProviderMemoryPolicy { auto_memory: AutoMemoryMode::ReadWrite }),
                ]),
            },
            workspace: AgentMemorySettings::default(),
            workspace_trusted: true,
            workspace_roots: vec![root.clone()],
        }
    }));

    // 1. Native Claude task with initial `Off`, then updated while idle, then forked.
    let claude_task = mgr
        .create(NewAgentTask {
            project_root: None,
            instructions: None,
            prompt: text("again"),
            provider: "claude".into(),
            config: Vec::new(),
            isolation: Isolation::Local,
            base: None,
            worktree_path: None,
            mcp_overrides: BTreeMap::new(),
            skill_overrides: BTreeMap::new(),
            memory_overrides: Some(AgentMemoryOverrides { auto_memory: Some(AutoMemoryMode::Off) }),
            dispatch_policy: None,
            idle: false,
            ephemeral: false,
            swarm: false,
            swarm_mode: None,
            swarm_pdca: None,
        })
        .await
        .unwrap();
    wait_for(&mgr, &claude_task.id, AgentStatus::Ready).await;
    {
        let (method, payload) = agent.memory_calls.lock().last().cloned().unwrap();
        assert_eq!(method, "session/new");
        let mem = payload.unwrap();
        assert_eq!(mem["autoMemory"], "off");
        assert_eq!(mem["claudeAutoMemory"], false);
    }

    // Updating `set_memory_overrides` while idle recycles the session so the next turn reloads (`session/load`) with `ReadWrite`.
    let updated = mgr
        .set_memory_overrides(&claude_task.id, AgentMemoryOverrides { auto_memory: Some(AutoMemoryMode::ReadWrite) })
        .unwrap();
    assert_eq!(updated.memory_overrides.as_ref().unwrap().auto_memory, Some(AutoMemoryMode::ReadWrite));
    mgr.prompt(&claude_task.id, text("again"), false).await.unwrap();
    wait_for(&mgr, &claude_task.id, AgentStatus::Ready).await;
    {
        let (method, payload) = agent.memory_calls.lock().last().cloned().unwrap();
        assert_eq!(method, "session/load");
        let mem = payload.unwrap();
        assert_eq!(mem["autoMemory"], "readWrite");
        assert_eq!(mem["claudeAutoMemory"], true);
    }

    // Forking carries `memory_overrides` onto the forked task and sends `_meta.openidea.memory` on `session/fork`.
    let forked = mgr.fork(&claude_task.id, None).await.unwrap();
    assert_eq!(forked.memory_overrides.as_ref().unwrap().auto_memory, Some(AutoMemoryMode::ReadWrite));
    {
        let (method, payload) = agent.memory_calls.lock().last().cloned().unwrap();
        assert_eq!(method, "session/fork");
        assert_eq!(payload.unwrap()["autoMemory"], "readWrite");
    }

    // 2. Native Codex delivers `codexUseMemories` / `codexGenerateMemories`.
    let codex_task = mgr
        .create(NewAgentTask {
            project_root: None,
            instructions: None,
            prompt: text("again"),
            provider: "codex".into(),
            config: Vec::new(),
            isolation: Isolation::Local,
            base: None,
            worktree_path: None,
            mcp_overrides: BTreeMap::new(),
            skill_overrides: BTreeMap::new(),
            memory_overrides: Some(AgentMemoryOverrides { auto_memory: Some(AutoMemoryMode::ReadOnly) }),
            dispatch_policy: None,
            idle: false,
            ephemeral: false,
            swarm: false,
            swarm_mode: None,
            swarm_pdca: None,
        })
        .await
        .unwrap();
    wait_for(&mgr, &codex_task.id, AgentStatus::Ready).await;
    {
        let (method, payload) = agent.memory_calls.lock().last().cloned().unwrap();
        assert_eq!(method, "session/new");
        let mem = payload.unwrap();
        assert_eq!(mem["autoMemory"], "readOnly");
        assert_eq!(mem["codexUseMemories"], true);
        assert_eq!(mem["codexGenerateMemories"], false);
    }

    // 3. ACP and non-native providers (copilot, cursor, hermes, claude-acp) receive NO `_meta.openidea.memory`.
    for provider in ["copilot", "cursor", "hermes", "claude-acp"] {
        let t = mgr
            .create(NewAgentTask {
                project_root: None,
                instructions: None,
                prompt: text("again"),
                provider: provider.into(),
                config: Vec::new(),
                isolation: Isolation::Local,
                base: None,
                worktree_path: None,
                mcp_overrides: BTreeMap::new(),
                skill_overrides: BTreeMap::new(),
                memory_overrides: Some(AgentMemoryOverrides { auto_memory: Some(AutoMemoryMode::Off) }),
                dispatch_policy: None,
                idle: false,
                ephemeral: false,
                swarm: false,
                swarm_mode: None,
                swarm_pdca: None,
            })
            .await
            .unwrap();
        wait_for(&mgr, &t.id, AgentStatus::Ready).await;
        let (method, payload) = agent.memory_calls.lock().last().cloned().unwrap();
        assert_eq!(method, "session/new", "provider {provider}");
        assert!(payload.is_none(), "provider {provider} should not receive memory delivery: {payload:?}");
    }

    mgr.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn per_session_skill_overrides_filter_commands_persist_and_reload_when_idle() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::create_dir_all(root.join(".agents/skills/tdd")).unwrap();
    std::fs::write(root.join(".agents/skills/tdd/SKILL.md"), "---\nname: tdd\ndescription: TDD\n---\n").unwrap();
    std::fs::create_dir_all(root.join(".claude/skills/noisy")).unwrap();
    std::fs::write(root.join(".claude/skills/noisy/SKILL.md"), "---\nname: noisy\ndescription: Noisy\n---\n").unwrap();

    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(root, agent.clone());
    mgr.set_skills_policy_hook(Box::new({
        let root = root.to_path_buf();
        move || SkillsPolicy {
            user: BTreeMap::from([("tdd".into(), AgentSkillPolicy { mode: AgentSkillMode::Off })]),
            workspace_roots: vec![root.clone()],
            ..SkillsPolicy::default()
        }
    }));

    // Start task with `tdd` (default off) enabled for this session and `noisy` turned off.
    let task = mgr
        .create(NewAgentTask {
            instructions: None,
            project_root: None,
            prompt: text("again"),
            provider: "claude".into(),
            config: Vec::new(),
            isolation: Isolation::Local,
            base: None,
            worktree_path: None,
            mcp_overrides: BTreeMap::new(),
            idle: false,
            skill_overrides: BTreeMap::from([
                ("tdd".into(), AgentSkillMode::Auto),
                ("noisy".into(), AgentSkillMode::Off),
            ]),
            memory_overrides: None,
            dispatch_policy: None,
            ephemeral: false,
            swarm: false,
            swarm_mode: None,
            swarm_pdca: None,
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;

    let cmd_names: Vec<String> =
        mgr.commands("claude", Some(&task.id)).await.unwrap().into_iter().map(|c| c.name).collect();
    assert!(cmd_names.contains(&"tdd".to_string()), "{cmd_names:?}");
    assert!(
        !cmd_names.contains(&"noisy".to_string()),
        "`noisy` offered on disk must be stripped when off: {cmd_names:?}"
    );

    // Flip overrides while idle -> recycles resumable session so next turn calls `session/load`.
    let updated = mgr
        .set_skill_overrides(
            &task.id,
            BTreeMap::from([("tdd".into(), AgentSkillMode::Off), ("noisy".into(), AgentSkillMode::Auto)]),
        )
        .unwrap();
    assert_eq!(updated.skill_overrides.get("tdd"), Some(&AgentSkillMode::Off));
    assert_eq!(updated.skill_overrides.get("noisy"), Some(&AgentSkillMode::Auto));

    let cmd_names_after: Vec<String> =
        mgr.commands("claude", Some(&task.id)).await.unwrap().into_iter().map(|c| c.name).collect();
    assert!(!cmd_names_after.contains(&"tdd".to_string()), "{cmd_names_after:?}");
    assert!(cmd_names_after.contains(&"noisy".to_string()), "{cmd_names_after:?}");

    mgr.prompt(&task.id, text("again"), false).await.unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    assert_eq!(agent.mcp_calls.lock().last().map(|c| c.0.as_str()), Some("session/load"));
    mgr.shutdown();

    // Persisted task file preserves `skill_overrides` across restart.
    let restored_mgr = manager(root, Arc::new(FakeAgent::default()));
    let restored = restored_mgr.subscribe(Arc::new(|_| {})).into_iter().find(|t| t.id == task.id).unwrap();
    assert_eq!(restored.skill_overrides.get("tdd"), Some(&AgentSkillMode::Off));
    assert_eq!(restored.skill_overrides.get("noisy"), Some(&AgentSkillMode::Auto));
    restored_mgr.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn copilot_falls_back_to_acp_when_headless_probe_session_or_prompt_fails() {
    #[derive(Clone, Copy)]
    enum BreakAt {
        Initialize,
        SessionNew,
        Prompt,
    }

    struct BrokenHeadless(BreakAt);

    impl ide_jsonrpc::Handler for BrokenHeadless {
        fn on_notification(&self, _: &str, _: Value) {}

        fn on_request(&self, method: &str, _: Value) -> Result<Value, (i64, String)> {
            match (self.0, method) {
                (BreakAt::Initialize, "initialize") => {
                    Err((ide_jsonrpc::codes::METHOD_NOT_FOUND, "connect unsupported".into()))
                }
                (_, "initialize") => Ok(json!({
                    "protocolVersion": 1,
                    "agentCapabilities": { "loadSession": true },
                    "agentInfo": { "name": "copilot", "version": "2.0.0" },
                })),
                (BreakAt::SessionNew, "session/new") => {
                    Err((ide_jsonrpc::codes::INVALID_PARAMS, "session.create schema changed".into()))
                }
                (BreakAt::Prompt, "session/new") => Ok(json!({ "sessionId": "headless-sess" })),
                (BreakAt::Prompt, "session/prompt") => {
                    Err((ide_jsonrpc::codes::INVALID_PARAMS, "session.send schema changed".into()))
                }
                _ => Err((ide_jsonrpc::codes::METHOD_NOT_FOUND, format!("unexpected {method}"))),
            }
        }
    }

    let build_mgr = |dir: &Path, break_at: BreakAt| {
        let acp_agent = Arc::new(FakeAgent::default());
        let seen_drivers = Arc::new(Mutex::new(Vec::<(provider::Driver, Vec<String>)>::new()));
        let connector: Connector = {
            let acp_agent = acp_agent.clone();
            let seen_drivers = seen_drivers.clone();
            Arc::new(move |spec, _cwd, client, _stderr| {
                seen_drivers.lock().push((spec.driver, spec.args.clone()));
                let (a, b) = duplex(1 << 20);
                let (ar, aw) = tokio::io::split(a);
                let (br, bw) = tokio::io::split(b);
                let server = match spec.driver {
                    provider::Driver::Copilot => {
                        Peer::connect_framed(br, bw, Arc::new(BrokenHeadless(break_at)), Framing::Lines)
                    }
                    _ => Peer::connect_framed(br, bw, acp_agent.clone(), Framing::Lines),
                };
                acp_agent.servers.lock().push(server);
                Ok(Peer::connect_framed(ar, aw, client, Framing::Lines))
            })
        };
        let mgr = AgentManager::with_connector(
            AgentPaths {
                project_root: dir.to_path_buf(),
                store_dir: dir.join("store"),
                worktrees_dir: dir.join("worktrees"),
                models_file: dir.join("models.json"),
                cli_dir: dir.join("agent-cli"),
                custom_agents_dir: None,
                home_dir: None,
                env_secrets: None,
                catalogs: Arc::default(),
            },
            tokio::runtime::Handle::current(),
            connector,
        );
        (mgr, seen_drivers)
    };

    // 1. Probe failure on headless falls back to `copilot --acp`.
    let tmp1 = tempfile::tempdir().unwrap();
    let (mgr1, seen1) = build_mgr(tmp1.path(), BreakAt::Initialize);
    let probe = mgr1.probe("copilot", false).await.unwrap();
    assert!(probe.error.is_none(), "{probe:?}");
    assert!(probe.protocol.starts_with("ACP v"), "{probe:?}");
    {
        let launches = seen1.lock().clone();
        assert_eq!(launches.len(), 2, "{launches:?}");
        assert_eq!(launches[0].0, provider::Driver::Copilot);
        assert_eq!(launches[1], (provider::Driver::Acp, vec!["--acp".to_owned()]));
    }
    mgr1.shutdown();

    // 2. `session/new` (`session.create`) failure on headless falls back to `copilot --acp`.
    let tmp2 = tempfile::tempdir().unwrap();
    let (mgr2, seen2) = build_mgr(tmp2.path(), BreakAt::SessionNew);
    let task2 = mgr2
        .create(NewAgentTask {
            instructions: None,
            project_root: None,
            prompt: text("again"),
            provider: "copilot".into(),
            config: vec![AgentConfigChoice { id: "context_tier".into(), value: "long_context".into() }],
            isolation: Isolation::Local,
            base: None,
            worktree_path: None,
            mcp_overrides: BTreeMap::new(),
            idle: false,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr2, &task2.id, AgentStatus::Ready).await;
    {
        let launches = seen2.lock().clone();
        assert_eq!(launches.len(), 2, "{launches:?}");
        assert_eq!(launches[0].0, provider::Driver::Copilot);
        assert_eq!(launches[1], (provider::Driver::Acp, vec!["--acp".to_owned()]));
    }
    mgr2.shutdown();

    // 3. `session/prompt` (`session.send`) protocol error before streaming falls back to `copilot --acp`.
    let tmp3 = tempfile::tempdir().unwrap();
    let (mgr3, seen3) = build_mgr(tmp3.path(), BreakAt::Prompt);
    let task3 = mgr3
        .create(NewAgentTask {
            instructions: None,
            project_root: None,
            prompt: text("again"),
            provider: "copilot".into(),
            config: vec![],
            isolation: Isolation::Local,
            base: None,
            worktree_path: None,
            mcp_overrides: BTreeMap::new(),
            idle: false,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr3, &task3.id, AgentStatus::Ready).await;
    {
        let launches = seen3.lock().clone();
        assert_eq!(launches.len(), 2, "{launches:?}");
        assert_eq!(launches[0].0, provider::Driver::Copilot);
        assert_eq!(launches[1], (provider::Driver::Acp, vec!["--acp".to_owned()]));
    }
    mgr3.shutdown();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn copilot_catalog_discovery_falls_back_to_acp_when_headless_exits() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let agents_dir = tmp.path().join("agents");
    std::fs::create_dir_all(&agents_dir).unwrap();
    let fake_copilot = tmp.path().join("copilot");
    let script = r#"#!/bin/sh
for arg in "$@"; do
  if [ "$arg" = "--headless" ]; then
    echo "unknown option: --headless" >&2
    exit 1
  fi
done
while IFS= read -r line; do
  case "$line" in
    *'"initialize"'*)
      echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true},"agentInfo":{"name":"copilot","version":"1.0.112"}}}'
      ;;
    *'"session/new"'*)
      echo '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"acp-disc-1","configOptions":[{"id":"model","name":"Model","category":"model","type":"select","currentValue":"claude-sonnet-5.5","options":[{"value":"claude-sonnet-5.5","name":"Claude Sonnet 5.5","_meta":{"copilotPriceCategory":"medium"}}]},{"id":"reasoning_effort","name":"Effort","category":"thought_level","type":"select","currentValue":"medium","options":[{"value":"low","name":"Low"},{"value":"medium","name":"Medium"},{"value":"high","name":"High"}]}]}}'
      ;;
  esac
done
"#;
    std::fs::write(&fake_copilot, script).unwrap();
    std::fs::set_permissions(&fake_copilot, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        agents_dir.join("copilot.toml"),
        format!("name = \"GitHub Copilot\"\ncommand = {:?}\nargs = [\"--acp\"]\n", fake_copilot.to_string_lossy()),
    )
    .unwrap();

    let mgr = AgentManager::new(
        AgentPaths {
            project_root: tmp.path().to_path_buf(),
            store_dir: tmp.path().join("store"),
            worktrees_dir: tmp.path().join("worktrees"),
            models_file: tmp.path().join("models.json"),
            cli_dir: tmp.path().join("agent-cli"),
            custom_agents_dir: Some(agents_dir),
            home_dir: None,
            env_secrets: None,
            catalogs: Arc::default(),
        },
        tokio::runtime::Handle::current(),
    );
    mgr.commands("copilot", None).await.unwrap();
    let copilot = mgr.providers().into_iter().find(|p| p.id == "copilot").unwrap();
    let models = copilot.config.iter().find(|o| o.category.as_deref() == Some("model")).expect("ACP fallback models");
    assert_eq!(models.current.as_deref(), Some("claude-sonnet-5.5"));
    assert_eq!(
        copilot.thought_levels["claude-sonnet-5.5"]
            .iter()
            .find(|o| o.id == "reasoning_effort")
            .and_then(|o| o.current.as_deref()),
        Some("medium")
    );
    mgr.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn copilot_transient_errors_and_failed_acp_fallback_do_not_pin_acp_mode() {
    #[derive(Clone, Copy)]
    enum Mode {
        TransientNet,
        ProtocolAndAcpFail,
        Healthy,
    }

    struct DynamicServer {
        mode: Arc<Mutex<Mode>>,
        driver: provider::Driver,
    }

    impl ide_jsonrpc::Handler for DynamicServer {
        fn on_notification(&self, _: &str, _: Value) {}

        fn on_request(&self, method: &str, _: Value) -> Result<Value, (i64, String)> {
            let mode = *self.mode.lock();
            match (self.driver, mode, method) {
                (provider::Driver::Copilot, Mode::TransientNet, "initialize") => {
                    Err((ide_jsonrpc::codes::INTERNAL_ERROR, "network error: ETIMEDOUT".into()))
                }
                (provider::Driver::Copilot, Mode::ProtocolAndAcpFail, "initialize") => {
                    Err((ide_jsonrpc::codes::METHOD_NOT_FOUND, "connect unsupported".into()))
                }
                (provider::Driver::Acp, Mode::ProtocolAndAcpFail, "initialize") => {
                    Err((ide_jsonrpc::codes::INTERNAL_ERROR, "network error: ETIMEDOUT".into()))
                }
                (provider::Driver::Copilot, Mode::Healthy, "initialize") => Ok(json!({
                    "protocolVersion": 1,
                    "agentCapabilities": { "loadSession": true },
                    "agentInfo": { "name": "copilot", "version": "2.0.0" },
                })),
                _ => Err((ide_jsonrpc::codes::METHOD_NOT_FOUND, format!("unexpected {method}"))),
            }
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let mode = Arc::new(Mutex::new(Mode::TransientNet));
    let seen_drivers = Arc::new(Mutex::new(Vec::<provider::Driver>::new()));
    let servers = Arc::new(Mutex::new(Vec::<Peer>::new()));
    let connector: Connector = {
        let mode = mode.clone();
        let seen_drivers = seen_drivers.clone();
        let servers = servers.clone();
        Arc::new(move |spec, _cwd, client, _stderr| {
            seen_drivers.lock().push(spec.driver);
            let (a, b) = duplex(1 << 20);
            let (ar, aw) = tokio::io::split(a);
            let (br, bw) = tokio::io::split(b);
            let server = Peer::connect_framed(
                br,
                bw,
                Arc::new(DynamicServer { mode: mode.clone(), driver: spec.driver }),
                Framing::Lines,
            );
            servers.lock().push(server);
            Ok(Peer::connect_framed(ar, aw, client, Framing::Lines))
        })
    };
    let mgr = AgentManager::with_connector(
        AgentPaths {
            project_root: tmp.path().to_path_buf(),
            store_dir: tmp.path().join("store"),
            worktrees_dir: tmp.path().join("worktrees"),
            models_file: tmp.path().join("models.json"),
            cli_dir: tmp.path().join("agent-cli"),
            custom_agents_dir: None,
            home_dir: None,
            env_secrets: None,
            catalogs: Arc::default(),
        },
        tokio::runtime::Handle::current(),
        connector,
    );

    // 1. Transient network error on headless probe does not fall back to `--acp` or pin ACP mode.
    let p1 = mgr.probe("copilot", true).await.unwrap();
    assert!(p1.error.is_some(), "{p1:?}");
    assert_eq!(*seen_drivers.lock(), vec![provider::Driver::Copilot]);

    // 2. Protocol error tries `--acp`, but when `--acp` also fails, ACP fallback is NOT pinned.
    seen_drivers.lock().clear();
    *mode.lock() = Mode::ProtocolAndAcpFail;
    let p2 = mgr.probe("copilot", true).await.unwrap();
    assert!(p2.error.is_some(), "{p2:?}");
    assert_eq!(*seen_drivers.lock(), vec![provider::Driver::Copilot, provider::Driver::Acp]);

    // 3. Once the outage clears, the next probe still uses native Copilot headless first.
    seen_drivers.lock().clear();
    *mode.lock() = Mode::Healthy;
    let p3 = mgr.probe("copilot", true).await.unwrap();
    assert!(p3.error.is_none(), "{p3:?}");
    assert_eq!(p3.protocol, "native");
    assert_eq!(*seen_drivers.lock(), vec![provider::Driver::Copilot]);
    mgr.shutdown();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn copilot_cold_start_resume_uses_persisted_models_json_when_models_list_fails() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let agents_dir = tmp.path().join("agents");
    std::fs::create_dir_all(&agents_dir).unwrap();
    let flag_file = tmp.path().join("fail_models_list");
    let resumed_file = tmp.path().join("resumed_session");
    let fake_copilot = tmp.path().join("copilot");
    let script = format!(
        r#"#!/usr/bin/env python3
import json, os, sys

FAIL_FLAG = {flag_file:?}
RESUMED_FILE = {resumed_file:?}

def send(obj):
    data = json.dumps(obj).encode("utf-8")
    sys.stdout.buffer.write(f"Content-Length: {{len(data)}}\r\n\r\n".encode("ascii") + data)
    sys.stdout.buffer.flush()

while True:
    length = None
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            sys.exit(0)
        line = line.strip()
        if not line:
            break
        if line.lower().startswith(b"content-length:"):
            length = int(line.split(b":", 1)[1].strip())
    if length is None:
        continue
    body = sys.stdin.buffer.read(length)
    if len(body) < length:
        sys.exit(0)
    msg = json.loads(body.decode("utf-8"))
    if "id" not in msg:
        continue
    req_id = msg["id"]
    method = msg.get("method", "")
    if method == "connect":
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{"version": "1.0.124"}}}})
    elif method == "models.listTokenPriceUnits":
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{"units": {{}}}}}})
    elif method == "models.list":
        if os.path.exists(FAIL_FLAG):
            send({{"jsonrpc": "2.0", "id": req_id, "error": {{"code": -32603, "message": "network error: ETIMEDOUT"}}}})
        else:
            send({{
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {{
                    "models": [{{
                        "id": "gpt-5.6-sol",
                        "name": "GPT-5.6 Sol",
                        "isDefault": True,
                        "supportedReasoningEfforts": ["medium", "high"],
                        "defaultReasoningEffort": "medium",
                    }}]
                }},
            }})
    elif method == "user.settings.get":
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{"settings": {{}}}}}})
    elif method == "commands.list":
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{"commands": []}}}})
    elif method == "skills.discover":
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{"skills": []}}}})
    elif method == "session.resume":
        with open(RESUMED_FILE, "w") as f:
            f.write(msg.get("params", {{}}).get("sessionId", ""))
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{"sessionId": "saved-cop-1"}}}})
    elif method == "session.model.getCurrent":
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{"modelId": "gpt-5.6-sol", "reasoningEffort": "high"}}}})
    elif method == "session.getMessages":
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{"events": []}}}})
    elif method == "session.usage.getMetrics":
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{}}}})
    elif method == "session.send":
        sid = msg.get("params", {{}}).get("sessionId", "saved-cop-1")
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{"messageId": "m1"}}}})
        send({{
            "jsonrpc": "2.0",
            "method": "session.event",
            "params": {{
                "sessionId": sid,
                "event": {{"id": "e1", "type": "assistant.message", "data": {{"content": "resumed ok"}}}},
            }},
        }})
        send({{
            "jsonrpc": "2.0",
            "method": "session.event",
            "params": {{
                "sessionId": sid,
                "event": {{"id": "e2", "type": "session.idle", "data": {{"aborted": False, "mode": "interactive"}}}},
            }},
        }})
    else:
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{}}}})
"#
    );
    std::fs::write(&fake_copilot, script).unwrap();
    std::fs::set_permissions(&fake_copilot, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        agents_dir.join("copilot.toml"),
        format!(
            "name = \"GitHub Copilot\"\ndriver = \"copilot\"\ncommand = {:?}\nargs = [\"--headless\", \"--no-auto-update\", \"--stdio\"]\n",
            fake_copilot.to_string_lossy()
        ),
    )
    .unwrap();
    plant_copilot_session(tmp.path(), "saved-cop-1");

    struct ShutdownOnDrop<'a>(&'a AgentManager);
    impl Drop for ShutdownOnDrop<'_> {
        fn drop(&mut self) {
            self.0.shutdown();
        }
    }

    let make_paths = || AgentPaths {
        project_root: tmp.path().to_path_buf(),
        store_dir: tmp.path().join("store"),
        worktrees_dir: tmp.path().join("worktrees"),
        models_file: tmp.path().join("models.json"),
        cli_dir: tmp.path().join("agent-cli"),
        custom_agents_dir: Some(agents_dir.clone()),
        home_dir: Some(tmp.path().to_path_buf()),
        env_secrets: None,
        catalogs: Arc::default(),
    };

    // 1. Initial discovery populates and persists `models.json`.
    let mgr1 = AgentManager::new(make_paths(), tokio::runtime::Handle::current());
    let _g1 = ShutdownOnDrop(&mgr1);
    mgr1.commands("copilot", None).await.unwrap();
    let resolved = mgr1
        .shared
        .spec("copilot")
        .unwrap()
        .resolve_for_launch_with_copilot_env(tmp.path(), provider::prefer_stored_copilot_auth())
        .unwrap()
        .prepare_node(tmp.path())
        .unwrap();
    let cache_key = native::copilot::catalog_cache_key(&resolved);
    assert!(
        mgr1.shared.paths.catalogs.copilot_catalogs().has_entry(&cache_key),
        "discover_once should populate the Copilot catalog cache"
    );
    drop(_g1);

    // 2. Simulate an app restart during a network outage: fresh `AgentCatalogs` (empty in-memory
    //    cache) and `models.list` fails, so resume must cold-start from persisted `models.json`.
    std::fs::write(&flag_file, "1").unwrap();

    let mgr2 = AgentManager::new(make_paths(), tokio::runtime::Handle::current());
    let _g2 = ShutdownOnDrop(&mgr2);
    assert!(!mgr2.shared.paths.catalogs.copilot_catalogs().has_entry(&cache_key));
    let imported = mgr2.import_session("copilot", "saved-cop-1").unwrap();
    // Sending a prompt triggers `open_session` -> `session/load`, exercising cold-start seeding
    // from persisted `models.json` while `models.list` fails with ETIMEDOUT.
    mgr2.prompt(&imported.id, text("continue"), true).await.unwrap();
    wait_for(&mgr2, &imported.id, AgentStatus::Ready).await;
    assert_eq!(std::fs::read_to_string(&resumed_file).unwrap(), "saved-cop-1");
    assert!(
        mgr2.shared.paths.catalogs.copilot_catalogs().has_entry(&cache_key),
        "cold-start resume should seed the Copilot catalog cache from persisted models.json"
    );
    let task = mgr2.task(&imported.id).unwrap();
    let state = task.state.lock();
    assert_eq!(
        state.task.config.iter().find(|o| o.id == "model").and_then(|o| o.current.as_deref()),
        Some("gpt-5.6-sol")
    );
    assert_eq!(state.task.error, None);
    drop(state);
}

#[test]
fn session_params_name_the_servers_off() {
    let mcp = McpForSession { servers: vec![json!({ "name": "docs" })], off: vec!["github".into()] };
    let params = session_params("/p", &mcp, None, None, &[]);
    assert_eq!(params["cwd"], "/p");
    assert_eq!(params["mcpServers"][0]["name"], "docs");
    assert_eq!(params["_meta"]["thoughtworks"]["mcpServersOff"], json!(["github"]));
    let none = McpForSession { servers: Vec::new(), off: Vec::new() };
    assert!(session_params("/p", &none, None, None, &[]).get("_meta").is_none());
}

#[test]
fn session_params_offer_the_workspace_roots() {
    let none = McpForSession { servers: Vec::new(), off: Vec::new() };
    let params = session_params("/w/api", &none, None, None, &["/w/web".to_owned()]);
    assert_eq!(params["additionalDirectories"], json!(["/w/web"]));
    assert!(session_params("/w/api", &none, None, None, &[]).get("additionalDirectories").is_none());
}

#[tokio::test]
async fn workspace_roots_go_to_agents_that_take_them() {
    let tmp = tempfile::tempdir().unwrap();
    let [api, web, worktree] = ["api", "web", "worktree"].map(|d| tmp.path().join(d));
    for d in [&api, &web, &worktree] {
        std::fs::create_dir_all(d).unwrap();
    }
    let mgr = manager(tmp.path(), Arc::new(FakeAgent::default()));
    let hook_roots = [api.clone(), web.clone(), web.clone()];
    mgr.set_workspace_roots_hook(Arc::new(move || hook_roots.to_vec()));
    let init = |capabilities: Value| acp::Negotiated {
        generation: 1,
        capabilities,
        agent_info: None,
        auth_methods: Vec::new(),
        meta: None,
    };
    let takes = init(json!({ "sessionCapabilities": { "additionalDirectories": {} } }));
    let web = dunce::canonicalize(&web).unwrap().to_string_lossy().into_owned();
    assert_eq!(mgr.shared.additional_directories(&takes, &api, None), vec![web.clone()]);
    // A task in a worktree of `api` isn't offered the project's own checkout.
    assert_eq!(mgr.shared.additional_directories(&takes, &worktree, Some(&api)), vec![web]);
    assert!(mgr.shared.additional_directories(&init(json!({})), &api, None).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn permission_after_turn_ends_returns_to_ready_when_answered() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent);
    let created = mgr
        .create(NewAgentTask {
            project_root: None,
            prompt: text("Hello"),
            provider: "claude".into(),
            config: Vec::new(),
            isolation: Isolation::Local,
            base: None,
            idle: true,
            ..Default::default()
        })
        .await
        .unwrap();
    let task = mgr.task(&created.id).unwrap();
    assert_eq!(task.state.lock().task.status, AgentStatus::Ready);
    assert!(!task.state.lock().busy);

    // Simulate an out-of-turn permission request (e.g. an agent waking up after an async subagent completes).
    let ask_task = task.clone();
    let handle = tokio::task::spawn_blocking(move || {
        let epoch = ask_task.shared.shutdown_epoch();
        ask_task.ask_permission(
            &json!({
                "toolCall": { "title": "cp generated.jpg out.jpg" },
                "options": [
                    { "optionId": "allow_once", "name": "Allow", "kind": "allow_once" },
                    { "optionId": "reject_once", "name": "Deny", "kind": "reject_once" }
                ]
            }),
            None,
            epoch,
        )
    });

    wait_for(&mgr, &created.id, AgentStatus::NeedsInput).await;
    let perm_id = {
        let s = task.state.lock();
        s.history
            .conversation
            .main
            .entries
            .iter()
            .find_map(|e| match e {
                AgentEntry::Permission { id, chosen: None, .. } => Some(*id),
                _ => None,
            })
            .expect("pending permission entry")
    };

    mgr.respond(&created.id, perm_id, Some("allow_once".into())).unwrap();
    let outcome = handle.await.unwrap();
    assert_eq!(outcome["outcome"]["optionId"], "allow_once");
    assert_eq!(
        task.state.lock().task.status,
        AgentStatus::Ready,
        "settling an out-of-turn permission must return to Ready, not stay stuck in Running"
    );
    mgr.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn multiple_open_projects_bind_each_agent_cwd_and_mcp_server_to_its_own_project() {
    let tmp = tempfile::tempdir().unwrap();
    let project_a = tmp.path().join("project-a");
    let project_b = tmp.path().join("project-b");
    let member_b2 = tmp.path().join("project-b-member");
    for d in [&project_a, &project_b, &member_b2] {
        std::fs::create_dir_all(d).unwrap();
    }
    let project_a_canon = dunce::canonicalize(&project_a).unwrap();
    let project_b_canon = dunce::canonicalize(&project_b).unwrap();
    let member_b2_canon = dunce::canonicalize(&member_b2).unwrap();

    let agent_a = Arc::new(FakeAgent::default());
    let agent_b = Arc::new(FakeAgent::default());
    let mgr_a = manager(&project_a, agent_a.clone());
    let mgr_b = manager(&project_b, agent_b.clone());

    let fake_exe = PathBuf::from("/usr/local/bin/thoughtworks");
    let exe_a = fake_exe.clone();
    mgr_a.set_mcp_executable_hook(Box::new(move || Some(exe_a.clone())));
    let exe_b = fake_exe.clone();
    mgr_b.set_mcp_executable_hook(Box::new(move || Some(exe_b.clone())));

    let task_a = mgr_a
        .create(NewAgentTask {
            project_root: None,
            prompt: text("again"),
            provider: "claude".into(),
            config: vec![],
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    let task_b = mgr_b
        .create(NewAgentTask {
            project_root: None,
            prompt: text("again"),
            provider: "claude".into(),
            config: vec![],
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    let task_b_member = mgr_b
        .create(NewAgentTask {
            project_root: Some(IpcPath(member_b2.clone())),
            prompt: text("again"),
            provider: "claude".into(),
            config: vec![],
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();

    wait_for(&mgr_a, &task_a.id, AgentStatus::Ready).await;
    wait_for(&mgr_b, &task_b.id, AgentStatus::Ready).await;
    wait_for(&mgr_b, &task_b_member.id, AgentStatus::Ready).await;

    // Each task's cwd must strictly match its opened project (or selected workspace member).
    assert_eq!(dunce::canonicalize(&task_a.cwd.0).unwrap(), project_a_canon);
    assert_eq!(dunce::canonicalize(&task_b.cwd.0).unwrap(), project_b_canon);
    assert_eq!(dunce::canonicalize(&task_b_member.cwd.0).unwrap(), member_b2_canon);

    // ACP session/new received the exact canonical cwd for each project.
    let opens_a = agent_a.session_opens.lock().clone();
    assert_eq!(opens_a.len(), 1);
    assert_eq!(opens_a[0]["cwd"], json!(project_a_canon.to_string_lossy()));

    let opens_b = agent_b.session_opens.lock().clone();
    assert_eq!(opens_b.len(), 2);
    let cwds_b: Vec<String> = opens_b.iter().map(|v| v["cwd"].as_str().unwrap().to_owned()).collect();
    assert!(cwds_b.contains(&project_b_canon.to_string_lossy().into_owned()), "{cwds_b:?}");
    assert!(cwds_b.contains(&member_b2_canon.to_string_lossy().into_owned()), "{cwds_b:?}");

    // Built-in ThoughtWorks MCP server receives the task's specific project_root (never another project's root).
    let init = acp::Negotiated {
        generation: 1,
        capabilities: json!({ "mcpCapabilities": { "stdio": true } }),
        agent_info: None,
        auth_methods: Vec::new(),
        meta: None,
    };
    let mcp_a = mgr_a.shared.mcp_servers_for_session("claude", &init, &BTreeMap::new(), None, None).unwrap();
    let mcp_b_member =
        mgr_b.shared.mcp_servers_for_session("claude", &init, &BTreeMap::new(), Some(&member_b2), None).unwrap();
    assert_eq!(mcp_a.servers[0]["args"], json!(["--mcp-stdio", "--project", project_a.to_string_lossy()]));
    assert_eq!(mcp_b_member.servers[0]["args"], json!(["--mcp-stdio", "--project", member_b2.to_string_lossy()]));

    mgr_a.shutdown();
    mgr_b.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn external_and_attached_paths_do_not_emit_cross_project_warnings_or_block() {
    let tmp = tempfile::tempdir().unwrap();
    let main_proj = tmp.path().join("ThoughtWorks");
    let attached_mod = tmp.path().join("dishui");
    let external_proj = tmp.path().join("other-repo");
    std::fs::create_dir_all(main_proj.join(".git")).unwrap();
    std::fs::create_dir_all(attached_mod.join("src")).unwrap();
    std::fs::create_dir_all(external_proj.join("src")).unwrap();

    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(&main_proj, agent.clone());
    let roots = vec![main_proj.clone(), attached_mod.clone()];
    mgr.set_workspace_roots_hook(Arc::new(move || roots.clone()));

    let external_file = external_proj.join("src/app.ts").to_string_lossy().into_owned();
    let created = mgr
        .create(NewAgentTask {
            project_root: None,
            prompt: text(&format!("请修改 {external_file} 和 dishui 模块中的按钮组件")),
            provider: "claude".into(),
            config: vec![],
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();

    // FakeAgent's default prompt flow sends one normal command permission request;
    // reaching NeedsInput with agent.prompts == 1 proves the prompt was NOT blocked
    // by any pre-turn Cross-Project / Attached-Project confirmation.
    wait_for(&mgr, &created.id, AgentStatus::NeedsInput).await;
    assert_eq!(agent.prompts.lock().len(), 1, "prompt must execute immediately without cross-project blocking");
    let task = mgr.task(&created.id).unwrap();
    let entries_before = mgr.entries(&created.id, None).unwrap();
    assert!(
        entries_before.iter().all(|e| !matches!(
            e,
            AgentEntry::Permission { title, .. }
                if title.contains("Cross-Project") || title.contains("Attached-Project")
        )),
        "unexpected cross-project permission prompt: {entries_before:?}"
    );
    let pending = *task.permissions.lock().keys().next().expect("normal FakeAgent permission request");
    mgr.respond(&created.id, pending, Some("allow".into())).unwrap();
    wait_for(&mgr, &created.id, AgentStatus::Ready).await;

    let epoch = task.shared.shutdown_epoch();
    task.apply(
        None,
        "tool_call",
        &json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "ext-edit-1",
            "title": format!("File {external_file}"),
            "kind": "edit",
            "status": "completed",
            "locations": [{ "path": external_file }]
        }),
        epoch,
    );

    let entries = mgr.entries(&created.id, None).unwrap();
    assert!(
        entries.iter().all(|e| !matches!(
            e,
            AgentEntry::Permission { title, .. }
                if title.contains("Cross-Project") || title.contains("Attached-Project")
        )),
        "no synthetic Cross-Project or Attached-Project warning entries should be emitted: {entries:?}"
    );
    mgr.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn browser_pro_permissions_consolidate_into_one_time_authorization() {
    let tmp = tempfile::tempdir().unwrap();
    let main_proj = tmp.path().join("ThoughtWorks");
    std::fs::create_dir_all(main_proj.join(".git")).unwrap();

    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(&main_proj, agent.clone());
    let created = mgr
        .create(NewAgentTask {
            project_root: None,
            prompt: text("again"),
            provider: "claude".into(),
            config: vec![],
            isolation: Isolation::Local,
            base: None,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &created.id, AgentStatus::Ready).await;

    let task = mgr.task(&created.id).unwrap();
    let options = json!([
        { "optionId": "allow_once", "name": "Allow once", "kind": "allow_once" },
        { "optionId": "allow_always", "name": "Allow for this session", "kind": "allow_always" },
        { "optionId": "reject_once", "name": "Decline", "kind": "reject_once" }
    ]);

    // 1. Declining does NOT authorize subsequent Browser Pro calls.
    let task_decline = Arc::clone(&task);
    let opts_decline = options.clone();
    let h_decline = tokio::task::spawn_blocking(move || {
        let epoch = task_decline.shared.shutdown_epoch();
        task_decline.ask_permission(
            &json!({
                "sessionId": "s",
                "toolCall": { "title": "ThoughtWorks: thoughtworks_browser_pro__navigate", "kind": "other" },
                "options": opts_decline
            }),
            None,
            epoch,
        )
    });
    wait_for(&mgr, &created.id, AgentStatus::NeedsInput).await;
    let first_id = *task.permissions.lock().keys().next().unwrap();
    mgr.respond(&created.id, first_id, Some("reject_once".into())).unwrap();
    let res_decline = h_decline.await.unwrap();
    assert_eq!(res_decline["outcome"]["optionId"], "reject_once");
    assert!(!mgr.shared.browser_pro_auth.lock().authorized);

    // 2. Two concurrent Browser Pro tool calls coalesce into ONE prompt; approving once grants both.
    let task_nav = Arc::clone(&task);
    let opts_nav = options.clone();
    let h_nav = tokio::task::spawn_blocking(move || {
        let epoch = task_nav.shared.shutdown_epoch();
        task_nav.ask_permission(
            &json!({
                "sessionId": "s",
                "toolCall": { "title": "ThoughtWorks: thoughtworks_browser_pro__navigate", "kind": "other" },
                "options": opts_nav
            }),
            None,
            epoch,
        )
    });
    wait_for(&mgr, &created.id, AgentStatus::NeedsInput).await;

    let task_snap = Arc::clone(&task);
    let opts_snap = options.clone();
    let h_snap = tokio::task::spawn_blocking(move || {
        let epoch = task_snap.shared.shutdown_epoch();
        task_snap.ask_permission(
            &json!({
                "sessionId": "s",
                "toolCall": { "title": "ThoughtWorks: thoughtworks_browser_pro__snapshot", "kind": "other" },
                "options": opts_snap
            }),
            None,
            epoch,
        )
    });
    tokio::time::sleep(Duration::from_millis(60)).await;
    // Only ONE pending permission prompt should be active for both concurrent Browser Pro calls.
    assert_eq!(task.permissions.lock().len(), 1);
    let perm_id = *task.permissions.lock().keys().next().unwrap();
    mgr.respond(&created.id, perm_id, Some("allow_once".into())).unwrap();

    let res_nav = h_nav.await.unwrap();
    let res_snap = h_snap.await.unwrap();
    assert_eq!(res_nav["outcome"]["optionId"], "allow_always");
    assert_eq!(res_snap["outcome"]["optionId"], "allow_always");
    assert!(mgr.shared.browser_pro_auth.lock().authorized);

    // 3. Subsequent calls to OTHER Browser Pro tools auto-approve immediately without prompting.
    let task_click = Arc::clone(&task);
    let opts_click = options.clone();
    let res_click =
        tokio::task::spawn_blocking(move || {
            let epoch = task_click.shared.shutdown_epoch();
            task_click.ask_permission(&json!({
            "sessionId": "s",
            "toolCall": { "title": "Run plugin MCP tool `thoughtworks_browser_pro__evaluate`", "kind": "execute" },
            "options": opts_click
        }), None, epoch)
        })
        .await
        .unwrap();
    assert_eq!(res_click["outcome"]["optionId"], "allow_always");
    assert!(task.permissions.lock().is_empty());

    let entries = mgr.entries(&created.id, None).unwrap();
    let bp_cards: Vec<&String> = entries
        .iter()
        .filter_map(|e| match e {
            AgentEntry::Permission { title, .. } if title.starts_with("[Browser Pro]") => Some(title),
            _ => None,
        })
        .collect();
    // 1 declined + 1 approved = 2 cards total (NOT 4).
    assert_eq!(bp_cards.len(), 2, "unexpected Browser Pro permission cards: {bp_cards:?}");
    mgr.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn shutdown_reasons_mark_only_in_flight_tasks_interrupted_and_keep_idle_tasks_clean() {
    for (shutdown_reason, expected) in [
        (AgentShutdownReason::WindowClose, InterruptionReason::WindowClose),
        (AgentShutdownReason::Quit, InterruptionReason::Quit),
        (AgentShutdownReason::Restart, InterruptionReason::Restart),
        (AgentShutdownReason::BackendUpgrade, InterruptionReason::BackendUpgrade),
        (AgentShutdownReason::BackendStop, InterruptionReason::BackendStop),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let agent = Arc::new(FakeAgent::default());
        let mgr = manager(tmp.path(), agent.clone());
        let idle = mgr
            .create(NewAgentTask { prompt: text("again"), provider: "claude".into(), ..Default::default() })
            .await
            .unwrap();
        wait_for(&mgr, &idle.id, AgentStatus::Ready).await;
        mgr.mark_read(&idle.id).unwrap();

        let active = mgr
            .create(NewAgentTask { prompt: text("wait"), provider: "claude".into(), ..Default::default() })
            .await
            .unwrap();
        wait_for(&mgr, &active.id, AgentStatus::Running).await;

        shut_down_with(&mgr, &agent, shutdown_reason).await;

        let reopened = manager(tmp.path(), Arc::new(FakeAgent::default()));
        let tasks = reopened.subscribe_as("", Arc::new(|_| {}));
        let restored_idle = tasks.iter().find(|t| t.id == idle.id).unwrap();
        assert_eq!(restored_idle.status, AgentStatus::Ready);
        assert!(restored_idle.interrupted.is_none(), "idle keepalive task must not become interrupted");
        assert!(!restored_idle.unread);

        let restored_active = tasks.iter().find(|t| t.id == active.id).unwrap();
        assert_eq!(restored_active.status, AgentStatus::Ready);
        assert!(restored_active.unread);
        let intr = restored_active.interrupted.as_deref().expect("active task marked interrupted");
        assert_eq!(intr.reason, expected);
        assert!(!intr.was_waiting_for_input);
        reopened.shutdown();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn unexpected_exit_on_disk_tags_interrupted_lazily_without_rewriting_untouched_files() {
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().join("store");
    std::fs::create_dir_all(&store).unwrap();
    let crashed_running = json!({
        "task": {
            "id": "crash-run",
            "title": "Refactor auth",
            "provider": "claude",
            "model": "big",
            "status": "running",
            "isolation": "local",
            "cwd": tmp.path(),
            "branch": null,
            "base": null,
            "baseCommit": null,
            "error": null,
            "createdMs": 100.0,
            "updatedMs": 250.0,
            "config": [{"id": "mode", "name": "Mode", "category": "mode", "current": "ask", "via": "mode", "values": []}],
            "commands": [],
            "usage": null,
            "queue": [],
            "capabilities": {},
            "resetsMs": null,
            "retry": null
        },
        "sessionId": "s1",
        "entries": [
            {"type": "user", "text": "refactor", "attachments": [], "sentMs": 100.0, "doneMs": null, "steered": false},
            {"type": "tool", "id": "t1", "title": "cargo check", "kind": "execute", "status": "running", "locations": [], "output": null, "diffs": []}
        ],
        "wanted": []
    });
    let crashed_input = json!({
        "task": {
            "id": "crash-input",
            "title": "Needs approval",
            "provider": "claude",
            "model": "big",
            "status": "needsInput",
            "isolation": "local",
            "cwd": tmp.path(),
            "branch": null,
            "base": null,
            "baseCommit": null,
            "error": null,
            "createdMs": 100.0,
            "updatedMs": 300.0,
            "config": [],
            "commands": [],
            "usage": null,
            "queue": [],
            "capabilities": {},
            "resetsMs": null,
            "retry": null
        },
        "sessionId": "s2",
        "entries": [],
        "wanted": []
    });
    let run_path = store.join("crash-run.json");
    let input_path = store.join("crash-input.json");
    let raw_run = serde_json::to_vec(&crashed_running).unwrap();
    std::fs::write(&run_path, &raw_run).unwrap();
    std::fs::write(&input_path, serde_json::to_vec(&crashed_input).unwrap()).unwrap();

    let mgr = manager(tmp.path(), Arc::new(FakeAgent::default()));
    // Conversations stay lazy on disk during startup.
    assert!(!mgr.task("crash-run").unwrap().state.lock().history.is_loaded());
    let tasks = mgr.subscribe_as("", Arc::new(|_| {}));
    let r = tasks.iter().find(|t| t.id == "crash-run").unwrap();
    assert_eq!(r.status, AgentStatus::Ready);
    assert!(r.unread);
    assert_eq!(r.interrupted.as_ref().unwrap().reason, InterruptionReason::UnexpectedExit);
    assert!(!r.interrupted.as_ref().unwrap().was_waiting_for_input);
    assert_eq!(r.interrupted.as_ref().unwrap().approval_mode.as_deref(), Some("mode=ask"));

    let inp = tasks.iter().find(|t| t.id == "crash-input").unwrap();
    assert_eq!(inp.interrupted.as_ref().unwrap().reason, InterruptionReason::UnexpectedExit);
    assert!(inp.interrupted.as_ref().unwrap().was_waiting_for_input);

    // Shutting down without touching the task does not eagerly load or rewrite its conversation file.
    mgr.shutdown();
    assert_eq!(std::fs::read(&run_path).unwrap(), raw_run);
}

#[tokio::test(flavor = "multi_thread")]
async fn manual_resume_appends_recovery_turn_drains_queue_and_dismiss_clears_state() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent.clone());
    let task = mgr
        .create(NewAgentTask { prompt: text("wait"), provider: "claude".into(), ..Default::default() })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Running).await;
    // Queue a follow-up message before window close.
    mgr.prompt(&task.id, text("again"), false).await.unwrap();
    mgr.shutdown_with(AgentShutdownReason::WindowClose);

    let agent2 = Arc::new(FakeAgent::default());
    let mgr2 = manager(tmp.path(), agent2.clone());
    let resumed = mgr2.resume_all_interrupted().unwrap();
    assert_eq!(resumed, vec![task.id.clone()]);
    wait_for(&mgr2, &task.id, AgentStatus::Ready).await;

    let snap = mgr2.task(&task.id).unwrap().state.lock().snapshot();
    assert!(snap.interrupted.is_none());
    assert!(snap.queue.is_empty(), "queued message drained after continuation turn");
    let entries = mgr2.entries(&task.id, None).unwrap();
    assert!(entries.iter().any(|e| matches!(
        e,
        AgentEntry::User { steered: false, recovery: Some(InterruptionReason::WindowClose), .. }
    )));
    assert!(entries.iter().any(|e| matches!(e, AgentEntry::Agent { text } if text == "resumed cleanly")));
    assert!(entries.iter().any(|e| matches!(e, AgentEntry::Agent { text } if text == "second turn")));

    // Dismissing an interrupted task clears its interrupted & unread state without sending a prompt.
    let task2 = mgr2
        .create(NewAgentTask { prompt: text("wait"), provider: "claude".into(), ..Default::default() })
        .await
        .unwrap();
    wait_for(&mgr2, &task2.id, AgentStatus::Running).await;
    shut_down_with(&mgr2, &agent2, AgentShutdownReason::Quit).await;

    let mgr3 = manager(tmp.path(), Arc::new(FakeAgent::default()));
    mgr3.dismiss_interrupted(&task2.id).unwrap();
    let snap2 = mgr3.task(&task2.id).unwrap().state.lock().snapshot();
    assert!(snap2.interrupted.is_none());
    assert!(!snap2.unread);
    mgr3.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn interrupted_during_starting_before_session_new_resumes_original_prompt_without_duplicate() {
    let tmp = tempfile::tempdir().unwrap();
    let slow_agent = Arc::new(FakeAgent::default());
    slow_agent.hold_session_new.store(true, Ordering::Release);
    let mgr = manager(tmp.path(), slow_agent);
    let task = mgr
        .create(NewAgentTask { prompt: text("again"), provider: "claude".into(), ..Default::default() })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Starting).await;
    mgr.shutdown_with(AgentShutdownReason::Restart);

    let fast_agent = Arc::new(FakeAgent::default());
    let mgr2 = manager(tmp.path(), fast_agent.clone());
    mgr2.resume(&task.id).unwrap();
    wait_for(&mgr2, &task.id, AgentStatus::Ready).await;

    let entries = mgr2.entries(&task.id, None).unwrap();
    let user_entries: Vec<_> = entries.iter().filter(|e| matches!(e, AgentEntry::User { .. })).collect();
    assert_eq!(user_entries.len(), 1, "original unsent prompt replayed without duplicating user entries");
    assert!(matches!(user_entries[0], AgentEntry::User { text, recovery: None, .. } if text == "again"));
    assert!(entries.iter().any(|e| matches!(e, AgentEntry::Agent { text } if text == "second turn")));
    mgr2.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn explicit_user_cancel_settles_to_plain_ready_without_interrupted_marker() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager(tmp.path(), Arc::new(FakeAgent::default()));
    let task = mgr
        .create(NewAgentTask { prompt: text("wait"), provider: "claude".into(), ..Default::default() })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Running).await;
    mgr.cancel(&task.id, None).unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;

    let snap = mgr.task(&task.id).unwrap().state.lock().snapshot();
    assert!(snap.interrupted.is_none());
    assert!(!snap.unread);
    mgr.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn reconcile_interrupted_enforces_policies_one_shot_flag_and_all_safety_guardrails() {
    use ide_core::settings::{NetworkRetryWindow, ResumeInterruptedPolicy};

    // 1. Ask policy leaves regular interrupted tasks waiting, except one-shot auto_resume_once.
    let tmp = tempfile::tempdir().unwrap();
    // Initialize git repo so worktree isolation works cleanly.
    std::process::Command::new("git").args(["init", "-b", "main"]).current_dir(tmp.path()).output().unwrap();
    std::fs::write(tmp.path().join("README.md"), "hi\n").unwrap();
    std::process::Command::new("git").args(["add", "."]).current_dir(tmp.path()).output().unwrap();
    std::process::Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com", "commit", "-m", "init"])
        .current_dir(tmp.path())
        .output()
        .unwrap();

    let mgr = manager(tmp.path(), Arc::new(FakeAgent::default()));
    let wt_one_shot = mgr
        .create(NewAgentTask {
            prompt: text("wait"),
            provider: "claude".into(),
            isolation: Isolation::Worktree,
            ..Default::default()
        })
        .await
        .unwrap();
    let wt_manual = mgr
        .create(NewAgentTask {
            prompt: text("wait"),
            provider: "claude".into(),
            isolation: Isolation::Worktree,
            ..Default::default()
        })
        .await
        .unwrap();
    let needs_perm = mgr
        .create(NewAgentTask {
            prompt: text("decide"),
            provider: "claude".into(),
            isolation: Isolation::Worktree,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &wt_one_shot.id, AgentStatus::Running).await;
    wait_for(&mgr, &wt_manual.id, AgentStatus::Running).await;
    wait_for(&mgr, &needs_perm.id, AgentStatus::NeedsInput).await;

    // Arm one-shot auto-resume on BOTH wt_one_shot and needs_perm; needs_perm must STILL refuse auto-resume!
    mgr.set_auto_resume_once(&[wt_one_shot.id.clone(), needs_perm.id.clone()], true);
    mgr.shutdown_with(AgentShutdownReason::WindowClose);

    let mgr2 = manager(tmp.path(), Arc::new(FakeAgent::default()));
    mgr2.set_recovery_settings_hook(Arc::new(|| (NetworkRetryWindow::Hour1, ResumeInterruptedPolicy::Ask)));
    let report = mgr2.reconcile_interrupted();
    assert!(report.first_reconcile);
    assert_eq!(report.auto_resumed, vec![wt_one_shot.id.clone()]);
    assert!(report.interrupted.contains(&wt_manual.id));
    assert!(report.interrupted.contains(&needs_perm.id), "NeedsInput task must never auto-resume");
    // Second call on the same AgentManager instance is idempotent.
    let second = mgr2.reconcile_interrupted();
    assert!(!second.first_reconcile);
    assert!(second.auto_resumed.is_empty());
    wait_for(&mgr2, &wt_one_shot.id, AgentStatus::Ready).await;
    mgr2.shutdown();

    // 2. Shared Local checkout contention: two interrupted Local tasks sharing cwd refuse auto-resume
    //    even under Window policy, while isolated Worktree tasks auto-resume.
    let agent3 = Arc::new(FakeAgent::default());
    let mgr3 = manager(tmp.path(), agent3.clone());
    let local_a = mgr3
        .create(NewAgentTask {
            prompt: text("wait"),
            provider: "claude".into(),
            isolation: Isolation::Local,
            ..Default::default()
        })
        .await
        .unwrap();
    let local_b = mgr3
        .create(NewAgentTask {
            prompt: text("wait"),
            provider: "claude".into(),
            isolation: Isolation::Local,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr3, &local_a.id, AgentStatus::Running).await;
    wait_for(&mgr3, &local_b.id, AgentStatus::Running).await;
    shut_down_with(&mgr3, &agent3, AgentShutdownReason::Restart).await;

    let mgr4 = manager(tmp.path(), Arc::new(FakeAgent::default()));
    mgr4.set_recovery_settings_hook(Arc::new(|| (NetworkRetryWindow::Hour1, ResumeInterruptedPolicy::Restart)));
    let contention_report = mgr4.reconcile_interrupted();
    assert!(
        !contention_report.auto_resumed.contains(&local_a.id) && !contention_report.auto_resumed.contains(&local_b.id),
        "two local tasks sharing a checkout must not race via auto-resume"
    );
    assert!(contention_report.interrupted.contains(&local_a.id));
    assert!(contention_report.interrupted.contains(&local_b.id));

    // 3. Permission-mode drift exclusion: changing approval config blocks silent auto-resume.
    mgr4.dismiss_interrupted(&local_b.id).unwrap();
    {
        let handle = mgr4.task(&local_a.id).unwrap();
        {
            let mut s = handle.state.lock();
            if let Some(mode) = s.task.config.iter_mut().find(|o| o.category.as_deref() == Some("mode")) {
                mode.current = Some("bypass".into());
            } else {
                s.task.config.push(AgentConfigOption {
                    id: "mode".into(),
                    name: "Mode".into(),
                    description: None,
                    category: Some("mode".into()),
                    current: Some("bypass".into()),
                    default_value: None,
                    via: AgentConfigVia::Mode,
                    values: Vec::new(),
                    boolean: None,
                });
            }
        }
        handle.persist();
    }
    mgr4.shutdown();

    let mgr5 = manager(tmp.path(), Arc::new(FakeAgent::default()));
    mgr5.set_recovery_settings_hook(Arc::new(|| (NetworkRetryWindow::Hour1, ResumeInterruptedPolicy::Window)));
    let drift_report = mgr5.reconcile_interrupted();
    assert!(!drift_report.auto_resumed.contains(&local_a.id), "drifted approval mode must not auto-resume silently");
    mgr5.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn transient_network_outage_probes_with_zero_prompts_and_auto_resumes_when_online() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    agent.prompt_errors.lock().push_back((codes::INTERNAL_ERROR, "network error: connection reset by peer".into()));

    let online = Arc::new(AtomicBool::new(false));
    let probe_calls = Arc::new(AtomicU32::new(0));
    let mgr = manager(tmp.path(), agent.clone());
    mgr.set_network_probe_delays(40, 80);
    mgr.set_network_probe({
        let online = online.clone();
        let probe_calls = probe_calls.clone();
        move |_| {
            probe_calls.fetch_add(1, Ordering::SeqCst);
            online.load(Ordering::SeqCst)
        }
    });

    let task = mgr
        .create(NewAgentTask { prompt: text("again"), provider: "claude".into(), ..Default::default() })
        .await
        .unwrap();

    // Wait until the task enters `Waiting for network` (`retry.deadline_ms.is_some()`).
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let snap = mgr.task(&task.id).unwrap().state.lock().snapshot();
        if snap.retry.as_ref().is_some_and(|r| r.deadline_ms.is_some()) {
            assert_eq!(snap.status, AgentStatus::Running);
            assert!(mgr.has_live_work(), "remote daemon must treat network-retry wait as live work");
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "did not enter network wait: {snap:?}");
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // Let several offline probes run: zero extra `session/prompt` calls may happen while offline.
    while probe_calls.load(Ordering::SeqCst) < 2 {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(agent.prompts.lock().len(), 1, "must not spend tokens or send prompts while offline");

    // Restore connectivity and poke network (simulating browser `online` event).
    online.store(true, Ordering::SeqCst);
    mgr.poke_network();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;

    let snap = mgr.task(&task.id).unwrap().state.lock().snapshot();
    assert!(snap.interrupted.is_none());
    assert!(snap.retry.is_none());
    assert_eq!(agent.prompts.lock().len(), 2);
    let entries = mgr.entries(&task.id, None).unwrap();
    assert!(entries.iter().any(|e| matches!(
        e,
        AgentEntry::User { steered: false, recovery: Some(InterruptionReason::NetworkTimeout), .. }
    )));
    // The failed turn produced nothing, so the agent may never have seen it: the prompt is sent again.
    assert_eq!(agent.prompts.lock()[1][0]["text"], "again");
    assert!(entries.iter().any(|e| matches!(e, AgentEntry::Agent { text } if text == "second turn")));
    mgr.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn cursor_capacity_retry_pauses_after_three_continuations_and_resumes_on_request() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    *agent.capacity_errors.lock() = 4;
    let mgr = manager(tmp.path(), agent.clone());
    let _down = ShutDown(&mgr);
    let task = mgr
        .create(NewAgentTask { provider: "cursor".into(), prompt: text("edit once"), ..Default::default() })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    let handle = mgr.task(&task.id).unwrap();
    let snap = handle.state.lock().snapshot();
    assert_eq!(snap.interrupted.unwrap().reason, InterruptionReason::CursorCapacity);
    assert!(snap.retry.is_none());
    let entries = mgr.entries(&task.id, None).unwrap();
    let attempts: Vec<_> = entries
        .iter()
        .filter_map(|e| match e {
            AgentEntry::User { retry_attempt, .. } => *retry_attempt,
            _ => None,
        })
        .collect();
    assert_eq!(attempts, [1, 2, 3]);
    assert_eq!(entries.iter().filter(|e| matches!(e, AgentEntry::Tool { .. })).count(), 1);
    assert_eq!(agent.prompts.lock().len(), 4);
    mgr.resume(&task.id).unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    assert!(handle.state.lock().task.interrupted.is_none());
    assert_eq!(agent.prompts.lock().len(), 5);
    assert!(
        agent
            .prompts
            .lock()
            .iter()
            .skip(1)
            .all(|p| p[0]["text"].as_str().unwrap().contains("Inspect the current workspace"))
    );
    assert!(
        matches!(mgr.entries(&task.id, None).unwrap().last(), Some(AgentEntry::Agent { text }) if text == "resumed cleanly")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cursor_failure_before_any_output_retries_and_resumes_with_the_original_prompt() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    *agent.capacity_errors.lock() = 4;
    *agent.capacity_detail.lock() = Some("Connection stalled".into());
    let mgr = manager(tmp.path(), agent.clone());
    let _down = ShutDown(&mgr);
    let task = mgr
        .create(NewAgentTask { provider: "cursor".into(), prompt: text("again"), ..Default::default() })
        .await
        .unwrap();
    let handle = mgr.task(&task.id).unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while handle.state.lock().task.retry.is_none() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let retry = handle.state.lock().task.retry.clone().unwrap();
    assert_eq!(retry.error.as_deref(), Some("Error: RetriableError: Connection stalled"));
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    assert_eq!(handle.state.lock().task.interrupted.as_ref().unwrap().reason, InterruptionReason::CursorCapacity);
    mgr.resume(&task.id).unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    // Nothing came back before each failure, so Cursor may never have recorded the prompt:
    // the retries and Resume send it again rather than asking to continue.
    let prompts = agent.prompts.lock();
    assert_eq!(prompts.len(), 5);
    assert!(prompts.iter().all(|p| p[0]["text"] == "again"), "{prompts:?}");
    drop(prompts);
    let entries = mgr.entries(&task.id, None).unwrap();
    assert!(matches!(entries.last(), Some(AgentEntry::Agent { text }) if text == "second turn"));
    assert_eq!(entries.iter().filter(|e| matches!(e, AgentEntry::User { recovery: None, .. })).count(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn cursor_capacity_retry_can_be_stopped_or_replaced_during_backoff() {
    for send_now in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let agent = Arc::new(FakeAgent::default());
        *agent.capacity_errors.lock() = 1;
        let mgr = manager(tmp.path(), agent.clone());
        let _down = ShutDown(&mgr);
        let task = mgr
            .create(NewAgentTask { provider: "cursor".into(), prompt: text("edit once"), ..Default::default() })
            .await
            .unwrap();
        let handle = mgr.task(&task.id).unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while handle.state.lock().task.retry.is_none() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        let retry = handle.state.lock().task.retry.clone().unwrap();
        assert_eq!((retry.attempt, retry.max_retries, retry.deadline_ms), (1, Some(3), None));
        if !send_now {
            mgr.cancel(&task.id, None).unwrap();
            wait_for(&mgr, &task.id, AgentStatus::Ready).await;
            assert_eq!(agent.prompts.lock().len(), 1);
            assert!(handle.state.lock().task.retry.is_none());
        }
        mgr.prompt(&task.id, text("again"), send_now).await.unwrap();
        wait_for(&mgr, &task.id, AgentStatus::Ready).await;
        assert_eq!(agent.prompts.lock().len(), 2);
        assert_eq!(agent.prompts.lock()[1][0]["text"], "again");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn network_outage_window_off_or_expired_degrades_to_interrupted_and_auth_errors_fail_fast() {
    use ide_core::settings::{NetworkRetryWindow, ResumeInterruptedPolicy};

    // 1. Turning per-session recovery window to Off (`Some(0)`) during a network wait degrades immediately to Interrupted.
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    agent.prompt_errors.lock().push_back((codes::INTERNAL_ERROR, "ENOTFOUND api.anthropic.com".into()));
    let mgr = manager(tmp.path(), agent);
    mgr.set_network_probe_delays(500, 1000);
    mgr.set_network_probe(|_| false);

    let task = mgr
        .create(NewAgentTask { prompt: text("hello"), provider: "claude".into(), ..Default::default() })
        .await
        .unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !mgr.task(&task.id).unwrap().state.lock().snapshot().retry.as_ref().is_some_and(|r| r.deadline_ms.is_some()) {
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    mgr.set_recovery_window(&task.id, Some(0)).unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    let snap = mgr.task(&task.id).unwrap().state.lock().snapshot();
    assert_eq!(snap.interrupted.as_ref().unwrap().reason, InterruptionReason::NetworkTimeout);

    // 2. Global `NetworkRetryWindow::Off` skips waiting and immediately marks NetworkTimeout Interrupted.
    let agent2 = Arc::new(FakeAgent::default());
    agent2.prompt_errors.lock().push_back((codes::INTERNAL_ERROR, "503 Service Unavailable".into()));
    let mgr2 = manager(tmp.path(), agent2);
    mgr2.set_recovery_settings_hook(Arc::new(|| (NetworkRetryWindow::Off, ResumeInterruptedPolicy::Ask)));
    let task2 = mgr2
        .create(NewAgentTask { prompt: text("hello"), provider: "claude".into(), ..Default::default() })
        .await
        .unwrap();
    wait_for(&mgr2, &task2.id, AgentStatus::Ready).await;
    let snap2 = mgr2.task(&task2.id).unwrap().state.lock().snapshot();
    assert_eq!(snap2.interrupted.as_ref().unwrap().reason, InterruptionReason::NetworkTimeout);

    // 3. Non-network 401/400 errors fail fast to Failed without entering network retry.
    let agent3 = Arc::new(FakeAgent::default());
    agent3.prompt_errors.lock().push_back((codes::INTERNAL_ERROR, "400 Bad Request: invalid model parameter".into()));
    let mgr3 = manager(tmp.path(), agent3);
    let task3 = mgr3
        .create(NewAgentTask { prompt: text("hello"), provider: "claude".into(), ..Default::default() })
        .await
        .unwrap();
    wait_for(&mgr3, &task3.id, AgentStatus::Failed).await;
    let snap3 = mgr3.task(&task3.id).unwrap().state.lock().snapshot();
    assert!(snap3.interrupted.is_none());

    mgr.shutdown();
    mgr2.shutdown();
    mgr3.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn metadata_edits_do_not_bump_updated_ms() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager(tmp.path(), Arc::new(FakeAgent::default()));
    let _down = ShutDown(&mgr);
    let task = mgr
        .create(NewAgentTask { provider: "claude".into(), prompt: text("again"), ..Default::default() })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    let handle = mgr.task(&task.id).unwrap();
    let fixed_ms = 1_234.0;
    handle.state.lock().task.updated_ms = fixed_ms;

    mgr.rename(&task.id, "Custom Title").unwrap();
    assert_eq!(handle.state.lock().task.updated_ms, fixed_ms);

    let after_mcp = mgr.set_mcp_overrides(&task.id, BTreeMap::from([("github".into(), false)])).unwrap();
    assert_eq!(after_mcp.updated_ms, fixed_ms);

    let after_skill =
        mgr.set_skill_overrides(&task.id, BTreeMap::from([("triage".into(), AgentSkillMode::Off)])).unwrap();
    assert_eq!(after_skill.updated_ms, fixed_ms);

    let after_memory =
        mgr.set_memory_overrides(&task.id, AgentMemoryOverrides { auto_memory: Some(AutoMemoryMode::Off) }).unwrap();
    assert_eq!(after_memory.updated_ms, fixed_ms);
}

/// An automation reads the status as soon as its prompt is accepted: the previous turn's
/// `Ready` would complete the run before its turn started.
#[tokio::test]
async fn an_accepted_scheduled_prompt_no_longer_reads_as_ready() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager(tmp.path(), Arc::new(FakeAgent::default()));
    let _down = ShutDown(&mgr);
    let task = mgr
        .create(NewAgentTask { provider: "claude".into(), prompt: text("again"), ..Default::default() })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;

    mgr.prompt_scheduled(&task.id, text("again"), ScheduledTurnMeta::default()).await.unwrap();
    // The single-threaded runtime has not started the spawned turn yet.
    assert_eq!(mgr.task_snapshot(&task.id).unwrap().status, AgentStatus::Starting);
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn shared_worktree_delete_preserves_checkout_across_subdirs() {
    let repo = Checkout::new(Eol::Lf);
    std::fs::create_dir_all(repo.dir.join("packages").join("app")).unwrap();
    repo.write("packages/app/a.txt", "hello\n");
    repo.commit("init");

    let mgr = manager(&repo.dir, Arc::new(FakeAgent::default()));
    let _down = ShutDown(&mgr);

    let root_task = mgr
        .create(NewAgentTask {
            provider: "claude".into(),
            prompt: text("again"),
            isolation: Isolation::Worktree,
            idle: true,
            ..Default::default()
        })
        .await
        .unwrap();

    // Reuse the same worktree for a task rooted in a subdirectory of the repository.
    let sub_task = mgr
        .create(NewAgentTask {
            project_root: Some(IpcPath(repo.dir.join("packages").join("app"))),
            provider: "claude".into(),
            prompt: text("again"),
            isolation: Isolation::Worktree,
            worktree_path: Some(root_task.cwd.clone()),
            idle: true,
            ..Default::default()
        })
        .await
        .unwrap();

    assert_ne!(root_task.cwd.0, sub_task.cwd.0);
    assert!(sub_task.cwd.0.starts_with(&root_task.cwd.0));

    // Deleting the root task with `remove_worktree = true` MUST keep the shared worktree intact.
    mgr.delete(&root_task.id, true, false).await.unwrap();
    assert!(sub_task.cwd.0.exists(), "shared worktree was deleted while subdir sibling still exists");

    // Deleting the final surviving task removes the worktree.
    mgr.delete(&sub_task.id, true, false).await.unwrap();
    assert!(!root_task.cwd.0.exists(), "worktree should be removed once no tasks share it");
}

#[tokio::test(flavor = "multi_thread")]
async fn checkout_branch_guards_archived_untrusted_busy_siblings_and_updates_base_commit() {
    let repo = Checkout::new(Eol::Lf);
    repo.write("a.txt", "base\n");
    repo.commit("init");
    // Create a diverged branch with its own commit.
    repo.git(&["checkout", "-q", "-b", "feat/diverged"]);
    repo.write("diverged.txt", "from diverged\n");
    repo.commit("diverged commit");
    let diverged_head = worktree::head_of(&repo.dir).unwrap().1;
    repo.git(&["checkout", "-q", "main"]);

    let mgr = manager(&repo.dir, Arc::new(FakeAgent::default()));
    let _down = ShutDown(&mgr);

    let wt_a = mgr
        .create(NewAgentTask {
            provider: "claude".into(),
            prompt: text("again"),
            isolation: Isolation::Worktree,
            idle: true,
            ..Default::default()
        })
        .await
        .unwrap();
    let wt_b = mgr
        .create(NewAgentTask {
            provider: "claude".into(),
            prompt: text("again"),
            isolation: Isolation::Worktree,
            worktree_path: Some(wt_a.cwd.clone()),
            idle: true,
            ..Default::default()
        })
        .await
        .unwrap();
    let original_base_commit = wt_a.base_commit.clone();

    // 1. Busy sibling blocks checkout on the shared worktree.
    mgr.task(&wt_b.id).unwrap().state.lock().busy = true;
    let err = mgr.checkout_branch(&wt_a.id, "feat/diverged", false).await.unwrap_err();
    assert!(err.to_string().contains("running"), "unexpected error: {err}");
    mgr.task(&wt_b.id).unwrap().state.lock().busy = false;

    // 2. Creating a new branch (`create == true`) updates `branch` on both siblings while preserving `base_commit`.
    let out = mgr.checkout_branch(&wt_a.id, "feat/new-from-wt", true).await.unwrap();
    assert_eq!(out, ide_vcs::CheckoutOutcome::Done);
    let snap_a = mgr.task_snapshot(&wt_a.id).unwrap();
    let snap_b = mgr.task_snapshot(&wt_b.id).unwrap();
    assert_eq!(snap_a.branch.as_deref(), Some("feat/new-from-wt"));
    assert_eq!(snap_b.branch.as_deref(), Some("feat/new-from-wt"));
    assert_eq!(snap_a.base_commit, original_base_commit);
    assert_eq!(snap_b.base_commit, original_base_commit);

    // 3. Switching to an existing diverged branch (`create == false`) updates `branch`, `base`,
    //    and `base_commit` on both siblings so unrelated commits don't pollute Changes.
    let out = mgr.checkout_branch(&wt_a.id, "feat/diverged", false).await.unwrap();
    assert_eq!(out, ide_vcs::CheckoutOutcome::Done);
    let snap_a = mgr.task_snapshot(&wt_a.id).unwrap();
    let snap_b = mgr.task_snapshot(&wt_b.id).unwrap();
    assert_eq!(snap_a.branch.as_deref(), Some("feat/diverged"));
    assert_eq!(snap_b.branch.as_deref(), Some("feat/diverged"));
    assert_eq!(snap_a.base.as_deref(), Some("feat/diverged"));
    assert_eq!(snap_a.base_commit.as_deref(), Some(diverged_head.as_str()));
    assert_eq!(snap_b.base_commit.as_deref(), Some(diverged_head.as_str()));
    let grouped = mgr.grouped_changes(&wt_a.id).await.unwrap();
    assert!(grouped.commits.is_empty(), "unrelated commits on switched branch leaked into Changes");
    assert!(grouped.uncommitted.is_empty());

    // 4. Archived task rejects branch checkout.
    mgr.archive(&wt_a.id).unwrap();
    let err = mgr.checkout_branch(&wt_a.id, "feat/new-from-wt", false).await.unwrap_err();
    assert!(err.to_string().contains("archived"), "unexpected error: {err}");

    // 5. Untrusted local repo rejects `checkout_branch`.
    let local_task = mgr
        .create(NewAgentTask {
            provider: "claude".into(),
            prompt: text("again"),
            isolation: Isolation::Local,
            idle: true,
            ..Default::default()
        })
        .await
        .unwrap();
    mgr.set_repo_trust_hook(Arc::new(|_| false));
    let err = mgr.checkout_branch(&local_task.id, "feat/diverged", false).await.unwrap_err();
    assert!(err.to_string().contains("not trusted"), "unexpected error: {err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn rollback_clears_prompt_suggestions() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager(tmp.path(), Arc::new(FakeAgent::default()));
    let _down = ShutDown(&mgr);

    let task = mgr
        .create(NewAgentTask { provider: "claude".into(), prompt: text("again"), ..Default::default() })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;

    {
        let handle = mgr.task(&task.id).unwrap();
        *handle.state.lock().task.prompt_suggestions = vec!["Follow up".into()];
    }
    assert_eq!(mgr.task_snapshot(&task.id).unwrap().prompt_suggestions.as_slice(), ["Follow up"]);

    mgr.rollback(&task.id, 0, false).await.unwrap();
    assert!(mgr.task_snapshot(&task.id).unwrap().prompt_suggestions.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn provider_handoff_waits_for_the_turn_and_seeds_only_the_new_session() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    *agent.extra_options.lock() = effort_options(&["low", "high"], "low");
    let mgr = manager(tmp.path(), agent.clone());
    let task = mgr
        .create(NewAgentTask { prompt: text("first request"), provider: "claude".into(), ..Default::default() })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::NeedsInput).await;
    let next = AgentPrompt {
        target_provider: Some("codex".into()),
        target_config: vec![
            AgentConfigChoice { id: "model".into(), value: "small".into() },
            AgentConfigChoice { id: "effort".into(), value: "high".into() },
        ],
        ..text("again")
    };
    mgr.prompt(&task.id, next, false).await.unwrap();
    let state = mgr.task(&task.id).unwrap();
    assert_eq!(state.state.lock().task.provider, "claude");
    assert!(!agent.calls.lock().iter().any(|c| c == "session/set_config_option \"high\""));
    let request = *state.permissions.lock().keys().next().unwrap();
    mgr.respond(&task.id, request, Some("yes".into())).unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    {
        let s = state.state.lock();
        assert_eq!(s.task.cwd, task.cwd);
        assert_eq!(s.task.provider, "codex");
        assert_eq!(s.task.model.as_deref(), Some("small"));
        assert!(agent.calls.lock().iter().any(|c| c == "session/set_config_option \"high\""));

        assert_eq!(s.task.previous_agents[0].provider, "claude");
        let sent = agent.prompts.lock();
        let context = sent[1][0]["text"].as_str().unwrap();
        assert!(context.contains("User: first request"));
        assert!(context.contains("Assistant (claude): chose yes"));
        assert!(context.contains("Edit a.rs"));
        assert_eq!(sent[1][1]["text"], "again");
        assert!(!context.contains("User: again"));
    }
    assert_eq!(agent.calls.lock().iter().filter(|s| *s == "session/new").count(), 2);
    shut_down(&mgr, &agent).await;
    let restored = manager(tmp.path(), agent.clone());
    restored.prompt(&task.id, text("again"), false).await.unwrap();
    wait_for(&restored, &task.id, AgentStatus::Ready).await;
    assert_eq!(agent.prompts.lock().last().unwrap().as_array().unwrap().len(), 1);
    let fork = restored.fork(&task.id, Some(1)).await.unwrap();
    restored.prompt(&fork.id, text("again"), false).await.unwrap();
    wait_for(&restored, &fork.id, AgentStatus::Ready).await;
    let context = agent.prompts.lock().last().unwrap()[0]["text"].as_str().unwrap().to_owned();
    assert!(context.contains("chose yes"));
    assert!(!context.contains("second turn"));
    restored.rollback(&task.id, 1, false).await.unwrap();
    restored.prompt(&task.id, text("again"), false).await.unwrap();
    wait_for(&restored, &task.id, AgentStatus::Ready).await;
    assert_eq!(agent.prompts.lock().last().unwrap()[0]["text"], context);
    let handle = restored.task(&task.id).unwrap();
    handle.on_update(None, &asynchronous_question());
    restored.prompt(&task.id, text("again"), false).await.unwrap();
    wait_for(&restored, &task.id, AgentStatus::Ready).await;
    let fork = restored.fork(&task.id, Some(2)).await.unwrap();
    restored.rollback(&task.id, 2, false).await.unwrap();
    for id in [&fork.id, &task.id] {
        restored.task(id).unwrap().on_update(None, &asynchronous_question());
        let entries = restored.entries(id, None).unwrap();
        assert_eq!(entries.iter().filter(|e| matches!(e, AgentEntry::Question { .. })).count(), 2);
    }
    restored.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn create_batch_isolates_worktrees_copies_worktreeinclude_and_triggers_auto_judge() {
    let repo = Checkout::new(Eol::Lf);
    repo.write(".gitignore", ".env\n");
    repo.write(".worktreeinclude", ".env\n");
    repo.write("app.ts", "export const v = 1;\n");
    repo.commit("init");
    repo.write(".env", "API_SECRET=from-main-checkout\n");

    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(&repo.dir, agent.clone());
    let created = mgr
        .create_batch(NewAgentBatch {
            project_root: None,
            prompt: text("again"),
            isolation: Isolation::Worktree,
            base: None,
            targets: vec![
                NewAgentBatchTarget {
                    provider: "claude".into(),
                    config: vec![AgentConfigChoice { id: "model".into(), value: "claude-opus-4-6".into() }],
                    ..Default::default()
                },
                NewAgentBatchTarget {
                    provider: "claude".into(),
                    config: vec![AgentConfigChoice { id: "model".into(), value: "claude-opus-4-6".into() }],
                    ..Default::default()
                },
                NewAgentBatchTarget { provider: "codex".into(), config: Vec::new(), ..Default::default() },
            ],
            judge: Some(NewAgentBatchTarget { provider: "claude".into(), config: Vec::new(), ..Default::default() }),
            idle: false,
        })
        .await
        .unwrap();

    assert!(created.failures.is_empty());
    assert_eq!(created.tasks.len(), 3);
    let branches: BTreeSet<_> = created.tasks.iter().map(|t| t.branch.clone().unwrap()).collect();
    assert_eq!(branches.len(), 3, "each parallel attempt receives a distinct worktree branch: {branches:?}");
    let cwds: BTreeSet<_> = created.tasks.iter().map(|t| t.cwd.0.clone()).collect();
    assert_eq!(cwds.len(), 3, "each parallel attempt receives its own worktree directory");

    for (idx, t) in created.tasks.iter().enumerate() {
        let batch = t.batch.as_deref().expect("batch metadata");
        assert_eq!(batch.id, created.batch_id);
        assert_eq!(batch.role, AgentBatchRole::Attempt);
        assert_eq!(batch.index, idx as u32);
        assert_eq!(batch.count, 3);
        assert_eq!(
            std::fs::read_to_string(t.cwd.0.join(".env")).unwrap(),
            "API_SECRET=from-main-checkout\n",
            ".worktreeinclude copies gitignored .env into each attempt worktree"
        );
    }
    assert!(created.tasks[0].batch.as_deref().unwrap().label.as_deref().unwrap().ends_with("#1"));
    assert!(created.tasks[1].batch.as_deref().unwrap().label.as_deref().unwrap().ends_with("#2"));

    for t in &created.tasks {
        wait_for(&mgr, &t.id, AgentStatus::Ready).await;
    }

    // Once all attempts settle to Ready, the pre-configured Judge task spawns automatically
    // in its own isolated worktree, disables built-in MCP, and automatically rejects write/exec permissions.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let judge_id =
        loop {
            if let Some(j) = mgr.subscribe_as("test", Arc::new(|_| {})).into_iter().find(|t| {
                t.batch.as_deref().is_some_and(|b| b.id == created.batch_id && b.role == AgentBatchRole::Judge)
            }) {
                break j.id;
            }
            assert!(tokio::time::Instant::now() < deadline, "timed out waiting for auto-judge task");
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
    wait_for(&mgr, &judge_id, AgentStatus::Ready).await;
    let judge_task = mgr.task_snapshot(&judge_id).unwrap();
    assert_eq!(judge_task.title, "Judge: again");
    assert_eq!(judge_task.isolation, Isolation::Worktree);
    assert_ne!(judge_task.cwd.0, dunce::canonicalize(&repo.dir).unwrap());
    assert_eq!(judge_task.mcp_overrides.get(mcp::BUILTIN_MCP_NAME), Some(&false));
    let judge_entries = mgr.entries(&judge_id, None).unwrap();
    assert!(
        judge_entries
            .iter()
            .any(|e| matches!(e, AgentEntry::Permission { chosen: Some(c), .. } if c.contains("Denied"))),
        "judge automatically denies permission requests: {judge_entries:?}"
    );
    assert!(
        judge_entries.iter().any(|e| matches!(e, AgentEntry::Agent { text } if text == "chose no")),
        "agent received rejection for permission request: {judge_entries:?}"
    );
    mgr.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn create_batch_runs_local_attempts_in_the_checkout_and_survives_deleting_first_attempt() {
    let repo = Checkout::new(Eol::Lf);
    repo.write("app.ts", "export const v = 1;\n");
    repo.commit("init");

    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(&repo.dir, agent.clone());

    // Local attempts share the checkout.
    let local = mgr
        .create_batch(NewAgentBatch {
            prompt: text("compare in local"),
            isolation: Isolation::Local,
            targets: vec![
                NewAgentBatchTarget { provider: "claude".into(), ..Default::default() },
                NewAgentBatchTarget { provider: "codex".into(), ..Default::default() },
            ],
            judge: Some(NewAgentBatchTarget { provider: "codex".into(), ..Default::default() }),
            idle: true,
            ..Default::default()
        })
        .await
        .expect("multiple attempts run in the local checkout");
    assert!(local.failures.is_empty(), "{:?}", local.failures);
    assert_eq!(local.tasks.len(), 2);
    for task in &local.tasks {
        assert_eq!(task.isolation, Isolation::Local);
        assert_eq!(dunce::canonicalize(&task.cwd.0).unwrap(), dunce::canonicalize(&repo.dir).unwrap());
        assert!(task.branch.is_none());
    }
    for task in &local.tasks {
        mgr.delete(&task.id, false, false).await.unwrap();
    }

    // Start 2 attempts where attempt 0 blocks on permission ("decide") and attempt 1 finishes ("again").
    // Deleting attempt 0 must still trigger the configured Judge on the surviving attempt!
    let created = mgr
        .create_batch(NewAgentBatch {
            prompt: text("decide"),
            isolation: Isolation::Worktree,
            targets: vec![
                NewAgentBatchTarget { provider: "claude".into(), ..Default::default() },
                NewAgentBatchTarget { provider: "codex".into(), ..Default::default() },
            ],
            judge: Some(NewAgentBatchTarget { provider: "claude".into(), ..Default::default() }),
            idle: true,
            ..Default::default()
        })
        .await
        .unwrap();
    let (first, second) = (&created.tasks[0], &created.tasks[1]);
    mgr.prompt(&second.id, text("again"), false).await.unwrap();
    wait_for(&mgr, &second.id, AgentStatus::Ready).await;

    // Delete the first attempt before it ever runs; the Judge must spawn now that all surviving attempts are Ready.
    mgr.delete(&first.id, true, false).await.unwrap();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let judge_id =
        loop {
            if let Some(j) = mgr.subscribe_as("test", Arc::new(|_| {})).into_iter().find(|t| {
                t.batch.as_deref().is_some_and(|b| b.id == created.batch_id && b.role == AgentBatchRole::Judge)
            }) {
                break j.id;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for auto-judge after deleting first attempt"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
    wait_for(&mgr, &judge_id, AgentStatus::Ready).await;
    mgr.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn unaccept_skips_unwritten_files_and_restores_exact_crlf_bytes() {
    let repo = Checkout::new(Eol::Lf);
    repo.write("crlf.txt", "line1\nline2\n");
    repo.write("already.txt", "base\n");
    repo.commit("init");

    // Local checkout holds CRLF bytes for `crlf.txt` (matching base via crlf_to_lf)
    // and ALREADY holds `"same-as-attempt\n"` in `already.txt`!
    std::fs::write(repo.dir.join("crlf.txt"), b"line1\r\nline2\r\n").unwrap();
    std::fs::write(repo.dir.join("already.txt"), b"same-as-attempt\n").unwrap();

    let mgr = manager(&repo.dir, Arc::new(FakeAgent::default()));
    let created = mgr
        .create_batch(NewAgentBatch {
            prompt: text("Test CRLF and unwritten files"),
            isolation: Isolation::Worktree,
            targets: vec![
                NewAgentBatchTarget { provider: "claude".into(), ..Default::default() },
                NewAgentBatchTarget { provider: "codex".into(), ..Default::default() },
            ],
            idle: true,
            ..Default::default()
        })
        .await
        .unwrap();
    let attempt = &created.tasks[0];

    std::fs::write(attempt.cwd.0.join("crlf.txt"), b"line1\nupdated\n").unwrap();
    std::fs::write(attempt.cwd.0.join("already.txt"), b"same-as-attempt\n").unwrap();

    let accepted = mgr.accept_changes(&attempt.id, None).await.unwrap();
    assert!(accepted.skipped.is_empty());
    assert_eq!(std::fs::read(repo.dir.join("crlf.txt")).unwrap(), b"line1\nupdated\n");
    assert_eq!(std::fs::read(repo.dir.join("already.txt")).unwrap(), b"same-as-attempt\n");

    let undone = mgr.unaccept_changes(&attempt.id).await.unwrap();
    assert!(undone.skipped.is_empty());
    // `crlf.txt` comes back with its exact pre-accept CRLF bytes, not LF from base!
    assert_eq!(std::fs::read(repo.dir.join("crlf.txt")).unwrap(), b"line1\r\nline2\r\n");
    // `already.txt` was never written by Accept, so unaccept leaves it untouched instead of resetting to `"base\n"`!
    assert_eq!(std::fs::read(repo.dir.join("already.txt")).unwrap(), b"same-as-attempt\n");
    mgr.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn swap_and_unaccept_changes_switch_cleanly_between_worktree_attempts_and_preserve_user_edits() {
    let repo = Checkout::new(Eol::Lf);
    repo.write("shared.txt", "base\n");
    repo.write("remove_me.txt", "keep-at-base\n");
    repo.commit("init");

    let mgr = manager(&repo.dir, Arc::new(FakeAgent::default()));
    let created = mgr
        .create_batch(NewAgentBatch {
            prompt: text("Fix shared file"),
            isolation: Isolation::Worktree,
            targets: vec![
                NewAgentBatchTarget { provider: "claude".into(), ..Default::default() },
                NewAgentBatchTarget { provider: "codex".into(), ..Default::default() },
            ],
            idle: true,
            ..Default::default()
        })
        .await
        .unwrap();
    let (a, b) = (&created.tasks[0], &created.tasks[1]);

    // Attempt A modifies shared.txt, adds sub/only_a.txt, and deletes remove_me.txt.
    std::fs::write(a.cwd.0.join("shared.txt"), "from A\n").unwrap();
    std::fs::create_dir_all(a.cwd.0.join("sub")).unwrap();
    std::fs::write(a.cwd.0.join("sub/only_a.txt"), "added by A\n").unwrap();
    std::fs::remove_file(a.cwd.0.join("remove_me.txt")).unwrap();

    // Attempt B modifies shared.txt differently and adds only_b.txt.
    std::fs::write(b.cwd.0.join("shared.txt"), "from B\n").unwrap();
    std::fs::write(b.cwd.0.join("only_b.txt"), "added by B\n").unwrap();

    let out_a = mgr.accept_changes(&a.id, None).await.unwrap();
    assert!(out_a.skipped.is_empty());
    assert!(mgr.task_snapshot(&a.id).unwrap().applied);
    assert_eq!(std::fs::read_to_string(repo.dir.join("shared.txt")).unwrap(), "from A\n");
    assert_eq!(std::fs::read_to_string(repo.dir.join("sub/only_a.txt")).unwrap(), "added by A\n");
    assert!(!repo.dir.join("remove_me.txt").exists());

    // Swapping from A to B restores remove_me.txt, deletes sub/only_a.txt (+ empty sub/), and applies B.
    let swapped = mgr.swap_accepted_changes(&a.id, &b.id, None).await.unwrap();
    assert!(swapped.skipped.is_empty());
    assert!(!mgr.task_snapshot(&a.id).unwrap().applied);
    assert!(mgr.task_snapshot(&b.id).unwrap().applied);
    assert_eq!(std::fs::read_to_string(repo.dir.join("shared.txt")).unwrap(), "from B\n");
    assert_eq!(std::fs::read_to_string(repo.dir.join("only_b.txt")).unwrap(), "added by B\n");
    assert_eq!(std::fs::read_to_string(repo.dir.join("remove_me.txt")).unwrap(), "keep-at-base\n");
    assert!(!repo.dir.join("sub").exists());

    // Survives restart: applied ledger persists in TaskFile.
    mgr.shutdown();
    let mgr = manager(&repo.dir, Arc::new(FakeAgent::default()));
    assert!(mgr.task_snapshot(&b.id).unwrap().applied);

    // User edits shared.txt manually after accepting B; unaccept preserves shared.txt and removes only_b.txt.
    std::fs::write(repo.dir.join("shared.txt"), "from B + user tweak\n").unwrap();
    let undone = mgr.unaccept_changes(&b.id).await.unwrap();
    assert_eq!(undone.accepted, vec!["only_b.txt".to_owned()]);
    assert_eq!(undone.skipped.len(), 1);
    assert_eq!(undone.skipped[0].path, "shared.txt");
    assert!(!mgr.task_snapshot(&b.id).unwrap().applied);
    assert!(!repo.dir.join("only_b.txt").exists());
    assert_eq!(std::fs::read_to_string(repo.dir.join("shared.txt")).unwrap(), "from B + user tweak\n");
    mgr.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn rename_batch_updates_attempts_and_judge_persists_and_restores_automatic_title() {
    let repo = Checkout::new(Eol::Lf);
    repo.write("app.ts", "export const v = 1;\n");
    repo.commit("init");

    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(&repo.dir, agent.clone());
    let created = mgr
        .create_batch(NewAgentBatch {
            prompt: text("Original comparison prompt"),
            isolation: Isolation::Local,
            targets: vec![
                NewAgentBatchTarget { provider: "claude".into(), ..Default::default() },
                NewAgentBatchTarget { provider: "codex".into(), ..Default::default() },
            ],
            idle: true,
            ..Default::default()
        })
        .await
        .unwrap();
    let (a, b) = (&created.tasks[0], &created.tasks[1]);

    // Unknown batch id returns NotFound.
    let err = mgr.rename_batch("missing-batch", "Renamed").unwrap_err();
    assert_eq!(err.kind, ide_core::error::ErrorKind::NotFound);

    // Spawn a judge before renaming so we verify both attempts and existing judges update together.
    let judge = mgr
        .judge_batch(&created.batch_id, Some(NewAgentBatchTarget { provider: "claude".into(), ..Default::default() }))
        .await
        .unwrap();
    wait_for(&mgr, &judge.id, AgentStatus::Ready).await;
    assert_eq!(mgr.task_snapshot(&judge.id).unwrap().title, "Judge: Original comparison prompt");

    // Rename trims whitespace and updates every attempt and judge.
    mgr.rename_batch(&created.batch_id, "  Rate limiter comparison  ").unwrap();
    assert_eq!(mgr.task_snapshot(&a.id).unwrap().title, "Rate limiter comparison");
    assert_eq!(mgr.task_snapshot(&b.id).unwrap().title, "Rate limiter comparison");
    assert_eq!(mgr.task_snapshot(&judge.id).unwrap().title, "Judge: Rate limiter comparison");

    // A second rename preserves the original auto_title so clearing still restores the first title.
    mgr.rename_batch(&created.batch_id, "Observability plan").unwrap();
    assert_eq!(mgr.task_snapshot(&a.id).unwrap().title, "Observability plan");
    assert_eq!(mgr.task_snapshot(&b.id).unwrap().title, "Observability plan");
    assert_eq!(mgr.task_snapshot(&judge.id).unwrap().title, "Judge: Observability plan");

    // Provider session_info_update must not overwrite the renamed batch title.
    mgr.task(&a.id)
        .unwrap()
        .on_update(None, &json!({"sessionUpdate": "session_info_update", "title": "Provider noise"}));
    assert_eq!(mgr.task_snapshot(&a.id).unwrap().title, "Observability plan");

    // Survives restart and applies to a new judge run afterwards.
    mgr.shutdown();
    let restored = manager(&repo.dir, agent.clone());
    assert_eq!(restored.task_snapshot(&a.id).unwrap().title, "Observability plan");
    assert_eq!(restored.task_snapshot(&b.id).unwrap().title, "Observability plan");
    assert_eq!(restored.task_snapshot(&judge.id).unwrap().title, "Judge: Observability plan");

    let judge2 = restored
        .judge_batch(&created.batch_id, Some(NewAgentBatchTarget { provider: "codex".into(), ..Default::default() }))
        .await
        .unwrap();
    wait_for(&restored, &judge2.id, AgentStatus::Ready).await;
    assert_eq!(restored.task_snapshot(&judge2.id).unwrap().title, "Judge: Observability plan");

    // Clearing the custom name restores the original automatic title across attempts and judges
    // without allowing provider updates to drift individual attempts apart.
    restored.rename_batch(&created.batch_id, "   ").unwrap();
    assert_eq!(restored.task_snapshot(&a.id).unwrap().title, "Original comparison prompt");
    assert_eq!(restored.task_snapshot(&b.id).unwrap().title, "Original comparison prompt");
    assert_eq!(restored.task_snapshot(&judge.id).unwrap().title, "Judge: Original comparison prompt");
    assert_eq!(restored.task_snapshot(&judge2.id).unwrap().title, "Judge: Original comparison prompt");

    restored
        .task(&a.id)
        .unwrap()
        .on_update(None, &json!({"sessionUpdate": "session_info_update", "title": "Drift title"}));
    assert_eq!(restored.task_snapshot(&a.id).unwrap().title, "Original comparison prompt");
    restored.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn sending_a_handoff_first_preserves_the_recipient_of_the_earlier_queued_message() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent.clone());
    let task = mgr
        .create(NewAgentTask { provider: "claude".into(), prompt: text("wait"), ..Default::default() })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Running).await;
    mgr.prompt(&task.id, text("again"), false).await.unwrap();
    mgr.prompt(&task.id, AgentPrompt { target_provider: Some("codex".into()), ..text("again") }, false).await.unwrap();
    let queued = mgr.task_snapshot(&task.id).unwrap().queue[1].id.clone();
    mgr.send_queued_now(&task.id, &queued).await.unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    let finished = mgr.task_snapshot(&task.id).unwrap();
    assert_eq!(finished.provider, "claude");
    assert_eq!(finished.previous_agents.iter().map(|s| s.provider.as_str()).collect::<Vec<_>>(), ["claude", "codex"]);
    assert!(finished.queue.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn swarm_sessions_only_expose_board_tools_and_expire_with_the_member() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    async fn rpc(entry: &Value, method: &str, params: Value, auth: &str) -> (u16, Value) {
        let addr = entry["url"].as_str().unwrap().strip_prefix("http://").unwrap().strip_suffix("/mcp").unwrap();
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }).to_string();
        let request = format!(
            "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nAuthorization: {auth}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).await.unwrap();
        let (head, body) = reply.split_once("\r\n\r\n").unwrap();
        (head.split_whitespace().nth(1).unwrap().parse().unwrap(), serde_json::from_str(body).unwrap_or(Value::Null))
    }

    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent { mcp_http: true, ..Default::default() });
    let mgr = Arc::new(manager(tmp.path(), agent.clone()));
    mgr.start_swarms();
    let mut entries = Vec::new();
    let mut ids = Vec::new();
    for _ in 0..2 {
        let task = mgr
            .create(NewAgentTask { swarm: true, provider: "claude".into(), prompt: text("wait"), ..Default::default() })
            .await
            .unwrap();
        wait_for(&mgr, &task.id, AgentStatus::Running).await;
        entries.push(agent.swarm_entries.lock().last().unwrap().clone());
        ids.push(task.id);
    }
    let first = &entries[0];
    let auth = first["headers"][0]["value"].as_str().unwrap();
    assert_ne!(first["headers"], entries[1]["headers"]);
    assert_eq!(rpc(first, "tools/list", json!({}), "Bearer invalid").await.0, 401);
    let list = rpc(first, "tools/list", json!({}), auth).await.1;
    let names: Vec<_> =
        list["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["swarm", "post_message", "read_board"]);
    let unknown = rpc(
        first,
        "tools/call",
        json!({ "name": "get_workspace_roots", "arguments": { "projectPath": "/tmp" } }),
        auth,
    )
    .await
    .1;
    assert_eq!(unknown["error"]["code"], -32602);
    let post =
        rpc(first, "tools/call", json!({ "name": "post_message", "arguments": { "text": "board-one-only" } }), auth)
            .await
            .1;
    assert_eq!(post["result"]["isError"], false);
    let read = json!({ "name": "read_board", "arguments": { "since": 0 } });
    assert!(rpc(first, "tools/call", read.clone(), auth).await.1.to_string().contains("board-one-only"));
    let other_auth = entries[1]["headers"][0]["value"].as_str().unwrap();
    let other = rpc(&entries[1], "tools/call", read, other_auth).await.1;
    assert_eq!(other["result"]["isError"], false);
    assert!(!other.to_string().contains("board-one-only"));
    let schema = &list["result"]["tools"][0]["inputSchema"]["properties"];
    assert!(schema["action"]["enum"].as_array().unwrap().contains(&json!("pdca")));
    for field in [
        "round",
        "phase",
        "plan",
        "execution",
        "verification",
        "improvement",
        "conclusion",
        "decision",
        "feedback",
        "retryMemory",
    ] {
        assert!(schema.get(field).is_some(), "missing {field}");
    }
    let plan = json!({"name":"swarm","arguments":{"action":"pdca","round":1,"phase":"plan","plan":"test IPC"}});
    assert_eq!(rpc(first, "tools/call", plan.clone(), auth).await.1["result"]["isError"], true);
    mgr.set_task_swarm(
        &ids[0],
        true,
        None,
        Some(swarm::SwarmPdcaConfig { enabled: true, max_rounds: Some(1), ..Default::default() }),
    )
    .unwrap();
    assert_eq!(rpc(first, "tools/call", plan.clone(), auth).await.1["result"]["isError"], false);
    assert_eq!(rpc(first, "tools/call", plan, auth).await.1["result"]["isError"], true);
    mgr.task(&ids[0]).unwrap().kill();
    assert_eq!(rpc(first, "tools/list", json!({}), auth).await.0, 401);
    assert_eq!(rpc(&entries[1], "tools/list", json!({}), other_auth).await.0, 200);
    mgr.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_swarm_starts_its_plan_and_wakes_whoever_a_post_calls_on() {
    use crate::swarm::{COORDINATOR_GUIDE, SwarmState, SwarmWorkspace};
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = Arc::new(manager(tmp.path(), agent.clone()));
    mgr.start_swarms();
    let swarm_task =
        || NewAgentTask { prompt: text("again"), provider: "claude".into(), swarm: true, ..Default::default() };
    let events = Arc::new(Mutex::new(Vec::<AgentEvent>::new()));
    let sink = events.clone();
    mgr.subscribe_as("", Arc::new(move |e| sink.lock().push(e)));

    let coordinator = mgr.create(swarm_task()).await.unwrap();
    let seat = coordinator.swarm.clone().expect("the task coordinates a swarm");
    assert!(seat.is_coordinator());
    wait_for(&mgr, &coordinator.id, AgentStatus::Ready).await;
    let entry = agent.swarm_entries.lock()[0].clone();
    assert_eq!(entry["args"], json!([ide_mcp::SWARM_STDIO_FLAG]), "stdio-only agents use the private bridge");
    let first = agent.prompts.lock()[0].clone();
    assert_eq!(first[0]["text"], COORDINATOR_GUIDE, "the guide goes ahead of the first message");
    assert_eq!(first[1]["text"], "again");
    assert!(
        !mgr.entries(&coordinator.id, None)
            .unwrap()
            .iter()
            .any(|e| matches!(e, AgentEntry::User { text, .. } if text.contains("coordinates a swarm"))),
        "the guide is not part of the conversation"
    );

    // The coordinator adds members; they start at once with their briefs.
    let add = json!({ "action": "add", "title": "Lexer", "members": [
        { "name": "api", "owns": "src/api", "brief": "again" },
        { "name": "checker", "brief": "again", "workspace": "shared" }
    ]});
    let reply = mgr.swarm_tool(&coordinator.id, "swarm", add).await.unwrap();
    assert!(reply.contains("Added api, checker"), "{reply}");
    let board = mgr.swarm(&seat.swarm_id).unwrap();
    assert_eq!(board.swarm.title, "Lexer");
    assert_eq!(board.swarm.state, SwarmState::Running);
    assert_eq!(board.swarm.members[2].workspace, SwarmWorkspace::Shared);
    let names: Vec<_> = board.swarm.members.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, ["coordinator", "api", "checker"]);
    let briefs: Vec<_> = board.posts.iter().filter(|p| p.author == "coordinator").map(|p| p.text.as_str()).collect();
    assert_eq!(briefs, ["@api again", "@checker again"]);
    let odd = json!({ "action": "add", "members": [{ "name": "odd", "brief": "again", "model": "gpt-9" }] });
    let odd = mgr.swarm_tool(&coordinator.id, "swarm", odd).await.unwrap_err();
    assert!(odd.message.contains("has no model gpt-9; use one of big, small"), "{odd:?}");
    let dupe = json!({ "action": "add", "members": [{ "name": "api", "brief": "again" }] });
    assert!(mgr.swarm_tool(&coordinator.id, "swarm", dupe).await.is_err(), "names stay unique");
    let api = board.swarm.members[1].task.clone().unwrap();
    let checker = board.swarm.members[2].task.clone().unwrap();
    wait_for(&mgr, &api, AgentStatus::Ready).await;
    wait_for(&mgr, &checker, AgentStatus::Ready).await;
    assert_eq!(mgr.task_snapshot(&api).unwrap().swarm.unwrap().member, "api");
    // Members approve what the user let the coordinator approve.
    let mode_of = |task: &str| {
        let t = mgr.task_snapshot(task).unwrap();
        t.config.iter().find(|o| o.id == "mode").and_then(|o| o.current.clone())
    };
    mgr.set_config(&coordinator.id, "mode", "code".into()).await.unwrap();
    let late = json!({ "action": "add", "members": [{ "name": "late", "brief": "again" }] });
    mgr.swarm_tool(&coordinator.id, "swarm", late).await.unwrap();
    let late = mgr.swarm(&seat.swarm_id).unwrap().swarm.members.last().unwrap().task.clone().unwrap();
    wait_for(&mgr, &late, AgentStatus::Ready).await;
    assert_eq!(mode_of(&late).as_deref(), Some("code"));
    assert_eq!(mode_of(&coordinator.id).as_deref(), Some("code"));
    mgr.swarm_remove_member(&seat.swarm_id, "late").unwrap();
    let api_first = agent
        .prompts
        .lock()
        .iter()
        .find(|p| p[1]["text"] == "again" && p[0]["text"].as_str().is_some_and(|t| t.contains("You are \"api\"")))
        .cloned();
    assert!(api_first.is_some(), "the member's rules go ahead of its brief");
    // A member adds a helper that reports to it, and removes it again; only its own.
    let helper = json!({ "action": "add", "members": [{ "name": "api-tests", "brief": "again" }] });
    let reply = mgr.swarm_tool(&api, "swarm", helper).await.unwrap();
    assert!(reply.contains("as your helpers"), "{reply}");
    let board = mgr.swarm(&seat.swarm_id).unwrap();
    let helper = board.swarm.members.iter().find(|m| m.name == "api-tests").unwrap();
    assert_eq!(helper.parent.as_deref(), Some("api"));
    assert!(board.posts.iter().any(|p| p.author == "api" && p.text == "@api-tests again"));
    let helper_task = helper.task.clone().unwrap();
    wait_for(&mgr, &helper_task, AgentStatus::Ready).await;
    let first = agent
        .prompts
        .lock()
        .iter()
        .find_map(|p| p[0]["text"].as_str().filter(|t| t.contains("You are \"api-tests\"")).map(str::to_owned));
    assert!(first.unwrap().contains("You report to api."));
    let guide = mgr.swarm_tool(&helper_task, "swarm", json!({"action":"guide"})).await.unwrap();
    assert!(guide.contains("You report to api.") && guide.contains("@api-tests again"));
    let not_mine = json!({ "action": "remove", "name": "api-tests" });
    assert!(mgr.swarm_tool(&checker, "swarm", not_mine.clone()).await.is_err(), "only its own helpers");
    mgr.swarm_tool(&api, "swarm", not_mine).await.unwrap();
    assert!(mgr.swarm(&seat.swarm_id).unwrap().swarm.members.iter().any(|m| m.name == "api-tests" && m.removed));

    // A post that mentions the checker wakes it with the post in the message.
    let reply =
        mgr.swarm_tool(&api, "post_message", json!({ "text": "@checker please review, and @nobody" })).await.unwrap();
    assert!(reply.contains("No member is called @nobody"), "{reply}");
    let woke = |task: &str, needle: &str| {
        mgr.entries(task, None)
            .unwrap()
            .iter()
            .any(|e| matches!(e, AgentEntry::User { text, .. } if text.contains(needle)))
    };
    for _ in 0..500 {
        if woke(&checker, "please review") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(woke(&checker, "api: @checker please review"), "the checker was woken with the post");
    assert!(!woke(&api, "please review"), "its author is not woken");

    // The checker ends its turn without posting: the coordinator hears of it.
    for _ in 0..800 {
        if woke(&coordinator.id, "[silent] checker ended its turn without posting") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(woke(&coordinator.id, "[silent] checker ended its turn without posting"));
    let posts = mgr.swarm(&seat.swarm_id).unwrap().posts;
    assert!(posts.iter().any(|p| p.author == "thoughtworks" && p.text.starts_with("@coordinator [silent] checker")));
    let _ = posts;

    let item = json!({"id":"lexer","title":"Review lexer","thread":"Parser","owner":"api",
        "state":"inReview","summary":"Waiting for @checker","waitingOn":"checker"});
    let track = json!({"action":"track","items":[item]});
    assert!(mgr.swarm_tool(&checker, "swarm", track.clone()).await.is_err());
    let invalid = json!({"action":"track","items":[item,{"id":"oops","title":"Unassigned","thread":"Parser","owner":"missing","state":"planned"}]});
    assert!(mgr.swarm_tool(&coordinator.id, "swarm", invalid).await.is_err());
    assert!(mgr.swarm(&seat.swarm_id).unwrap().posts.iter().all(|p| p.work_items.is_empty()));
    mgr.swarm_tool(&coordinator.id, "swarm", track.clone()).await.unwrap();
    mgr.swarm_tool(&coordinator.id, "swarm", track).await.unwrap();
    let tracked =
        mgr.swarm(&seat.swarm_id).unwrap().posts.into_iter().filter(|p| !p.work_items.is_empty()).collect::<Vec<_>>();
    assert_eq!(tracked.len(), 1);
    assert!(tracked[0].mentions.is_empty());
    assert!(mgr.swarm_tool(&coordinator.id, "swarm", json!({"action":"status"})).await.unwrap().contains("inReview"));

    mgr.swarm_tool(&coordinator.id, "read_board", json!({})).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while !woke(&coordinator.id, "[stall]") {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("outstanding work wakes the idle coordinator even with a fully read board");
    wait_for(&mgr, &coordinator.id, AgentStatus::Ready).await;

    // A report is evidence, not acceptance. Rejected closes leave the entire board unchanged.
    let attempt = tracked[0].seq;
    let finish = json!({ "text": "[done] lexer built" });
    let mut accepted = item.clone();
    accepted["state"] = json!("done");
    accepted["attempt"] = json!(attempt);
    accepted["waitingOn"] = Value::Null;
    let accept = json!({"action":"track", "items":[accepted]});
    assert!(mgr.swarm_tool(&coordinator.id, "swarm", accept.clone()).await.is_err());
    let report = json!({"text":"[done] tested lexer", "workId":"lexer", "attempt":attempt});
    mgr.swarm_tool(&api, "post_message", report).await.unwrap();
    let before = mgr.swarm(&seat.swarm_id).unwrap();
    let err = mgr.swarm_tool(&coordinator.id, "post_message", finish.clone()).await.unwrap_err();
    assert!(err.message.contains("lexer") && err.message.contains("cancelled"), "{err:?}");
    let after = mgr.swarm(&seat.swarm_id).unwrap();
    assert_eq!(before.swarm, after.swarm);
    assert_eq!(before.posts, after.posts);
    assert_eq!(after.swarm.state, SwarmState::Running);
    mgr.swarm_tool(&coordinator.id, "swarm", accept).await.unwrap();
    mgr.swarm_tool(&coordinator.id, "post_message", finish).await.unwrap();
    assert_eq!(mgr.swarm(&seat.swarm_id).unwrap().swarm.state, SwarmState::Done);
    assert!(events.lock().iter().any(|e| matches!(e, AgentEvent::SwarmPost { .. })));

    // The swarm outlives a restart.
    let live = mgr.swarm(&seat.swarm_id).unwrap();
    let reloaded = crate::swarm::Swarms::load(crate::swarm::dir_for(&tmp.path().join("store")));
    {
        let runs = reloaded.runs.lock();
        let run = runs.get(&seat.swarm_id).unwrap();
        assert_eq!(run.posts, live.posts);
        assert_eq!(run.swarm.state, SwarmState::Done);
    }

    // Deleting the coordinator deletes the swarm.
    mgr.delete(&coordinator.id, false, false).await.unwrap();
    assert!(mgr.swarm(&seat.swarm_id).is_err());
    shut_down(&mgr, &agent).await;
}

/// Other machines for swarm tests: one, `b1` ("Build 01"), whose agents are `agent`.
struct FakeMachines {
    agent: Arc<FakeAgent>,
    settings: Mutex<ide_core::settings::AgentSwarmSettings>,
    checkouts: Mutex<Vec<(String, String)>>,
    /// The next checkout fails, as on a machine that can't be reached.
    fail_checkout: AtomicBool,
    pushes: Mutex<Vec<Vec<String>>>,
    pulls: Mutex<Vec<String>>,
    /// Per pull: whether a turn had been cancelled by then.
    pulled_after_cancel: Mutex<Vec<bool>>,
    launches: Mutex<Vec<(String, String)>>,
    /// How long checking for a program takes, as over SSH.
    probe_ms: AtomicU64,
}

impl crate::machines::Machines for FakeMachines {
    fn list(&self) -> Vec<crate::machines::Machine> {
        vec![crate::machines::Machine { id: "b1".into(), label: "Build 01".into() }]
    }
    fn settings(&self) -> ide_core::settings::AgentSwarmSettings {
        self.settings.lock().clone()
    }
    fn has_program<'a>(&'a self, _: &'a str, program: &'a str) -> crate::machines::BoxFuture<'a, IdeResult<bool>> {
        let delay = Duration::from_millis(self.probe_ms.load(Ordering::Acquire));
        Box::pin(async move {
            tokio::time::sleep(delay).await;
            Ok(program == "gemini")
        })
    }
    fn scratch_dir<'a>(&'a self, machine: &'a str, task: &'a str) -> crate::machines::BoxFuture<'a, IdeResult<String>> {
        Box::pin(async move { Ok(format!("/srv/{machine}/scratch/{task}")) })
    }
    fn checkout<'a>(
        &'a self,
        machine: &'a str,
        _: &'a Path,
        branch: &'a str,
    ) -> crate::machines::BoxFuture<'a, IdeResult<String>> {
        if self.fail_checkout.swap(false, Ordering::AcqRel) {
            return Box::pin(async { Err(IdeError::internal("Build 01 can't be reached")) });
        }
        self.checkouts.lock().push((machine.into(), branch.into()));
        Box::pin(async move { Ok(format!("/srv/{machine}/{branch}")) })
    }
    fn push<'a>(
        &'a self,
        _: &'a str,
        _: &'a Path,
        branches: Vec<String>,
    ) -> crate::machines::BoxFuture<'a, IdeResult<()>> {
        self.pushes.lock().push(branches);
        Box::pin(async { Ok(()) })
    }
    fn pull<'a>(
        &'a self,
        _: &'a str,
        remote_cwd: &'a str,
        _: &'a str,
        _: &'a Path,
    ) -> crate::machines::BoxFuture<'a, IdeResult<bool>> {
        self.pulls.lock().push(remote_cwd.into());
        self.pulled_after_cancel.lock().push(self.agent.calls.lock().iter().any(|c| c == "session/cancel"));
        Box::pin(async { Ok(false) })
    }
    fn launch<'a>(
        &'a self,
        machine: &'a str,
        launch: crate::machines::RemoteLaunch,
    ) -> crate::machines::BoxFuture<'a, IdeResult<crate::machines::RemoteIo>> {
        self.launches.lock().push((machine.into(), launch.cwd.clone()));
        let (ours, theirs) = duplex(1 << 20);
        let (tr, tw) = tokio::io::split(theirs);
        let server = Peer::connect_framed(tr, tw, self.agent.clone(), Framing::Lines);
        self.agent.servers.lock().push(server);
        let (or, ow) = tokio::io::split(ours);
        Box::pin(async move {
            Ok(crate::machines::RemoteIo { stdin: Box::pin(ow), stdout: Box::pin(or), kill: Default::default() })
        })
    }
    fn forward_swarm<'a>(
        &'a self,
        _: &'a str,
        port: u16,
    ) -> crate::machines::BoxFuture<'a, IdeResult<crate::machines::SwarmForward>> {
        Box::pin(async move { Ok(crate::machines::SwarmForward { port, lease: Box::new(()) }) })
    }
}

fn swarm_with_machine(root: &Path) -> (Arc<AgentManager>, Arc<FakeMachines>) {
    let agent = Arc::new(FakeAgent { mcp_http: true, ..Default::default() });
    let mgr = Arc::new(manager(root, agent.clone()));
    mgr.start_swarms();
    mgr.set_mcp_executable_hook(Box::new(|| Some(PathBuf::from("/opt/openidea/openidea-server"))));
    let mut settings = ide_core::settings::AgentSwarmSettings::default();
    for (machine, parallel) in [("local", 1), ("b1", 1)] {
        settings.machines.insert(
            machine.into(),
            ide_core::settings::SwarmMachineSettings {
                enabled: true,
                parallel,
                excluded_agents: Vec::new(),
                remote_repo_path: None,
            },
        );
    }
    let machines = Arc::new(FakeMachines {
        agent: agent.clone(),
        settings: Mutex::new(settings),
        checkouts: Mutex::default(),
        fail_checkout: AtomicBool::new(true),
        pushes: Mutex::default(),
        pulls: Mutex::default(),
        pulled_after_cancel: Mutex::default(),
        launches: Mutex::default(),
        probe_ms: AtomicU64::new(0),
    });
    mgr.set_machines(machines.clone());
    (mgr, machines)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn swarm_members_run_where_there_is_room_and_wait_for_a_place_when_full() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git").arg("-C").arg(root).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-q", "--allow-empty", "-m", "start"]);
    let (mgr, machines) = swarm_with_machine(root);
    let coordinator = mgr
        .create(NewAgentTask { prompt: text("again"), provider: "claude".into(), swarm: true, ..Default::default() })
        .await
        .unwrap();
    let swarm = coordinator.swarm.clone().unwrap().swarm_id;
    wait_for(&mgr, &coordinator.id, AgentStatus::Ready).await;
    let listed = mgr.swarm_tool(&coordinator.id, "swarm", json!({ "action": "agents" })).await.unwrap();
    assert!(
        listed.contains("- this-computer: 1 of 1 places free") && listed.contains("- build-01 (Build 01)"),
        "{listed}"
    );

    // A member that can't start leaves the roster: the coordinator can add it again.
    let unreachable = json!({ "action": "add", "members": [
        { "name": "api", "brief": "again", "agent": "gemini", "machine": "build-01" }
    ]});
    let failed = mgr.swarm_tool(&coordinator.id, "swarm", unreachable).await.unwrap_err();
    assert!(failed.message.contains("can't be reached"), "{failed:?}");
    let board = mgr.swarm(&swarm).unwrap();
    assert_eq!(board.swarm.members.len(), 1, "only the coordinator");
    assert!(board.posts.iter().any(|p| p.text.contains("[error] api could not start on Build 01")));
    let branches =
        std::process::Command::new("git").arg("-C").arg(root).args(["branch", "--list", "agent/*"]).output().unwrap();
    assert!(
        branches.stdout.is_empty(),
        "its worktree and branch are gone: {}",
        String::from_utf8_lossy(&branches.stdout)
    );

    // One member asks for Build 01; the next fits here; the third finds both full and waits.
    let add = json!({ "action": "add", "members": [
        { "name": "api", "brief": "again", "agent": "gemini", "machine": "@build-01" },
        { "name": "web", "brief": "again" },
        { "name": "docs", "brief": "again" }
    ]});
    let reply = mgr.swarm_tool(&coordinator.id, "swarm", add).await.unwrap();
    assert!(reply.contains("api (on build-01), web, docs (waiting for a free place)"), "{reply}");
    let roster = mgr.swarm(&swarm).unwrap().swarm.members;
    assert_eq!(roster[1].machine.as_deref(), Some("b1"));
    assert_eq!(roster[1].machine_label.as_deref(), Some("Build 01"));
    assert!(roster[3].queued && roster[3].task.is_none());
    let api = roster[1].task.clone().unwrap();
    let remote = mgr.task_snapshot(&api).unwrap().remote.expect("api runs on Build 01");
    let branch = mgr.task_snapshot(&api).unwrap().branch.unwrap();
    assert_eq!(remote.cwd, format!("/srv/b1/{branch}"));
    assert_eq!(*machines.checkouts.lock(), [("b1".to_owned(), branch.clone())]);
    wait_for(&mgr, &api, AgentStatus::Ready).await;
    assert_eq!(
        machines.launches.lock()[0],
        ("b1".to_owned(), remote.cwd.clone()),
        "the agent starts in the checkout there"
    );
    assert!(
        machines.agent.mcp_calls.lock().iter().any(|(_, names)| names == &["ThoughtWorksSwarm".to_owned()]),
        "only the private Swarm server reaches the remote member: {:?}",
        machines.agent.mcp_calls.lock()
    );
    // It ended its turn: its commits come here.
    tokio::time::timeout(Duration::from_secs(10), async {
        while !machines.pulls.lock().contains(&remote.cwd) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the member's commits are fetched when its turn ends");

    // A place frees up: docs starts by itself.
    let docs = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let m = mgr.swarm(&swarm).unwrap().swarm.members[3].clone();
            if let Some(task) = m.task.filter(|_| !m.queued) {
                return task;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the waiting member starts when there is room");
    wait_for(&mgr, &docs, AgentStatus::Ready).await;

    // Moving api back here: its task goes on on this computer.
    mgr.swarm_move_member(&swarm, "api", Some("this-computer")).await.unwrap();
    assert!(mgr.task_snapshot(&api).unwrap().remote.is_none());
    let board = mgr.swarm(&swarm).unwrap();
    assert_eq!(board.swarm.members[1].machine, None);
    assert!(board.posts.iter().any(|p| p.text.starts_with("@api You now run on this computer")));
    let unknown = mgr.swarm_move_member(&swarm, "api", Some("gpu-box")).await.unwrap_err();
    assert!(unknown.message.contains("no machine gpu-box"), "{unknown:?}");

    let partial = json!({ "action":"add", "members":[
        {"name":"notes","brief":"again","workspace":"scratch","machine":"this-computer"},
        {"name":"audit","brief":"again","machine":"gpu-box"}
    ]});
    let error = mgr.swarm_tool(&coordinator.id, "swarm", partial).await.unwrap_err();
    assert!(error.message.contains("Already added (starting or queued): notes. Failed: audit:"), "{error:?}");
    let board = mgr.swarm(&swarm).unwrap();
    assert_eq!(board.swarm.members.iter().filter(|m| m.name == "notes").count(), 1);
    assert!(!board.swarm.members.iter().any(|m| m.name == "audit"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scratch_swarm_uses_the_requested_machine_without_a_git_project() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let (mgr, machines) = swarm_with_machine(root);
    let research = mgr
        .create(NewAgentTask {
            prompt: text("@build-01 again"),
            provider: "claude".into(),
            swarm: true,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &research.id, AgentStatus::Ready).await;
    let request = |machine: Option<&str>| json!({"action":"add","members":[{"name":"market","agent":"gemini","brief":"again","workspace":"scratch","machine":machine}]});
    let denied = mgr.swarm_tool(&research.id, "swarm", request(Some("this-computer"))).await.unwrap_err();
    assert!(denied.message.contains("user requested @build-01"), "{denied:?}");
    mgr.swarm_tool(&research.id, "swarm", request(None)).await.unwrap();
    let id = &research.swarm.unwrap().swarm_id;
    let research_board = mgr.swarm(id).unwrap();
    let member = &research_board.swarm.members[1];
    let task_id = member.task.as_ref().unwrap();
    wait_for(&mgr, task_id, AgentStatus::Ready).await;
    let snapshot = mgr.task_snapshot(task_id).unwrap();
    let expected = format!("/srv/b1/scratch/{task_id}");
    assert_eq!(snapshot.remote.unwrap().cwd, expected);
    assert!(snapshot.branch.is_none() && snapshot.base_commit.is_none());
    assert!(snapshot.cwd.0.is_dir() && snapshot.cwd.0 != root);
    assert!(machines.checkouts.lock().is_empty());
    assert!(machines.launches.lock().iter().any(|(m, c)| m == "b1" && c == &expected));
    mgr.swarm_move_member(id, "market", Some("this-computer")).await.unwrap();
    mgr.swarm_move_member(id, "market", Some("build-01")).await.unwrap();
    assert_eq!(mgr.task_snapshot(task_id).unwrap().remote.unwrap().cwd, expected);
    assert!(machines.pulls.lock().is_empty());
    assert!(machines.pushes.lock().is_empty());
}

#[tokio::test]
async fn change_reads_of_a_task_coalesce_and_never_answer_with_an_older_read() {
    let flights = Arc::new(ReadFlights::<u32>::default());
    let reads = Arc::new(AtomicU32::new(0));
    let (release, gate) = tokio::sync::watch::channel(false);
    let read = |flights: Arc<ReadFlights<u32>>, reads: Arc<AtomicU32>, mut gate: tokio::sync::watch::Receiver<bool>| async move {
        flights
            .read("task", async move {
                let n = reads.fetch_add(1, Ordering::SeqCst) + 1;
                gate.wait_for(|open| *open).await.unwrap();
                Ok(n)
            })
            .await
            .unwrap()
    };
    // The first read starts; ten requests arrive while it runs.
    let first = tokio::spawn(read(flights.clone(), reads.clone(), gate.clone()));
    while reads.load(Ordering::SeqCst) == 0 {
        tokio::task::yield_now().await;
    }
    let waiting: Vec<_> = (0..10).map(|_| tokio::spawn(read(flights.clone(), reads.clone(), gate.clone()))).collect();
    tokio::task::yield_now().await;
    release.send(true).unwrap();
    assert_eq!(first.await.unwrap(), 1);
    // They were made after the first read started: all of them share one later read.
    for request in waiting {
        assert_eq!(request.await.unwrap(), 2);
    }
    assert_eq!(reads.load(Ordering::SeqCst), 2);
    // Nothing is kept once the reads are done.
    assert!(flights.flights.lock().is_empty());
    // A later request reads again.
    assert_eq!(read(flights.clone(), reads.clone(), gate.clone()).await, 3);
    assert!(flights.flights.lock().is_empty());
}

#[tokio::test]
async fn read_flights_cleans_up_entries_on_cancellation_and_preserves_coalescing() {
    let flights = Arc::new(ReadFlights::<u32>::default());
    let reads = Arc::new(AtomicU32::new(0));
    let (release, gate) = tokio::sync::watch::channel(false);

    // 1. Single in-flight read cancelled mid-flight must not leak its key.
    let started = Arc::new(tokio::sync::Notify::new());
    let started_clone = started.clone();
    let flights_clone = flights.clone();
    let reads_clone = reads.clone();
    let mut gate_clone = gate.clone();
    let aborted = tokio::spawn(async move {
        let _ = flights_clone
            .read("cancelled-only", async move {
                reads_clone.fetch_add(1, Ordering::SeqCst);
                started_clone.notify_one();
                gate_clone.wait_for(|open| *open).await.unwrap();
                Ok(1)
            })
            .await;
    });
    started.notified().await;
    assert_eq!(flights.flights.lock().len(), 1);
    aborted.abort();
    assert!(aborted.await.unwrap_err().is_cancelled());
    assert!(flights.flights.lock().is_empty());

    // 2. Active read + cancelled waiter + surviving waiter: entry stays alive while any caller
    //    remains, coalescing still shares the second read, and map empties once all finish.
    let (release2, gate2) = tokio::sync::watch::channel(false);
    let started2 = Arc::new(tokio::sync::Notify::new());
    let s2 = started2.clone();
    let f2 = flights.clone();
    let r2 = reads.clone();
    let mut g2 = gate2.clone();
    let leader = tokio::spawn(async move {
        f2.read("shared-key", async move {
            let n = r2.fetch_add(1, Ordering::SeqCst) + 1;
            s2.notify_one();
            g2.wait_for(|open| *open).await.unwrap();
            Ok(n)
        })
        .await
        .unwrap()
    });
    started2.notified().await;

    let f_wait_cancel = flights.clone();
    let r_wait_cancel = reads.clone();
    let cancelled_waiter = tokio::spawn(async move {
        let _ =
            f_wait_cancel.read("shared-key", async move { Ok(r_wait_cancel.fetch_add(1, Ordering::SeqCst) + 1) }).await;
    });
    let f_wait_ok = flights.clone();
    let r_wait_ok = reads.clone();
    let surviving_waiter = tokio::spawn(async move {
        f_wait_ok.read("shared-key", async move { Ok(r_wait_ok.fetch_add(1, Ordering::SeqCst) + 1) }).await.unwrap()
    });
    tokio::task::yield_now().await;
    cancelled_waiter.abort();
    assert!(cancelled_waiter.await.unwrap_err().is_cancelled());
    // Leader and surviving waiter still hold the entry.
    assert_eq!(flights.flights.lock().len(), 1);

    release2.send(true).unwrap();
    assert_eq!(leader.await.unwrap(), 2);
    assert_eq!(surviving_waiter.await.unwrap(), 3);
    assert!(flights.flights.lock().is_empty());
    drop(release);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn moving_a_working_member_ends_its_turn_before_its_commits_come_here() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git").arg("-C").arg(root).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-q", "--allow-empty", "-m", "start"]);
    let (mgr, machines) = swarm_with_machine(root);
    machines.fail_checkout.store(false, Ordering::Release);
    let coordinator = mgr
        .create(NewAgentTask { prompt: text("again"), provider: "claude".into(), swarm: true, ..Default::default() })
        .await
        .unwrap();
    let swarm = coordinator.swarm.clone().unwrap().swarm_id;
    wait_for(&mgr, &coordinator.id, AgentStatus::Ready).await;
    let add = json!({ "action": "add", "members": [
        { "name": "api", "brief": "wait", "agent": "gemini", "machine": "build-01" }
    ]});
    mgr.swarm_tool(&coordinator.id, "swarm", add).await.unwrap();
    let api = mgr.swarm(&swarm).unwrap().swarm.members[1].task.clone().unwrap();
    wait_for(&mgr, &api, AgentStatus::Running).await;

    mgr.swarm_move_member(&swarm, "api", Some("this-computer")).await.unwrap();
    assert!(mgr.task_snapshot(&api).unwrap().remote.is_none());
    let pulls = machines.pulled_after_cancel.lock().clone();
    assert!(!pulls.is_empty() && pulls.iter().all(|after| *after), "commits come once its turn ended: {pulls:?}");
    // The move wakes it here. Its boss hears about the woken turn that ended without a post, not
    // about the turn the move stopped.
    let silent = |mgr: &AgentManager| {
        mgr.swarm(&swarm).unwrap().posts.iter().filter(|p| p.text.contains("[silent] api")).count()
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        while silent(&mgr) == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the woken turn ends");
    tokio::time::sleep(Duration::from_secs(2)).await;
    let posts = mgr.swarm(&swarm).unwrap().posts;
    assert!(posts.iter().any(|p| p.text.starts_with("@api You now run on this computer")));
    assert_eq!(silent(&mgr), 1, "{posts:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn swarm_conductor_mode_return_contracts_allowlist_and_local_git_snapshots() {
    use crate::swarm::{SYSTEM_AUTHOR, SwarmMode, SwarmPostKind};
    use crate::workflow::{AgentReturnContract, DispatchableAgentRule, ReturnFormat, ThoughtDispatchPolicy};

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let git = |dir: &Path, args: &[&str]| {
        let out = std::process::Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    git(root, &["init", "-q", "-b", "main"]);
    git(root, &["config", "user.name", "Swarm Test"]);
    git(root, &["config", "user.email", "swarm@example.com"]);
    std::fs::write(root.join("base.txt"), "base\n").unwrap();
    git(root, &["add", "base.txt"]);
    git(root, &["commit", "-q", "-m", "base"]);

    let agent = Arc::new(FakeAgent::default());
    let mgr = Arc::new(manager(root, agent.clone()));
    mgr.start_swarms();

    // 1. Conductor mode + allowlist (only codex allowed with default model "small") + strict JSON contract on codex.
    let policy = ThoughtDispatchPolicy {
        agents: vec![
            DispatchableAgentRule {
                provider_id: "codex".into(),
                enabled: true,
                model: Some("small".into()),
                isolation: None,
                role_hint: Some("implementer".into()),
                return_contract: Some(AgentReturnContract {
                    format: ReturnFormat::Json,
                    required_fields: vec!["status".into(), "tests".into()],
                    strict: true,
                    ..Default::default()
                }),
            },
            DispatchableAgentRule {
                provider_id: "gemini".into(),
                enabled: true,
                model: None,
                isolation: None,
                role_hint: None,
                return_contract: Some(AgentReturnContract {
                    format: ReturnFormat::MarkdownSections,
                    required_fields: vec!["Summary".into(), "Checks".into()],
                    strict: false,
                    ..Default::default()
                }),
            },
        ],
        default_return_contract: None,
        require_plan_approval: false,
    };

    let coordinator = mgr
        .create(NewAgentTask {
            prompt: text("again"),
            provider: "claude".into(),
            swarm: true,
            swarm_mode: Some(SwarmMode::Conductor),
            dispatch_policy: Some(policy),
            ..Default::default()
        })
        .await
        .unwrap();
    let swarm_id = coordinator.swarm.clone().unwrap().swarm_id;
    wait_for(&mgr, &coordinator.id, AgentStatus::Ready).await;

    // Coordinator guide includes conductor routing note.
    let guide = mgr.swarm_tool(&coordinator.id, "swarm", json!({ "action": "guide" })).await.unwrap();
    assert!(guide.contains("[ThoughtWorks swarm]") && guide.contains("你负责转交，成员之间不能直接 @"), "{guide}");

    // `agents` lists only allowed installed providers (codex & gemini, not claude).
    let agents_list = mgr.swarm_tool(&coordinator.id, "swarm", json!({ "action": "agents" })).await.unwrap();
    assert!(agents_list.contains("- codex (") && agents_list.contains("- gemini ("), "{agents_list}");
    assert!(!agents_list.contains("- claude ("), "claude is not in allowlist: {agents_list}");

    // Allowlist rejects omitted provider (inherits coordinator's claude) and unlisted provider (cursor).
    let inherited_err = mgr
        .swarm_tool(
            &coordinator.id,
            "swarm",
            json!({ "action": "add", "members": [{ "name": "bad", "brief": "again" }] }),
        )
        .await
        .unwrap_err();
    assert!(inherited_err.message.contains("not allowed"), "{inherited_err:?}");
    let unlisted_err = mgr
        .swarm_tool(
            &coordinator.id,
            "swarm",
            json!({ "action": "add", "members": [{ "name": "bad", "agent": "cursor", "brief": "again" }] }),
        )
        .await
        .unwrap_err();
    assert!(unlisted_err.message.contains("not allowed"), "{unlisted_err:?}");

    // Add allowed members: `api` (codex, Own, no explicit model -> rule default "small") and `reviewer` (gemini, Shared).
    let add = json!({
        "action": "add",
        "title": "Conductor Test",
        "members": [
            { "name": "api", "agent": "codex", "brief": "again" },
            { "name": "reviewer", "agent": "gemini", "workspace": "shared", "brief": "again" }
        ]
    });
    mgr.swarm_tool(&coordinator.id, "swarm", add).await.unwrap();
    let board = mgr.swarm(&swarm_id).unwrap();
    assert_eq!(board.swarm.mode, SwarmMode::Conductor);
    let api_member = board.swarm.members.iter().find(|m| m.name == "api").unwrap();
    assert_eq!(api_member.model.as_deref(), Some("small"), "inherits rule's default model");
    let api_task = api_member.task.clone().unwrap();
    let reviewer_task = board.swarm.members.iter().find(|m| m.name == "reviewer").unwrap().task.clone().unwrap();
    wait_for(&mgr, &api_task, AgentStatus::Ready).await;
    wait_for(&mgr, &reviewer_task, AgentStatus::Ready).await;

    // Member guide contains conductor rules, swarm/heads/<branch>, and <return_contract>.
    let api_guide = mgr.swarm_tool(&api_task, "swarm", json!({ "action": "guide" })).await.unwrap();
    assert!(api_guide.contains("Conductor mode:"), "{api_guide}");
    assert!(api_guide.contains("swarm/heads/<branch>"), "{api_guide}");
    assert!(api_guide.contains("<return_contract>"), "{api_guide}");

    // Conductor rejects peer @mention and @all from non-coordinator.
    let peer_err =
        mgr.swarm_tool(&api_task, "post_message", json!({ "text": "@reviewer please check" })).await.unwrap_err();
    assert!(peer_err.message.contains("conductor 模式：只能 @coordinator"), "{peer_err:?}");
    let all_err = mgr.swarm_tool(&api_task, "post_message", json!({ "text": "@all heads up" })).await.unwrap_err();
    assert!(all_err.message.contains("conductor 模式：只能 @coordinator"), "{all_err:?}");

    // Strict return contract rejects invalid [done] post with missing fields.
    let strict_err = mgr
        .swarm_tool(&api_task, "post_message", json!({ "text": "@coordinator [done] {\"status\":\"ok\"}" }))
        .await
        .unwrap_err();
    assert!(strict_err.message.contains("tests"), "{strict_err:?}");

    // Valid [done] JSON passes and records kind + valid validation.
    mgr.swarm_tool(
        &api_task,
        "post_message",
        json!({ "text": "@coordinator [done] {\"status\":\"ok\",\"tests\":\"pass\"}" }),
    )
    .await
    .unwrap();
    let last_post = mgr.swarm(&swarm_id).unwrap().posts.last().cloned().unwrap();
    assert_eq!(last_post.kind, Some(SwarmPostKind::Done));
    assert!(last_post.validation.as_ref().is_some_and(|v| v.valid));

    // Non-strict return contract on reviewer: invalid [report] posts anyway, writes validation, and appends non-@ warning.
    mgr.swarm_tool(&reviewer_task, "post_message", json!({ "text": "@coordinator [report] looks fine" }))
        .await
        .unwrap();
    let posts = mgr.swarm(&swarm_id).unwrap().posts;
    let warn_post = posts.last().unwrap();
    let report_post = &posts[posts.len() - 2];
    assert_eq!(report_post.kind, Some(SwarmPostKind::Report));
    assert!(
        report_post.validation.as_ref().is_some_and(|v| !v.valid && v.missing_fields.contains(&"Summary".to_owned()))
    );
    assert_eq!(warn_post.author, SYSTEM_AUTHOR);
    assert!(warn_post.text.starts_with("[warning]"), "{}", warn_post.text);
    assert!(warn_post.mentions.is_empty(), "warning must not @mention anyone: {:?}", warn_post.mentions);

    // Local Git snapshot: api commits on its own branch; coordinator wakes reviewer -> refs/swarm/heads/<branch> updated!
    let api_snap = mgr.task_snapshot(&api_task).unwrap();
    let api_branch = api_snap.branch.clone().unwrap();
    std::fs::write(api_snap.cwd.0.join("feature.txt"), "hello\n").unwrap();
    git(&api_snap.cwd.0, &["add", "feature.txt"]);
    git(&api_snap.cwd.0, &["commit", "-q", "-m", "add feature"]);
    let api_sha = git(&api_snap.cwd.0, &["rev-parse", "HEAD"]);

    // Coordinator is unrestricted in conductor mode and wakes reviewer.
    mgr.swarm_tool(&coordinator.id, "post_message", json!({ "text": "@reviewer check api branch" })).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(root)
                .args(["rev-parse", "--verify", "--quiet", &format!("swarm/heads/{api_branch}")])
                .output()
                .unwrap();
            if out.status.success() && String::from_utf8_lossy(&out.stdout).trim() == api_sha {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("local swarm/heads/<branch> snapshot should be updated before waking reviewer");

    shut_down(&mgr, &agent).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn thought_worker_joins_swarm_and_uses_board_tools_in_process() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let requests: Arc<Mutex<Vec<Value>>> = Arc::default();
    let seen_requests = requests.clone();

    let server = tokio::spawn(async move {
        let mut chat_round = 0usize;
        while chat_round < 2 {
            let Ok((mut stream, _)) = listener.accept().await else { break };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            let header_end = loop {
                let n = stream.read(&mut tmp).await.unwrap();
                if n == 0 {
                    break None;
                }
                buf.extend_from_slice(&tmp[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break Some(pos + 4);
                }
            };
            let Some(header_end) = header_end else { continue };
            let headers = String::from_utf8_lossy(&buf[..header_end]);
            let first_line = headers.lines().next().unwrap_or_default().to_owned();
            let content_len: usize = headers
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("content-length").then(|| v.trim().parse().ok()).flatten()
                })
                .unwrap_or(0);
            while buf.len() < header_end + content_len {
                let n = stream.read(&mut tmp).await.unwrap();
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
            }
            if first_line.starts_with("GET ") {
                let models_json = r#"{"data":[{"id":"test-model","name":"Test Model"}]}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    models_json.len(),
                    models_json
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
                continue;
            }
            let body: Value = serde_json::from_slice(&buf[header_end..header_end + content_len]).unwrap_or(Value::Null);
            seen_requests.lock().push(body);

            let sse = if chat_round == 0 {
                let chunk = json!({
                    "choices": [{
                        "delta": {
                            "tool_calls": [{
                                "index": 0,
                                "id": "call_swarm_1",
                                "type": "function",
                                "function": {
                                    "name": "post_message",
                                    "arguments": "{\"text\":\"Hello from ThoughtWorker coordinator\"}"
                                }
                            }]
                        }
                    }]
                });
                format!("data: {chunk}\n\ndata: [DONE]\n\n")
            } else {
                let chunk = json!({
                    "choices": [{ "delta": { "content": "Posted to the swarm board." } }]
                });
                format!("data: {chunk}\n\ndata: [DONE]\n\n")
            };
            chat_round += 1;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                sse.len(),
                sse
            );
            let _ = stream.write_all(resp.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    });

    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = Arc::new(manager(tmp.path(), agent.clone()));
    mgr.start_swarms();
    {
        let mut specs = mgr.shared.providers.write();
        if let Some(tw) = specs.iter_mut().find(|s| s.id == crate::thought_agent::PROVIDER_ID) {
            tw.env.push(("THOUGHT_AGENT_BASE_URL".into(), format!("http://{addr}/v1")));
            tw.env.push(("THOUGHT_AGENT_API_KEY".into(), "test-key".into()));
            tw.env.push(("THOUGHT_AGENT_MODEL".into(), "test-model".into()));
        }
    }

    let coordinator = mgr
        .create(NewAgentTask {
            provider: crate::thought_agent::PROVIDER_ID.into(),
            prompt: text("coordinate this swarm"),
            swarm: true,
            ..Default::default()
        })
        .await
        .unwrap();
    let seat = coordinator.swarm.clone().expect("thought-agent task coordinates a swarm");
    wait_for(&mgr, &coordinator.id, AgentStatus::Ready).await;

    let snap = mgr.task_snapshot(&coordinator.id).unwrap();
    assert_eq!(snap.status, AgentStatus::Ready, "expected no MCP error: {:?}", snap.error);
    let board = mgr.swarm(&seat.swarm_id).unwrap();
    assert!(
        board.posts.iter().any(|p| p.author == "coordinator" && p.text == "Hello from ThoughtWorker coordinator"),
        "expected ThoughtWorker in-process post_message on board: {:?}",
        board.posts
    );

    let reqs = requests.lock().clone();
    assert_eq!(reqs.len(), 2);
    let tool_names: Vec<&str> = reqs[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t.pointer("/function/name").and_then(Value::as_str))
        .collect();
    assert!(tool_names.contains(&"swarm"), "missing swarm tool: {tool_names:?}");
    assert!(tool_names.contains(&"post_message"), "missing post_message tool: {tool_names:?}");
    assert!(tool_names.contains(&"read_board"), "missing read_board tool: {tool_names:?}");

    server.abort();
    shut_down(&mgr, &agent).await;
}

#[test]
fn antigravity_entity_not_found_matcher_distinguishes_transient_404s() {
    assert!(client::is_antigravity_entity_not_found("NOT_FOUND (code 404): Requested entity was not found."));
    assert!(client::is_antigravity_entity_not_found(
        "transport error (NotFound, HTTP 404): Requested entity was not found."
    ));
    assert!(!client::is_antigravity_entity_not_found("PERMISSION_DENIED (code 403): Forbidden"));
    assert!(!client::is_antigravity_entity_not_found("file not found"));
}

#[tokio::test(flavor = "multi_thread")]
async fn antigravity_mid_session_entity_not_found_retries_automatically() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    let mgr = manager(tmp.path(), agent.clone());
    let _down = ShutDown(&mgr);

    let task = mgr
        .create(NewAgentTask { provider: "antigravity".into(), prompt: text("again"), ..Default::default() })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    assert_eq!(agent.prompts.lock().len(), 1);

    // Simulate Google's transient `NOT_FOUND (code 404): Requested entity was not found.` on turn 2.
    agent.prompt_errors.lock().push_back((-32000, "NOT_FOUND (code 404): Requested entity was not found.".into()));
    mgr.prompt(&task.id, text("again"), false).await.unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;

    let snap = mgr.task_snapshot(&task.id).unwrap();
    assert_eq!(snap.status, AgentStatus::Ready, "expected auto-retry recovery: {:?}", snap.error);
    assert_eq!(agent.prompts.lock().len(), 3, "turn 1 + failed turn 2 + automatic retry");
}

#[tokio::test(flavor = "multi_thread")]
async fn antigravity_initial_entity_not_found_without_progress_fails_fast() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = Arc::new(FakeAgent::default());
    agent.prompt_errors.lock().push_back((-32000, "NOT_FOUND (code 404): Requested entity was not found.".into()));
    let mgr = manager(tmp.path(), agent.clone());
    let _down = ShutDown(&mgr);

    let task = mgr
        .create(NewAgentTask { provider: "antigravity".into(), prompt: text("hello"), ..Default::default() })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Failed).await;

    assert_eq!(agent.prompts.lock().len(), 1, "should not retry permanent 404 with zero prior progress");
    let snap = mgr.task_snapshot(&task.id).unwrap();
    assert!(snap.error.as_deref().unwrap_or_default().contains("Requested entity was not found"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stopping_a_swarm_does_not_report_the_turns_it_stopped_as_silent() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git").arg("-C").arg(root).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-q", "--allow-empty", "-m", "start"]);
    let (mgr, _machines) = swarm_with_machine(root);
    let coordinator = mgr
        .create(NewAgentTask { prompt: text("again"), provider: "claude".into(), swarm: true, ..Default::default() })
        .await
        .unwrap();
    let swarm = coordinator.swarm.clone().unwrap().swarm_id;
    wait_for(&mgr, &coordinator.id, AgentStatus::Ready).await;
    let add = json!({ "action": "add", "members": [{ "name": "api", "brief": "wait" }] });
    mgr.swarm_tool(&coordinator.id, "swarm", add).await.unwrap();
    let api = mgr.swarm(&swarm).unwrap().swarm.members[1].task.clone().unwrap();
    wait_for(&mgr, &api, AgentStatus::Running).await;

    mgr.swarm_stop(&swarm).unwrap();
    wait_for(&mgr, &api, AgentStatus::Ready).await;
    // A few scheduler passes after the stopped turn ended.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let posts = mgr.swarm(&swarm).unwrap().posts;
    assert!(!posts.iter().any(|p| p.text.contains("[silent]")), "{posts:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_queued_member_that_can_no_longer_start_leaves_the_roster_and_its_boss_is_told() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git").arg("-C").arg(root).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-q", "--allow-empty", "-m", "start"]);
    let (mgr, machines) = swarm_with_machine(root);
    machines.fail_checkout.store(false, Ordering::Release);
    let coordinator = mgr
        .create(NewAgentTask { prompt: text("again"), provider: "claude".into(), swarm: true, ..Default::default() })
        .await
        .unwrap();
    let swarm = coordinator.swarm.clone().unwrap().swarm_id;
    wait_for(&mgr, &coordinator.id, AgentStatus::Ready).await;
    // Build 01 has one place: `api` takes it and `docs` waits for it.
    let add = json!({ "action": "add", "members": [
        { "name": "api", "brief": "wait", "agent": "gemini", "machine": "build-01" },
        { "name": "docs", "brief": "again", "agent": "gemini", "machine": "build-01" }
    ]});
    let reply = mgr.swarm_tool(&coordinator.id, "swarm", add).await.unwrap();
    assert!(reply.contains("docs (waiting for a free place)"), "{reply}");
    let api = mgr.swarm(&swarm).unwrap().swarm.members[1].task.clone().unwrap();
    wait_for(&mgr, &api, AgentStatus::Running).await;

    // The user turns Build 01 off for swarms: `docs` can no longer start there.
    machines.settings.lock().machines.get_mut("b1").unwrap().enabled = false;
    let told = tokio::time::timeout(Duration::from_secs(10), async {
        while !mgr
            .swarm(&swarm)
            .unwrap()
            .posts
            .iter()
            .any(|p| p.text.starts_with("@coordinator [error] docs could not start"))
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    // `api` works until stopped: stop it before asserting, so a failure doesn't hang the test.
    mgr.swarm_stop(&swarm).unwrap();
    wait_for(&mgr, &api, AgentStatus::Ready).await;
    let board = mgr.swarm(&swarm).unwrap();
    assert!(told.is_ok(), "the coordinator hears that docs can't start: {:?}", board.posts);
    assert!(board.swarm.members.iter().all(|m| m.name != "docs"), "{:?}", board.swarm.members);
}

#[tokio::test(flavor = "multi_thread")]
async fn sessions_an_acp_agent_lists_are_imported_and_loaded() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_string_lossy().into_owned();
    let agent = Arc::new(FakeAgent {
        listed: vec![
            json!({"sessionId": "p1", "cwd": root, "title": "Fix the lexer", "updatedAt": "2026-12-09T09:41:58.977Z"}),
            json!({"sessionId": "p2", "cwd": tmp.path().join("sub").to_string_lossy()}),
            json!({"sessionId": "p3", "cwd": "/elsewhere"}),
        ],
        ..Default::default()
    });
    let missing = tmp.path().join("missing-gemini");
    provider::set_builtin_command(&tmp.path().join("agents"), None, "gemini", Some(&missing.to_string_lossy()))
        .unwrap();
    let mgr = manager(tmp.path(), agent.clone());
    mgr.providers();
    // Not installed: the agent is asked once this project has probed it.
    assert!(mgr.listed_sessions().await.iter().all(|s| s.provider != "gemini"));
    mgr.probe("gemini", false).await.unwrap();
    let listed: Vec<_> = mgr.listed_sessions().await.into_iter().filter(|s| s.provider == "gemini").collect();
    let shown: Vec<_> = listed.iter().map(|s| (s.session_id.as_str(), s.title.as_str(), s.forkable)).collect();
    assert_eq!(shown, [("p1", "Fix the lexer", false), ("p2", "p2", false)]);
    assert_eq!(listed[0].updated_ms, 1_796_809_318_977.0);
    assert!(agent.calls.lock().contains(&format!("session/list {root}")));

    let task = mgr.import_session("gemini", "p1").unwrap();
    assert_eq!(task.title, "Fix the lexer");
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !agent.calls.lock().iter().any(|c| c == "session/load") && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(agent.calls.lock().iter().any(|c| c == "session/load"), "importing loads the session");
    assert!(mgr.listed_sessions().await.iter().all(|s| s.session_id != "p1"), "an imported session is not listed");
    assert!(mgr.import_session("gemini", "p3").is_err());
}

/// A swarm in a fresh Git repository, with Build 01 reachable; its coordinator has finished its
/// first turn.
async fn swarm_in_repo(root: &Path) -> (Arc<AgentManager>, Arc<FakeMachines>, AgentTask, String) {
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git").arg("-C").arg(root).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-q", "--allow-empty", "-m", "start"]);
    let (mgr, machines) = swarm_with_machine(root);
    machines.fail_checkout.store(false, Ordering::Release);
    let coordinator = mgr
        .create(NewAgentTask { prompt: text("again"), provider: "claude".into(), swarm: true, ..Default::default() })
        .await
        .unwrap();
    let swarm = coordinator.swarm.clone().unwrap().swarm_id;
    wait_for(&mgr, &coordinator.id, AgentStatus::Ready).await;
    (mgr, machines, coordinator, swarm)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_member_that_cannot_move_keeps_working() {
    let tmp = tempfile::tempdir().unwrap();
    let (mgr, machines, coordinator, swarm) = swarm_in_repo(tmp.path()).await;
    // A reader in the coordinator's folder has no branch of its own to take to Build 01.
    let add = json!({ "action": "add", "members": [
        { "name": "reader", "brief": "wait", "agent": "gemini", "workspace": "shared", "machine": "this-computer" }
    ]});
    mgr.swarm_tool(&coordinator.id, "swarm", add).await.unwrap();
    let reader = mgr.swarm(&swarm).unwrap().swarm.members[1].task.clone().unwrap();
    wait_for(&mgr, &reader, AgentStatus::Running).await;

    let moved = mgr.swarm_move_member(&swarm, "reader", Some("build-01")).await;
    let status = mgr.task_snapshot(&reader).unwrap().status;
    // `reader` works until stopped: stop it before asserting, so a failure doesn't hang the test.
    mgr.swarm_stop(&swarm).unwrap();
    wait_for(&mgr, &reader, AgentStatus::Ready).await;
    assert!(moved.is_err(), "{moved:?}");
    assert_eq!(status, AgentStatus::Running, "the failed move left its turn alone: {moved:?}");
    assert!(machines.checkouts.lock().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_adds_of_one_name_at_once_start_one_member() {
    let tmp = tempfile::tempdir().unwrap();
    let (mgr, machines, coordinator, swarm) = swarm_in_repo(tmp.path()).await;
    // Checking Build 01 for the agent takes a while, as over SSH: both adds are checked first.
    machines.probe_ms.store(300, Ordering::Release);
    let add = || {
        let (mgr, coordinator) = (mgr.clone(), coordinator.id.clone());
        let args = json!({ "action": "add", "members": [{ "name": "api", "brief": "again" }] });
        tokio::spawn(async move { mgr.swarm_tool(&coordinator, "swarm", args).await })
    };
    let (a, b) = tokio::join!(add(), add());
    let (a, b) = (a.unwrap(), b.unwrap());
    let roster = mgr.swarm(&swarm).unwrap().swarm.members;
    let apis: Vec<_> = roster.iter().filter(|m| m.name == "api").collect();
    assert_eq!(apis.len(), 1, "{roster:?}");
    assert!(apis[0].task.is_some(), "{roster:?}");
    assert!(a.is_ok() != b.is_ok(), "one add starts it, the other is told: {a:?} {b:?}");
    let refused = a.err().or(b.err()).unwrap();
    assert!(refused.message.contains("already has a member named api"), "{refused:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deleting_a_working_members_task_takes_it_off_the_swarm() {
    let tmp = tempfile::tempdir().unwrap();
    let (mgr, _machines, coordinator, swarm) = swarm_in_repo(tmp.path()).await;
    let add = json!({ "action": "add", "members": [
        { "name": "api", "brief": "wait" },
        { "name": "web", "brief": "again", "agent": "gemini", "machine": "build-01" }
    ]});
    mgr.swarm_tool(&coordinator.id, "swarm", add).await.unwrap();
    let members = mgr.swarm(&swarm).unwrap().swarm.members;
    let (api, web) = (members[1].task.clone().unwrap(), members[2].task.clone().unwrap());
    wait_for(&mgr, &api, AgentStatus::Running).await;
    wait_for(&mgr, &web, AgentStatus::Ready).await;
    // `web` ended without posting: the coordinator hears about it and answers.
    tokio::time::sleep(Duration::from_secs(3)).await;
    wait_for(&mgr, &coordinator.id, AgentStatus::Ready).await;

    mgr.delete(&api, true, false).await.unwrap();
    let roster = mgr.swarm(&swarm).unwrap().swarm.members;
    assert!(roster.iter().any(|m| m.name == "api" && m.removed), "{roster:?}");
    // With everyone idle, a post nobody is asked to act on still reaches the coordinator.
    mgr.swarm_tool(&web, "post_message", json!({ "text": "a note nobody is asked to act on" })).await.unwrap();
    let idle_wake = |mgr: &AgentManager| {
        mgr.entries(&coordinator.id, None)
            .unwrap()
            .iter()
            .any(|e| matches!(e, AgentEntry::User { text, .. } if text.contains("Every member has stopped")))
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        while !idle_wake(&mgr) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the coordinator is woken once everyone is idle");
}

#[tokio::test(flavor = "multi_thread")]
async fn archive_and_hidden_tasks_do_not_leak_snapshot_dirs_or_blobs() {
    let repo = Checkout::new(Eol::Lf);
    repo.write("a.txt", "base\n");
    repo.commit("init");
    repo.write("a.txt", "dirty user edit\n");

    let mgr = manager(&repo.dir, Arc::new(FakeAgent::default()));
    let store = repo.dir.join("store");

    // 1. Hidden / ephemeral tasks must never create `.before` or `.turn` snapshots.
    let hidden = mgr
        .create_hidden(NewAgentTask {
            prompt: text("background check"),
            provider: "claude".into(),
            isolation: Isolation::Local,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &hidden.id, AgentStatus::NeedsInput).await;
    mgr.cancel(&hidden.id, None).unwrap();
    wait_for(&mgr, &hidden.id, AgentStatus::Ready).await;
    assert!(!store.join(format!("{}.before", hidden.id)).exists());
    assert!(!store.join(format!("{}.turn", hidden.id)).exists());
    assert!(!store.join("blobs").exists());

    // 2. Normal local task creates CAS-backed `.before` + `.turn` manifests and shared blobs.
    let task = mgr
        .create(NewAgentTask {
            prompt: text("normal task"),
            provider: "claude".into(),
            isolation: Isolation::Local,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for(&mgr, &task.id, AgentStatus::NeedsInput).await;
    mgr.cancel(&task.id, None).unwrap();
    wait_for(&mgr, &task.id, AgentStatus::Ready).await;
    assert!(store.join(format!("{}.before", task.id)).exists());
    assert!(store.join(format!("{}.turn", task.id)).exists());
    assert!(store.join("blobs").exists());

    // 3. Archiving removes `.before`, `.turn`, and triggers CAS blob GC.
    mgr.archive(&task.id).unwrap();
    assert!(!store.join(format!("{}.before", task.id)).exists());
    assert!(!store.join(format!("{}.turn", task.id)).exists());
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while store.join("blobs").exists() && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!store.join("blobs").exists(), "archived task blobs should be reclaimed");
    mgr.shutdown();

    // 4. Orphan snapshot directories on disk are swept on startup while unreadable legacy `.json` pairs stay.
    let orphan_id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let legacy_id = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    std::fs::create_dir_all(store.join(format!("{orphan_id}.before"))).unwrap();
    std::fs::create_dir_all(store.join(format!("{orphan_id}.turn"))).unwrap();
    std::fs::create_dir_all(store.join(format!("{orphan_id}.applied"))).unwrap();
    std::fs::write(store.join(format!("{legacy_id}.json")), b"{broken").unwrap();
    std::fs::create_dir_all(store.join(format!("{legacy_id}.before"))).unwrap();
    std::fs::create_dir_all(store.join(format!("{legacy_id}.turn"))).unwrap();

    let restarted = manager(&repo.dir, Arc::new(FakeAgent::default()));
    assert!(!store.join(format!("{orphan_id}.before")).exists());
    assert!(!store.join(format!("{orphan_id}.turn")).exists());
    assert!(!store.join(format!("{orphan_id}.applied")).exists());
    assert!(store.join(format!("{legacy_id}.before")).exists());
    assert!(store.join(format!("{legacy_id}.turn")).exists());

    // Deleting the unreadable legacy task cleans `.before` as well as `.turn`.
    restarted.delete(legacy_id, false, false).await.unwrap();
    assert!(!store.join(format!("{legacy_id}.before")).exists());
    assert!(!store.join(format!("{legacy_id}.turn")).exists());
    restarted.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn swarm_pdca_dispatch_verification_feedback_and_exit_in_both_modes() {
    use swarm::{SwarmMode, SwarmPdcaConfig, SwarmState};

    for mode in [SwarmMode::Blackboard, SwarmMode::Conductor] {
        let tmp = tempfile::tempdir().unwrap();
        let agent = Arc::new(FakeAgent::default());
        let mgr = Arc::new(manager(tmp.path(), agent.clone()));
        mgr.start_swarms();
        let task = mgr
            .create(NewAgentTask {
                provider: "claude".into(),
                prompt: text("again"),
                swarm: true,
                swarm_mode: Some(mode),
                swarm_pdca: Some(SwarmPdcaConfig { enabled: true, max_rounds: Some(2), ..Default::default() }),
                ..Default::default()
            })
            .await
            .unwrap();
        let id = &task.swarm.as_ref().unwrap().swarm_id;
        let board = || mgr.swarm(id).unwrap();
        let coord = |args| mgr.swarm_tool(&task.id, "swarm", args);
        wait_for(&mgr, &task.id, AgentStatus::Ready).await;
        let guide = coord(json!({"action":"guide"})).await.unwrap();
        assert!(guide.contains("PDCA is enabled"));
        assert_eq!(agent.prompts.lock()[0][0]["text"], guide);
        assert!(coord(json!({"action":"status"})).await.unwrap().contains("\"phase\":\"plan\""));
        let add = json!({"action":"add","members":[{"name":"api","workspace":"shared","brief":"again"}]});
        assert!(coord(add.clone()).await.is_err());
        for post in ["[done] premature", "@api start", "@all work"] {
            assert!(mgr.swarm_tool(&task.id, "post_message", json!({"text":post})).await.is_err());
        }
        let mut previous_attempt = None;
        for round in 1..=2 {
            let plan = json!({"action":"pdca","round":round,"phase":"plan","plan":format!("verify API v{round}")});
            coord(plan.clone()).await.unwrap();
            assert!(coord(plan).await.is_err());
            if round == 1 {
                coord(add.clone()).await.unwrap();
            }
            let worker = board().swarm.members[1].task.clone().unwrap();
            wait_for(&mgr, &worker, AgentStatus::Ready).await;
            let execution = json!({"action":"pdca","round":round,"phase":"do","execution":"worker tested API"});
            assert!(mgr.swarm_tool(&worker, "swarm", execution.clone()).await.is_err());
            assert!(coord(execution.clone()).await.is_err(), "previous work cannot satisfy the next round");
            let mut item = json!({"id":"api","thread":"test","title":"test API","owner":"api","state":"running"});
            if let Some(attempt) = previous_attempt {
                item["attempt"] = json!(attempt);
            }
            let tracked = coord(json!({"action":"track","items":[item]})).await.unwrap();
            let attempt: Value = serde_json::from_str(tracked.split_once("workId: ").unwrap().1).unwrap();
            let attempt = attempt["api"].as_u64().unwrap();
            assert_ne!(previous_attempt, Some(attempt));
            previous_attempt = Some(attempt);
            if round == 2 {
                mgr.swarm_tool(&task.id, "post_message", json!({"text": format!("@api retest API attempt {attempt}")}))
                    .await
                    .unwrap();
                let delivered = || {
                    mgr.entries(&worker, None)
                        .unwrap()
                        .iter()
                        .any(|e| matches!(e, AgentEntry::User { text, .. } if text.contains("retest API attempt")))
                };
                until(delivered).await;
                assert!(delivered());
                wait_for(&mgr, &worker, AgentStatus::Ready).await;
            }
            assert!(coord(execution.clone()).await.is_err());
            let check = json!({"action":"pdca","round":round,"phase":"check","verification":"combined test passed"});
            assert!(coord(check.clone()).await.is_err());
            let report = json!({"text":"@coordinator [report] API tests passed","workId":"api","attempt":attempt});
            mgr.swarm_tool(&worker, "post_message", report).await.unwrap();
            assert!(coord(execution.clone()).await.is_err(), "a report is not acceptance");
            item["state"] = json!("done");
            item["attempt"] = json!(attempt);
            coord(json!({"action":"track","items":[item]})).await.unwrap();
            if round == 1 {
                // Even a worker whose report was already accepted can still be editing.
                mgr.prompt(&worker, text("wait"), false).await.unwrap();
                wait_for(&mgr, &worker, AgentStatus::Running).await;
                let busy = coord(execution.clone()).await;
                mgr.cancel(&worker, None).unwrap();
                wait_for(&mgr, &worker, AgentStatus::Ready).await;
                assert!(busy.unwrap_err().message.contains("still working"));
            }
            coord(execution).await.unwrap();
            assert!(coord(add.clone()).await.is_err());
            let act = json!({"action":"pdca","round":round,"phase":"act","decision":"continue",
                "improvement":"protect API compatibility","feedback":"add coverage for @api and @all","conclusion":"one gap"});
            assert!(coord(act.clone()).await.is_err());
            coord(check).await.unwrap();
            let (a, b) = tokio::join!(coord(act.clone()), coord(act));
            assert_ne!(a.is_ok(), b.is_ok(), "duplicate Act cannot create two rounds");
            let reply = a.or(b).unwrap();
            assert!(reply.contains("saved to project Memory"), "{reply}");
            let memory = coord(json!({"action":"pdca","round":round,"retryMemory":true})).await.unwrap();
            assert!(memory.contains("saved to project Memory"));
            if round == 1 {
                let woke = |task: &str| {
                    mgr.entries(task, None).unwrap().iter().any(
                        |e| matches!(e, AgentEntry::User {text,..} if text.contains("add coverage for @api and @all")),
                    )
                };
                until(|| woke(&task.id)).await;
                assert!(woke(&task.id));
                assert!(!woke(&worker));
                wait_for(&mgr, &task.id, AgentStatus::Ready).await;
                let status = coord(json!({"action":"status"})).await.unwrap();
                assert!(status.contains("add coverage") && status.contains("\"round\":2"));
            }
        }
        let result = board();
        assert_eq!(result.swarm.state, SwarmState::Done);
        let state = result.swarm.pdca.as_ref().unwrap();
        assert_eq!(json!(state.exit_reason), "maxRounds");
        assert_eq!(state.rounds.len(), 2);
        assert!(state.rounds.iter().all(|r| r.memory_id.is_some()));
        let notices: Vec<_> = result.posts.iter().filter(|p| p.text.starts_with("@coordinator [PDCA]")).collect();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].mentions, ["coordinator"]);
        assert!(coord(add.clone()).await.is_err());
        mgr.swarm_stop(id).unwrap();
        mgr.swarm_resume(id).unwrap();
        assert_eq!(board().swarm.state, SwarmState::Done);
        mgr.shutdown();
    }
}
