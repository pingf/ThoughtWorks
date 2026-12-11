//! Request dispatch: host protocol (§1.2), lock enforcement (§2) and license gating (§3.1).
use crate::browser::{Browser, BrowserEvent, ManualRecordEvent, Target, validate_url};
use crate::chrome::{self, Source, bundled};
use crate::license::{self, License, LicenseError};
use crate::lock::{Access, Lock, LockError, UserError};
use crate::media;
use crate::recorder::{self, RecordedStep, RecorderState};
use crate::rpc::{self, Incoming, Rpc, RpcError};
use chrono::Utc;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot, watch};

pub const TOOLS: &[&str] = &[
    "navigate",
    "locate",
    "snapshot",
    "click",
    "hover",
    "fill",
    "press",
    "scroll",
    "screenshot",
    "evaluate",
    "tabs",
    "wait_for",
    "resume",
    "status",
];
const MAX_WAIT: Duration = Duration::from_secs(120);
const LICENSE_CACHE: Duration = Duration::from_secs(5);
const MEDIA_RETRY: Duration = Duration::from_secs(3);

#[derive(Debug, Clone)]
pub struct Config {
    pub data_dir: PathBuf,
    pub window: String,
    pub token: Option<String>,
    pub public_key: String,
}

impl Config {
    pub fn from_env() -> Self {
        Self {
            data_dir: std::env::var_os("TW_PLUGIN_DATA_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| std::env::current_dir().unwrap_or_default()),
            window: std::env::var("TW_WINDOW").unwrap_or_else(|_| "main".into()),
            token: std::env::var("TW_SIDECAR_TOKEN").ok().filter(|t| media::valid_token(t)),
            public_key: license::PUBLIC_KEY.to_owned(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Abort {
    Takeover,
    Cancelled,
}

type Started = watch::Receiver<Option<Result<Arc<Browser>, String>>>;

enum Slot {
    Stopped,
    Starting(Started),
    Running(Arc<Browser>),
}

#[derive(Default)]
struct MediaState {
    link: Option<media::Link>,
    opening: bool,
    last_attempt: Option<Instant>,
}

pub struct App {
    rpc: Rpc,
    config: Mutex<Config>,
    lock: Mutex<Lock>,
    calls: Mutex<HashMap<String, oneshot::Sender<Abort>>>,
    /// Serializes agent operations on the browser.
    ops: tokio::sync::Mutex<()>,
    slot: Mutex<Slot>,
    source: Mutex<Source>,
    visible: Mutex<bool>,
    media: Mutex<MediaState>,
    license_cache: Mutex<Option<(Instant, Result<License, LicenseError>)>>,
    recorder: Mutex<RecorderState>,
    replay_cancel: Mutex<Option<oneshot::Sender<()>>>,
    events: mpsc::UnboundedSender<BrowserEvent>,
}

fn device() -> Option<&'static str> {
    crate::device::fingerprint()
}

fn license_json(result: &Result<License, LicenseError>) -> Value {
    match result {
        Ok(license) => json!({
            "valid": true, "licensee": license.licensee, "expiresAt": license.expires_at, "device": device(),
        }),
        Err(error) => json!({"valid": false, "error": error.to_string(), "device": device()}),
    }
}

impl App {
    pub fn new(rpc: Rpc, config: Config) -> Arc<Self> {
        let (events, rx) = mpsc::unbounded_channel();
        let app = Arc::new(Self {
            rpc,
            config: Mutex::new(config),
            lock: Mutex::default(),
            calls: Mutex::default(),
            ops: tokio::sync::Mutex::new(()),
            slot: Mutex::new(Slot::Stopped),
            source: Mutex::new(Source::Bundled),
            visible: Mutex::new(false),
            media: Mutex::default(),
            license_cache: Mutex::default(),
            recorder: Mutex::new(RecorderState::new()),
            replay_cancel: Mutex::default(),
            events,
        });
        tokio::spawn(Self::pump(Arc::downgrade(&app), rx));
        tokio::spawn(Self::ticker(Arc::downgrade(&app)));
        app
    }

    fn config(&self) -> Config {
        self.config.lock().expect("config").clone()
    }

    pub fn view_post(&self, data: Value) {
        self.rpc.notify("view/post", json!({"data": data}));
    }

    fn post_lock(&self) {
        let state = self.lock.lock().expect("lock").state();
        self.view_post(json!({"type": "lock", "state": state.as_str(), "holder": state.holder()}));
    }

    fn post_recording(&self) {
        let rec = self.recorder.lock().expect("recorder");
        let summaries: Vec<String> = rec.steps.iter().map(RecordedStep::summary).collect();
        let params = recorder::extract_params(&rec.steps);
        self.view_post(json!({
            "type": "recording",
            "recording": rec.recording,
            "stepCount": rec.steps.len(),
            "pauseMs": rec.pause_ms,
            "steps": summaries,
            "params": params,
        }));
    }

    fn post_recordings(&self) {
        let items = recorder::list(&self.config().data_dir);
        self.view_post(json!({
            "type": "recordings",
            "items": items,
        }));
    }

    fn capture_recorded_step(&self, browser: &Browser) {
        let Some(step) = browser.take_last_step() else {
            return;
        };
        let pushed = self.recorder.lock().expect("recorder").push(step);
        if pushed {
            self.post_recording();
        }
    }

    fn stop_active_replay(&self) {
        if let Some(tx) = self.replay_cancel.lock().expect("replay_cancel").take() {
            let _ = tx.send(());
        }
    }

    // ── license ───────────────────────────────────────────────────────────

    fn license_now(&self) -> Result<License, LicenseError> {
        let config = self.config();
        let result = license::load(&config.data_dir, &config.public_key, Utc::now(), device());
        *self.license_cache.lock().expect("license") = Some((Instant::now(), result.clone()));
        result
    }

    /// Panel messages may arrive per mouse move, so they reuse a recent check.
    fn license_cached(&self) -> Result<License, LicenseError> {
        if let Some((at, result)) = &*self.license_cache.lock().expect("license")
            && at.elapsed() < LICENSE_CACHE
        {
            return result.clone();
        }
        self.license_now()
    }

    fn require_license(&self, cached: bool) -> Result<License, RpcError> {
        let result = if cached { self.license_cached() } else { self.license_now() };
        result.map_err(|error| {
            self.view_post(json!({"type": "error", "code": "LICENSE_REQUIRED", "message": error.to_string()}));
            RpcError::license_required(error)
        })
    }

    // ── dispatch ──────────────────────────────────────────────────────────

    pub fn handle_line(self: &Arc<Self>, line: &[u8]) {
        match rpc::parse(line) {
            Ok(Incoming::Response { id, result }) => self.rpc.resolve(id, result),
            Ok(Incoming::Notification { method, params }) => {
                let app = self.clone();
                tokio::spawn(async move {
                    if let Err(error) = app.handle(&method, params).await {
                        eprintln!("{method}: {}", error.message);
                    }
                });
            }
            Ok(Incoming::Request { id, method, params }) => {
                let app = self.clone();
                tokio::spawn(async move {
                    let result = app.handle(&method, params).await;
                    app.rpc.respond(&id, result);
                });
            }
            Err((id, error)) => self.rpc.respond(&id, Err(error)),
        }
    }

    pub async fn handle(self: &Arc<Self>, method: &str, params: Value) -> Result<Value, RpcError> {
        match method {
            "initialize" => Ok(self.initialize(&params)),
            "tool/call" => self.tool_call(params).await,
            "tool/cancel" => {
                if let Some(id) = params["callId"].as_str() {
                    self.abort(id, Abort::Cancelled);
                }
                Ok(Value::Null)
            }
            "view/message" => self.view_message(params.get("data").cloned().unwrap_or(params)).await,
            "license/check" => {
                let token =
                    params["license"].as_str().ok_or_else(|| RpcError::invalid_params("license is required"))?;
                let key = self.config().public_key;
                Ok(license_json(&license::verify(token, &key, Utc::now(), device())))
            }
            "license/status" => Ok(license_json(&self.license_now())),
            "shutdown" => {
                self.stop_browser().await;
                Ok(Value::Null)
            }
            _ => Err(RpcError::new(rpc::METHOD_NOT_FOUND, format!("unknown method {method}"))),
        }
    }

    fn initialize(&self, params: &Value) -> Value {
        {
            let mut config = self.config.lock().expect("config");
            if std::env::var_os("TW_PLUGIN_DATA_DIR").is_none()
                && let Some(dir) = params["dataDir"].as_str()
            {
                config.data_dir = dir.into();
            }
            if std::env::var_os("TW_WINDOW").is_none()
                && let Some(window) = params["window"].as_str()
            {
                config.window = window.into();
            }
        }
        if let Some(value) = params["settings"]["browserPro.browser"].as_str()
            && let Ok(source) = Source::parse(value)
        {
            *self.source.lock().expect("source") = source;
        }
        json!({
            "capabilities": {
                "tools": TOOLS,
                "media": [media::CHANNEL],
                "license": true,
                "viewMessages": [
                    "ready",
                    "visibility",
                    "navigate",
                    "forceUnlock",
                    "input",
                    "clearProfile",
                    "settings",
                    "recordStart",
                    "recordStop",
                    "recordClear",
                    "recordSave",
                    "recordList",
                    "recordExport",
                    "recordImport",
                    "recordDelete",
                    "recordReplay",
                    "recordStopReplay"
                ],
            },
            "serverInfo": {"name": "tw-browser-agent", "version": env!("CARGO_PKG_VERSION")},
        })
    }

    // ── tools ─────────────────────────────────────────────────────────────

    async fn tool_call(self: &Arc<Self>, params: Value) -> Result<Value, RpcError> {
        let name = params["name"].as_str().ok_or_else(|| RpcError::invalid_params("name is required"))?.to_owned();
        if !TOOLS.contains(&name.as_str()) {
            return Err(RpcError::invalid_params(format!("unknown tool {name}")));
        }
        let call_id = params["callId"].as_str().map(str::to_owned).unwrap_or_else(|| format!("anon-{}", rand_id()));
        let args = match params.get("arguments") {
            None | Some(Value::Null) => json!({}),
            Some(Value::Object(map)) => Value::Object(map.clone()),
            Some(Value::String(text)) => {
                serde_json::from_str(text).map_err(|_| RpcError::invalid_params("arguments must be an object"))?
            }
            Some(_) => return Err(RpcError::invalid_params("arguments must be an object")),
        };
        self.require_license(false)?;

        let access = Access::of(&name);
        if access == Access::Observe {
            return Ok(json!({"text": self.status_text()}));
        }
        let app = self.clone();
        let tool = name.clone();
        let text = self
            .run_call(&call_id, access, async move {
                app.view_post(json!({ "type": "guide", "action": tool, "phase": "active" }));
                let out = app.execute(&tool, &args).await;
                app.view_post(json!({ "type": "guide", "action": "thinking", "phase": "thinking" }));
                out
            })
            .await?;
        Ok(json!({"text": text}))
    }

    /// Runs one agent call under the lock; a takeover or `tool/cancel` drops `work`,
    /// which cancels the CDP command it is awaiting.
    async fn run_call<F>(self: &Arc<Self>, call_id: &str, access: Access, work: F) -> Result<String, RpcError>
    where
        F: Future<Output = Result<String, RpcError>> + Send,
    {
        let (abort_tx, abort_rx) = oneshot::channel();
        self.calls.lock().expect("calls").insert(call_id.to_owned(), abort_tx);
        let _registered = CallGuard { app: self, id: call_id };

        let queued = async {
            let guard = self.ops.lock().await;
            let begun = {
                let mut lock = self.lock.lock().expect("lock");
                let before = lock.state();
                lock.begin(call_id, access).map(|()| before != lock.state())
            };
            match begun {
                Ok(changed) => {
                    if changed {
                        self.post_lock();
                    }
                    Ok(guard)
                }
                Err(LockError::Paused) => Err(RpcError::paused_by_user()),
                Err(LockError::Busy) => Err(RpcError::new(rpc::BROWSER_BUSY, "另一个浏览器操作正在进行，请稍后重试。")),
            }
        };
        tokio::pin!(abort_rx);
        let _ops = tokio::select! {
            biased;
            abort = &mut abort_rx => return Err(abort_error(abort.ok())),
            queued = queued => queued?,
        };
        let result = tokio::select! {
            biased;
            abort = &mut abort_rx => {
                let reason = abort.ok();
                if reason == Some(Abort::Takeover) {
                    self.interrupt_browser();
                }
                Err(abort_error(reason))
            }
            result = work => result,
        };
        self.lock.lock().expect("lock").finish(call_id, Instant::now());
        result
    }

    fn abort(&self, call_id: &str, reason: Abort) {
        if let Some(tx) = self.calls.lock().expect("calls").remove(call_id) {
            let _ = tx.send(reason);
        }
        if reason == Abort::Cancelled {
            self.lock.lock().expect("lock").finish(call_id, Instant::now());
        }
    }

    fn interrupt_browser(&self) {
        if let Some(browser) = self.running() {
            tokio::spawn(async move { browser.stop_loading().await });
        }
    }

    async fn execute(self: &Arc<Self>, tool: &str, args: &Value) -> Result<String, RpcError> {
        let string = |key: &str| -> Result<&str, RpcError> {
            args[key]
                .as_str()
                .filter(|s| !s.is_empty() || key == "text")
                .ok_or_else(|| RpcError::invalid_params(format!("{key} is required")))
        };
        let optional_target = || -> Option<Target<'_>> {
            let index = args["index"].as_u64().unwrap_or(0) as usize;
            let xpath = args["xpath"].as_str().map(str::trim).filter(|s| !s.is_empty());
            let selector = args["selector"].as_str().map(str::trim).filter(|s| !s.is_empty());
            if xpath.is_some() || selector.is_some() {
                let prefer_xpath = args["preferXpath"].as_bool().unwrap_or(xpath.is_some());
                return Some(Target::dual(selector, xpath, index, prefer_xpath));
            }
            args["ref"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(Target::Ref)
        };
        let require_target = || -> Result<Target<'_>, RpcError> {
            optional_target().ok_or_else(|| RpcError::invalid_params("xpath, selector, or ref is required"))
        };
        let optional_point = || -> Option<(f64, f64)> {
            match (args["x"].as_f64(), args["y"].as_f64()) {
                (Some(x), Some(y)) => Some((x, y)),
                _ => None,
            }
        };
        let has_non_empty = |key: &str| args[key].as_str().map(str::trim).is_some_and(|s| !s.is_empty());
        if tool == "resume" {
            return Ok("已恢复 Agent 对浏览器的控制。".into());
        }
        // Validate arguments before a possibly long browser start.
        match tool {
            "navigate" => drop(validate_url(string("url")?)?),
            "locate" => {
                if !has_non_empty("xpath")
                    && !has_non_empty("selector")
                    && !has_non_empty("text")
                    && !has_non_empty("role")
                {
                    return Err(RpcError::invalid_params("xpath, selector, role, or text is required"));
                }
            }
            "click" => drop(require_target()?),
            "hover" => {
                if optional_target().is_none() && optional_point().is_none() {
                    return Err(RpcError::invalid_params("xpath, selector, ref, or x/y is required"));
                }
            }
            "fill" => {
                let _ = require_target()?;
                let _ = string("text")?;
            }
            "press" => drop(crate::keys::parse(string("key")?)?),
            "evaluate" => drop(string("expression")?),
            "wait_for" => {
                if !has_non_empty("text") && optional_target().is_none() {
                    return Err(RpcError::invalid_params("xpath, selector, or text is required"));
                }
            }
            _ => {}
        }
        let browser = self.browser().await?;
        let result = match tool {
            "navigate" => browser.navigate(string("url")?, true).await,
            "locate" => {
                let xpath = args["xpath"].as_str();
                let selector = args["selector"].as_str();
                let text = args["text"].as_str();
                let role = args["role"].as_str();
                let name = args["name"].as_str();
                let visible_only = args["visibleOnly"].as_bool().unwrap_or(true);
                let limit = args["limit"].as_u64().unwrap_or(20) as usize;
                browser.locate(xpath, selector, text, role, name, visible_only, limit).await
            }
            "snapshot" => {
                let selector = args["selector"].as_str();
                let xpath = args["xpath"].as_str();
                let interactive_only = args["interactiveOnly"].as_bool().unwrap_or(false);
                let limit = args["limit"].as_u64().unwrap_or(200) as usize;
                let mode = args["mode"].as_str().unwrap_or("dom");
                browser.snapshot(selector, xpath, interactive_only, limit, mode).await
            }
            "click" => browser.click(require_target()?).await,
            "hover" => browser.hover(optional_target(), optional_point()).await,
            "fill" => browser.fill(require_target()?, string("text")?).await,
            "press" => browser.press(string("key")?).await,
            "scroll" => {
                let target = optional_target();
                let (x, y) = (args["x"].as_f64(), args["y"].as_f64());
                let y = if target.is_none() && x.is_none() && y.is_none() { Some(600.0) } else { y };
                browser.scroll(x.unwrap_or(0.0), y.unwrap_or(0.0), target).await
            }
            "screenshot" => browser.screenshot().await,
            "evaluate" => browser.evaluate(string("expression")?).await,
            "tabs" => {
                let index = args["index"].as_u64().map(|i| i as usize);
                browser.tabs(args["action"].as_str().unwrap_or("list"), index, args["url"].as_str()).await
            }
            "wait_for" => {
                let ms = args["timeoutMs"].as_u64().unwrap_or(10_000).max(1);
                let text = args["text"].as_str().map(str::trim).filter(|s| !s.is_empty());
                let target = optional_target();
                browser.wait_for(text, target, Duration::from_millis(ms).min(MAX_WAIT)).await
            }
            _ => unreachable!("tool list checked"),
        };
        if result.is_ok() {
            self.capture_recorded_step(&browser);
        }
        if (tool == "navigate" || tool == "tabs")
            && let Some(url) = browser.location()
        {
            self.view_post(json!({"type": "location", "url": url}));
        }
        result.map_err(RpcError::from)
    }

    fn status_text(&self) -> String {
        let state = self.lock.lock().expect("lock").state();
        let browser = self.running().map(|b| b.summary());
        let starting = matches!(&*self.slot.lock().expect("slot"), Slot::Starting(_));
        let license = self.license_cached().ok();
        let hint = match state {
            crate::lock::LockState::TakenOver => {
                "用户已接管浏览器。请停止浏览器操作并询问用户；用户明确要求继续后调用 resume。"
            }
            crate::lock::LockState::AgentLocked => "Agent 正在使用浏览器。",
            crate::lock::LockState::Idle => "浏览器空闲，可以调用工具。",
        };
        let status = json!({
            "lock": state.as_str(),
            "holder": state.holder(),
            "browser": browser.unwrap_or_else(|| json!({"running": false, "starting": starting})),
            "source": self.source.lock().expect("source").label(),
            "license": license.map(|l| json!({"licensee": l.licensee, "expiresAt": l.expires_at})),
            "hint": hint,
        });
        serde_json::to_string_pretty(&status).unwrap_or_default()
    }

    // ── browser lifecycle ─────────────────────────────────────────────────

    fn running(&self) -> Option<Arc<Browser>> {
        match &*self.slot.lock().expect("slot") {
            Slot::Running(browser) if !browser.cdp.is_closed() => Some(browser.clone()),
            _ => None,
        }
    }

    /// Starts Chrome once; callers that give up (cancel) don't stop the start.
    async fn browser(self: &Arc<Self>) -> Result<Arc<Browser>, RpcError> {
        let mut rx = {
            let mut slot = self.slot.lock().expect("slot");
            match &*slot {
                Slot::Running(browser) if !browser.cdp.is_closed() => return Ok(browser.clone()),
                Slot::Starting(rx) => rx.clone(),
                _ => {
                    let (tx, rx) = watch::channel(None);
                    *slot = Slot::Starting(rx.clone());
                    let app = self.clone();
                    tokio::spawn(async move {
                        let result = app.launch().await;
                        let mut slot = app.slot.lock().expect("slot");
                        *slot = match &result {
                            Ok(browser) => Slot::Running(browser.clone()),
                            Err(_) => Slot::Stopped,
                        };
                        drop(slot);
                        if let Err(error) = &result {
                            app.view_post(json!({"type": "download", "stage": "error", "error": error}));
                        }
                        let _ = tx.send(Some(result));
                    });
                    rx
                }
            }
        };
        let result = rx.wait_for(Option::is_some).await.map_err(|_| RpcError::tool("浏览器启动被中断"))?;
        result.clone().expect("checked").map_err(|e| RpcError::tool(format!("浏览器启动失败: {e}")))
    }

    async fn launch(self: &Arc<Self>) -> Result<Arc<Browser>, String> {
        let config = self.config();
        let source = self.source.lock().expect("source").clone();
        let executable = match source {
            Source::Custom(path) if path.is_file() => path,
            Source::Custom(path) => return Err(format!("找不到浏览器: {}", path.display())),
            Source::System => chrome::find_system().map_err(|e| e.to_string())?,
            Source::Bundled => {
                let root = config.data_dir.join("chrome");
                match bundled::find_installed(&root) {
                    Some((exe, _)) => exe,
                    None => {
                        let app = self.clone();
                        let progress = move |data: Value| app.view_post(data);
                        bundled::install(&root, &progress).await.map_err(|e| format!("{e:#}"))?
                    }
                }
            }
        };
        let profile = chrome::profile_dir(&config.data_dir, &config.window);
        let screenshots = config.data_dir.join("screenshots").join(profile.file_name().unwrap_or_default());
        let browser = Browser::start(executable, &profile, screenshots, self.events.clone())
            .await
            .map_err(|e| format!("{e:#}"))?;
        if *self.visible.lock().expect("visible") {
            self.ensure_media();
            browser.set_streaming(true).await;
        }
        if let Some(url) = browser.location() {
            self.view_post(json!({"type": "location", "url": url}));
        }
        Ok(browser)
    }

    async fn stop_browser(&self) {
        let previous = std::mem::replace(&mut *self.slot.lock().expect("slot"), Slot::Stopped);
        if let Slot::Running(browser) = previous {
            browser.shutdown().await;
        }
    }

    // ── panel ─────────────────────────────────────────────────────────────

    async fn view_message(self: &Arc<Self>, data: Value) -> Result<Value, RpcError> {
        let kind = data["type"].as_str().unwrap_or_default();
        let user_allowed = || {
            self.lock
                .lock()
                .expect("lock")
                .user_input()
                .map_err(|UserError::AgentHolds| RpcError::tool("Agent 正在操作浏览器，请先强制接管。"))
        };
        match kind {
            "visibility" => {
                let visible = data["visible"].as_bool().unwrap_or(false);
                self.set_visible(visible).await;
            }
            "settings" => {
                let value = data["browserPro.browser"].as_str().or(data["browser"].as_str()).unwrap_or("bundled");
                let source = Source::parse(value).map_err(|e| RpcError::invalid_params(e.to_string()))?;
                let changed = std::mem::replace(&mut *self.source.lock().expect("source"), source.clone()) != source;
                if changed && self.running().is_some() {
                    let _ops = self.ops.lock().await;
                    self.stop_browser().await;
                }
            }
            "ready" => {
                self.require_license(true)?;
                self.post_lock();
                self.post_recording();
                self.post_recordings();
                if let Some(url) = self.running().and_then(|b| b.location()) {
                    self.view_post(json!({"type": "location", "url": url}));
                }
                let app = self.clone();
                tokio::spawn(async move {
                    app.set_visible(true).await;
                    let _ = app.browser().await;
                });
            }
            "forceUnlock" => {
                self.stop_active_replay();
                let (call, changed) = self.lock.lock().expect("lock").force_unlock();
                if let Some(call) = call {
                    self.abort(&call, Abort::Takeover);
                }
                if changed {
                    self.post_lock();
                }
            }
            "navigate" => {
                self.require_license(true)?;
                user_allowed()?;
                let url = data["url"].as_str().ok_or_else(|| RpcError::invalid_params("url is required"))?;
                validate_url(url)?;
                let browser = self.browser().await?;
                browser.navigate(url, false).await?;
                self.capture_recorded_step(&browser);
            }
            "recordStart" => {
                self.require_license(true)?;
                {
                    let mut rec = self.recorder.lock().expect("recorder");
                    if data["reset"].as_bool().unwrap_or(false) {
                        rec.steps.clear();
                    }
                    if let Some(ms) = data["pauseMs"].as_u64() {
                        rec.pause_ms = recorder::clamp_pause_ms(ms);
                    }
                    rec.recording = true;
                }
                self.post_recording();
            }
            "recordStop" => {
                self.require_license(true)?;
                self.recorder.lock().expect("recorder").recording = false;
                self.post_recording();
            }
            "recordClear" => {
                self.require_license(true)?;
                self.recorder.lock().expect("recorder").steps.clear();
                self.post_recording();
            }
            "recordSave" => {
                self.require_license(true)?;
                let name = data["name"].as_str().unwrap_or("");
                let (steps, pause_ms) = {
                    let mut rec = self.recorder.lock().expect("recorder");
                    let pause = data["pauseMs"].as_u64().map(recorder::clamp_pause_ms).unwrap_or(rec.pause_ms);
                    rec.pause_ms = pause;
                    rec.recording = false;
                    (rec.steps.clone(), pause)
                };
                let (summary, script) =
                    recorder::save(&self.config().data_dir, name, pause_ms, steps).map_err(RpcError::from)?;
                self.post_recording();
                self.post_recordings();
                self.view_post(json!({
                    "type": "recordingSaved",
                    "summary": summary,
                    "script": script,
                }));
            }
            "recordList" => {
                self.require_license(true)?;
                self.post_recording();
                self.post_recordings();
            }
            "recordExport" => {
                self.require_license(true)?;
                let id = data["id"].as_str().ok_or_else(|| RpcError::invalid_params("id is required"))?;
                let (script_meta, source) =
                    recorder::load(&self.config().data_dir, id).map_err(RpcError::from)?;
                self.view_post(json!({
                    "type": "recordingExport",
                    "id": script_meta.id,
                    "name": script_meta.name,
                    "fileName": format!("{}.wry.js", script_meta.id),
                    "script": source,
                }));
            }
            "recordImport" => {
                self.require_license(true)?;
                let content = data["content"].as_str().ok_or_else(|| RpcError::invalid_params("content is required"))?;
                let name = data["name"].as_str();
                let _ = recorder::import(&self.config().data_dir, name, content).map_err(RpcError::from)?;
                self.post_recordings();
            }
            "recordDelete" => {
                self.require_license(true)?;
                let id = data["id"].as_str().ok_or_else(|| RpcError::invalid_params("id is required"))?;
                recorder::delete(&self.config().data_dir, id).map_err(RpcError::from)?;
                self.post_recordings();
            }
            "recordReplay" => {
                self.require_license(true)?;
                let id = data["id"].as_str().ok_or_else(|| RpcError::invalid_params("id is required"))?;
                let pause_override = data["pauseMs"].as_u64();
                let overrides: HashMap<String, Value> = data
                    .get("overrides")
                    .and_then(Value::as_object)
                    .map(|map| map.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
                    .unwrap_or_default();
                self.start_replay(id, pause_override, overrides)?;
            }
            "recordStopReplay" => {
                self.require_license(true)?;
                self.stop_active_replay();
            }
            "input" => {
                self.require_license(true)?;
                user_allowed()?;
                let browser = self.running().ok_or_else(|| RpcError::tool("浏览器尚未启动"))?;
                let recording = self.recorder.lock().expect("recorder").recording;
                if let Some(ev) = browser.user_input(&data["event"], recording).await? {
                    let changed = {
                        let mut rec = self.recorder.lock().expect("recorder");
                        match ev {
                            ManualRecordEvent::Step(step) => rec.push(step),
                            ManualRecordEvent::Fill(step) => rec.upsert_manual_fill(step),
                            ManualRecordEvent::Scroll { dx, dy } => rec.upsert_manual_scroll(dx, dy),
                        }
                    };
                    if changed {
                        self.post_recording();
                    }
                }
            }
            "clearProfile" => {
                self.require_license(true)?;
                user_allowed()?;
                let _ops = self.ops.lock().await;
                user_allowed()?;
                self.stop_browser().await;
                let config = self.config();
                let profile = chrome::profile_dir(&config.data_dir, &config.window);
                match std::fs::remove_dir_all(&profile) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(RpcError::tool(format!("无法删除浏览器配置: {e}"))),
                }
                drop(_ops);
                self.browser().await?;
            }
            _ => return Err(RpcError::invalid_params(format!("unknown view message {kind:?}"))),
        }
        Ok(json!({"ok": true}))
    }

    fn start_replay(
        self: &Arc<Self>,
        id: &str,
        pause_override: Option<u64>,
        overrides: HashMap<String, Value>,
    ) -> Result<(), RpcError> {
        let (script, _) = recorder::load(&self.config().data_dir, id).map_err(RpcError::from)?;
        if script.steps.is_empty() {
            return Err(RpcError::tool("该脚本没有可重放的步骤。"));
        }
        let steps = script.apply_overrides(&overrides);
        let pause_ms = recorder::clamp_pause_ms(pause_override.unwrap_or(script.pause_ms));
        let call_id = format!("replay-{}", rand_id());
        {
            let mut lock = self.lock.lock().expect("lock");
            match lock.begin(&call_id, Access::Resume) {
                Ok(()) => {}
                Err(LockError::Busy) => {
                    return Err(RpcError::new(rpc::BROWSER_BUSY, "另一个浏览器操作正在进行，请稍后重试。"));
                }
                Err(LockError::Paused) => return Err(RpcError::paused_by_user()),
            }
        }
        self.post_lock();

        let (cancel_tx, mut cancel_rx) = oneshot::channel::<()>();
        if let Some(prev) = self.replay_cancel.lock().expect("replay_cancel").replace(cancel_tx) {
            let _ = prev.send(());
        }

        let app = self.clone();
        tokio::spawn(async move {
            let _ops = app.ops.lock().await;
            let total = steps.len();
            let mut outcome = "done";
            let mut error_msg: Option<String> = None;

            let browser = match app.browser().await {
                Ok(b) => b,
                Err(err) => {
                    outcome = "error";
                    error_msg = Some(err.message);
                    app.replay_cancel.lock().expect("replay_cancel").take();
                    if app.lock.lock().expect("lock").release_now(&call_id) {
                        app.post_lock();
                    }
                    app.view_post(json!({
                        "type": "replay",
                        "state": outcome,
                        "id": script.id,
                        "name": script.name,
                        "current": 0,
                        "total": total,
                        "error": error_msg,
                    }));
                    return;
                }
            };

            for (idx, step) in steps.iter().enumerate() {
                if cancel_rx.try_recv().is_ok() {
                    outcome = "stopped";
                    break;
                }
                let step_label = step.summary();
                app.view_post(json!({
                    "type": "replay",
                    "state": "running",
                    "id": script.id,
                    "name": script.name,
                    "current": idx + 1,
                    "total": total,
                    "stepLabel": step_label,
                    "pauseMs": pause_ms,
                }));
                let exec = run_recorded_step(&browser, step);
                let step_res = tokio::select! {
                    biased;
                    _ = &mut cancel_rx => {
                        outcome = "stopped";
                        break;
                    }
                    res = exec => res,
                };
                if let Err(err) = step_res {
                    outcome = "error";
                    error_msg = Some(format!("第 {}/{total} 步失败 ({step_label}): {err}", idx + 1));
                    break;
                }
                if let Some(url) = browser.location() {
                    app.view_post(json!({"type": "location", "url": url}));
                }
                // Deliberate inter-step pause without LLM thinking wait.
                if idx + 1 < total && pause_ms > 0 {
                    app.view_post(json!({
                        "type": "guide",
                        "action": "replay",
                        "phase": "active",
                        "label": format!("{}/{total}", idx + 1),
                        "text": step_label,
                    }));
                    let sleep = tokio::time::sleep(Duration::from_millis(pause_ms));
                    tokio::select! {
                        biased;
                        _ = &mut cancel_rx => {
                            outcome = "stopped";
                            break;
                        }
                        _ = sleep => {}
                    }
                }
            }

            app.replay_cancel.lock().expect("replay_cancel").take();
            if app.lock.lock().expect("lock").release_now(&call_id) {
                app.post_lock();
            }
            app.view_post(json!({
                "type": "replay",
                "state": outcome,
                "id": script.id,
                "name": script.name,
                "current": total,
                "total": total,
                "error": error_msg,
            }));
        });
        Ok(())
    }

    async fn set_visible(self: &Arc<Self>, visible: bool) {
        *self.visible.lock().expect("visible") = visible;
        if visible {
            self.ensure_media();
        }
        if let Some(browser) = self.running() {
            browser.set_streaming(visible).await;
        }
    }

    fn ensure_media(self: &Arc<Self>) {
        let Some(token) = self.config().token else { return };
        {
            let mut media = self.media.lock().expect("media");
            if media.link.as_ref().is_some_and(media::Link::is_alive) || media.opening {
                return;
            }
            if media.last_attempt.is_some_and(|at| at.elapsed() < MEDIA_RETRY) {
                return;
            }
            media.opening = true;
            media.last_attempt = Some(Instant::now());
        }
        let app = self.clone();
        tokio::spawn(async move {
            let opened = async {
                let result = app
                    .rpc
                    .request("media/open", json!({"channel": media::CHANNEL}), Duration::from_secs(10))
                    .await
                    .map_err(|e| e.message)?;
                let port =
                    result["port"].as_u64().and_then(|p| u16::try_from(p).ok()).ok_or("media/open returned no port")?;
                media::Link::connect(port, &token).await.map_err(|e| e.to_string())
            };
            let link = opened.await;
            let mut media = app.media.lock().expect("media");
            media.opening = false;
            match link {
                Ok(link) => media.link = Some(link),
                Err(error) => eprintln!("media: {error}"),
            }
        });
    }

    async fn pump(app: std::sync::Weak<Self>, mut events: mpsc::UnboundedReceiver<BrowserEvent>) {
        while let Some(event) = events.recv().await {
            let Some(app) = app.upgrade() else { return };
            match event {
                BrowserEvent::Location(url) => app.view_post(json!({"type": "location", "url": url})),
                BrowserEvent::Cursor(data) => app.view_post(data),
                BrowserEvent::Frame(frame) => {
                    let alive = {
                        let media = app.media.lock().expect("media");
                        match &media.link {
                            Some(link) if link.is_alive() => {
                                link.push(frame);
                                true
                            }
                            _ => false,
                        }
                    };
                    if !alive && *app.visible.lock().expect("visible") {
                        app.ensure_media();
                    }
                }
                BrowserEvent::Closed => {
                    let mut slot = app.slot.lock().expect("slot");
                    if matches!(&*slot, Slot::Running(b) if b.cdp.is_closed()) {
                        *slot = Slot::Stopped;
                        drop(slot);
                        eprintln!("browser: Chrome exited; it restarts on the next request");
                    }
                }
            }
        }
    }

    async fn ticker(app: std::sync::Weak<Self>) {
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        loop {
            interval.tick().await;
            let Some(app) = app.upgrade() else { return };
            let changed = app.lock.lock().expect("lock").tick(Instant::now());
            if changed {
                app.post_lock();
            }
        }
    }
}

async fn run_recorded_step(browser: &Browser, step: &RecordedStep) -> anyhow::Result<String> {
    fn loc<'a>(selector: Option<&'a str>, xpath: Option<&'a str>, index: usize, prefer_xpath: bool) -> Target<'a> {
        Target::dual(
            selector.filter(|s| !s.is_empty()),
            xpath.filter(|s| !s.is_empty()),
            index,
            prefer_xpath,
        )
    }
    match step {
        RecordedStep::Navigate { url, .. } => browser.navigate(url, true).await,
        RecordedStep::Click { selector, xpath, prefer_xpath, index, .. } => {
            browser.click(loc(Some(selector.as_str()), xpath.as_deref(), *index, *prefer_xpath)).await
        }
        RecordedStep::Hover { selector, xpath, prefer_xpath, index, x, y, .. } => {
            let has_loc = selector.as_deref().is_some_and(|s| !s.is_empty())
                || xpath.as_deref().is_some_and(|s| !s.is_empty());
            let target = has_loc.then(|| loc(selector.as_deref(), xpath.as_deref(), *index, *prefer_xpath));
            let point = match (x, y) {
                (Some(x), Some(y)) => Some((*x, *y)),
                _ => None,
            };
            browser.hover(target, point).await
        }
        RecordedStep::Fill { selector, xpath, prefer_xpath, index, text, .. } => {
            browser.fill(loc(Some(selector.as_str()), xpath.as_deref(), *index, *prefer_xpath), text).await
        }
        RecordedStep::Check { selector, xpath, prefer_xpath, index, checked, .. } => {
            browser
                .set_checked(loc(Some(selector.as_str()), xpath.as_deref(), *index, *prefer_xpath), *checked)
                .await
        }
        RecordedStep::Select { selector, xpath, prefer_xpath, index, control, value, values, .. } => {
            browser
                .set_select(
                    loc(Some(selector.as_str()), xpath.as_deref(), *index, *prefer_xpath),
                    control,
                    value.as_deref(),
                    values,
                )
                .await
        }
        RecordedStep::Press { key } => browser.press(key).await,
        RecordedStep::Scroll { selector, xpath, prefer_xpath, index, x, y } => {
            let has_loc = selector.as_deref().is_some_and(|s| !s.is_empty())
                || xpath.as_deref().is_some_and(|s| !s.is_empty());
            let target = has_loc.then(|| loc(selector.as_deref(), xpath.as_deref(), *index, *prefer_xpath));
            browser.scroll(*x, *y, target).await
        }
        RecordedStep::WaitFor { text, selector, xpath, index, timeout_ms } => {
            let has_loc = selector.as_deref().is_some_and(|s| !s.is_empty())
                || xpath.as_deref().is_some_and(|s| !s.is_empty());
            let target = has_loc.then(|| loc(selector.as_deref(), xpath.as_deref(), *index, xpath.is_some()));
            browser
                .wait_for(
                    text.as_deref(),
                    target,
                    Duration::from_millis((*timeout_ms).max(1)).min(MAX_WAIT),
                )
                .await
        }
        RecordedStep::Tabs { tab_action, index, url } => {
            browser.tabs(tab_action, *index, url.as_deref()).await
        }
    }
}

fn abort_error(reason: Option<Abort>) -> RpcError {
    match reason {
        Some(Abort::Takeover) => RpcError::user_takeover(),
        _ => RpcError::new(rpc::REQUEST_CANCELLED, "调用已取消"),
    }
}

fn rand_id() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

struct CallGuard<'a> {
    app: &'a App,
    id: &'a str,
}

impl Drop for CallGuard<'_> {
    fn drop(&mut self) {
        self.app.calls.lock().expect("calls").remove(self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::license::tests::{payload, public, sign};
    use crate::lock::LockState;

    fn app(licensed: bool) -> (Arc<App>, mpsc::UnboundedReceiver<String>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        if licensed {
            std::fs::write(dir.path().join(license::FILE_NAME), sign(&payload(Utc::now(), 30))).unwrap();
        }
        let (rpc, rx) = Rpc::new();
        let config =
            Config { data_dir: dir.path().to_owned(), window: "main".into(), token: None, public_key: public() };
        (App::new(rpc, config), rx, dir)
    }

    fn drain(rx: &mut mpsc::UnboundedReceiver<String>) -> Vec<Value> {
        std::iter::from_fn(|| rx.try_recv().ok()).map(|l| serde_json::from_str(&l).unwrap()).collect()
    }

    fn state(app: &App) -> LockState {
        app.lock.lock().unwrap().state()
    }

    #[tokio::test]
    async fn initialize_reports_capabilities() {
        let (app, _rx, _dir) = app(true);
        let result =
            app.handle("initialize", json!({"window": "main", "dataDir": "/x", "apiVersion": "1.19"})).await.unwrap();
        assert_eq!(result["capabilities"]["tools"].as_array().unwrap().len(), TOOLS.len());
        assert_eq!(result["capabilities"]["media"], json!(["live"]));
    }

    #[tokio::test]
    async fn every_tool_requires_a_license() {
        let (app, mut rx, _dir) = app(false);
        for tool in TOOLS {
            let error =
                app.handle("tool/call", json!({"name": tool, "arguments": {}, "callId": "c"})).await.unwrap_err();
            assert_eq!(error.code, rpc::LICENSE_REQUIRED, "{tool}");
            assert!(error.message.starts_with("LICENSE_REQUIRED"));
        }
        assert!(drain(&mut rx).iter().any(|m| m["params"]["data"]["code"] == "LICENSE_REQUIRED"));
        let status = app.handle("license/status", json!({})).await.unwrap();
        assert_eq!(status["valid"], false);
    }

    #[tokio::test]
    async fn expired_or_tampered_license_files_are_rejected() {
        let (app, _rx, dir) = app(false);
        let token = sign(&payload(Utc::now() - chrono::Duration::days(40), 30));
        std::fs::write(dir.path().join(license::FILE_NAME), &token).unwrap();
        let error = app.handle("tool/call", json!({"name": "status", "callId": "c"})).await.unwrap_err();
        assert!(error.message.contains("expired"));

        let mut forged = token.clone();
        forged.insert(5, 'x');
        let check = app.handle("license/check", json!({"license": forged})).await.unwrap();
        assert_eq!(check["valid"], false);
        let good = sign(&payload(Utc::now(), 1));
        assert_eq!(app.handle("license/check", json!({"license": good})).await.unwrap()["valid"], true);
    }

    #[tokio::test]
    async fn status_is_text_and_does_not_lock() {
        let (app, _rx, _dir) = app(true);
        let result = app.handle("tool/call", json!({"name": "status", "arguments": {}, "callId": "s"})).await.unwrap();
        let status: Value = serde_json::from_str(result["text"].as_str().unwrap()).unwrap();
        assert_eq!(status["lock"], "idle");
        assert_eq!(status["browser"]["running"], false);
        assert_eq!(state(&app), LockState::Idle);
    }

    #[tokio::test]
    async fn rejects_unknown_tools_and_bad_arguments() {
        let (app, _rx, _dir) = app(true);
        let error = app.handle("tool/call", json!({"name": "rm", "callId": "x"})).await.unwrap_err();
        assert_eq!(error.code, rpc::INVALID_PARAMS);
        let error = app
            .handle("tool/call", json!({"name": "locate", "arguments": {}, "callId": "loc-empty"}))
            .await
            .unwrap_err();
        assert_eq!(error.code, rpc::INVALID_PARAMS);
        let error = app
            .handle("tool/call", json!({"name": "wait_for", "arguments": {}, "callId": "wait-empty"}))
            .await
            .unwrap_err();
        assert_eq!(error.code, rpc::INVALID_PARAMS);
        let error = app
            .handle("tool/call", json!({"name": "navigate", "arguments": {"url": "file:///etc"}, "callId": "y"}))
            .await
            .unwrap_err();
        assert_eq!(error.code, rpc::TOOL_FAILED);
        assert_eq!(state(&app), LockState::AgentLocked, "a failed call still takes the agent hold");
    }

    #[tokio::test]
    async fn force_unlock_aborts_the_running_call_with_user_takeover() {
        let (app, mut rx, _dir) = app(true);
        let runner = app.clone();
        let call = tokio::spawn(async move { runner.run_call("c1", Access::Operate, std::future::pending()).await });
        while app.lock.lock().unwrap().active_call().is_none() {
            tokio::task::yield_now().await;
        }
        assert_eq!(state(&app), LockState::AgentLocked);

        app.handle("view/message", json!({"data": {"type": "forceUnlock"}})).await.unwrap();
        let error = call.await.unwrap().unwrap_err();
        assert_eq!(error.code, rpc::USER_TAKEOVER);
        assert_eq!(state(&app), LockState::TakenOver);

        let posts = drain(&mut rx);
        let locks: Vec<_> = posts
            .iter()
            .filter(|m| m["params"]["data"]["type"] == "lock")
            .map(|m| m["params"]["data"]["state"].clone())
            .collect();
        assert_eq!(locks, [json!("agentLocked"), json!("takenOver")]);

        // Every tool but status/resume is paused with the agent-facing hint.
        let error = app.handle("tool/call", json!({"name": "snapshot", "callId": "c2"})).await.unwrap_err();
        assert_eq!(error.code, rpc::PAUSED_BY_USER);
        assert!(
            error.message.contains("用户已接管浏览器。请停止浏览器操作并询问用户；用户明确要求继续后调用 resume。")
        );
        assert!(app.handle("tool/call", json!({"name": "status", "callId": "c3"})).await.is_ok());

        let resumed = app.handle("tool/call", json!({"name": "resume", "callId": "c4"})).await.unwrap();
        assert!(resumed["text"].as_str().unwrap().contains("已恢复"));
        assert_eq!(state(&app), LockState::AgentLocked);
    }

    #[tokio::test]
    async fn tool_cancel_aborts_without_takeover() {
        let (app, _rx, _dir) = app(true);
        let runner = app.clone();
        let call = tokio::spawn(async move { runner.run_call("c1", Access::Operate, std::future::pending()).await });
        while app.lock.lock().unwrap().active_call().is_none() {
            tokio::task::yield_now().await;
        }
        app.handle("tool/cancel", json!({"callId": "c1"})).await.unwrap();
        assert_eq!(call.await.unwrap().unwrap_err().code, rpc::REQUEST_CANCELLED);
        assert_eq!(state(&app), LockState::AgentLocked);
        assert_eq!(app.lock.lock().unwrap().active_call(), None);
    }

    #[tokio::test]
    async fn queued_calls_run_one_at_a_time() {
        let (app, _rx, _dir) = app(true);
        let (release, wait) = oneshot::channel::<()>();
        let first = {
            let app = app.clone();
            tokio::spawn(async move {
                app.run_call("a", Access::Operate, async move {
                    let _ = wait.await;
                    Ok("a".into())
                })
                .await
            })
        };
        while app.lock.lock().unwrap().active_call().is_none() {
            tokio::task::yield_now().await;
        }
        let second = {
            let app = app.clone();
            tokio::spawn(async move { app.run_call("b", Access::Operate, async { Ok("b".into()) }).await })
        };
        tokio::task::yield_now().await;
        assert_eq!(app.lock.lock().unwrap().active_call(), Some("a"));
        release.send(()).unwrap();
        assert_eq!(first.await.unwrap().unwrap(), "a");
        assert_eq!(second.await.unwrap().unwrap(), "b");
    }

    #[tokio::test]
    async fn panel_input_is_refused_while_the_agent_holds_the_lock() {
        let (app, _rx, _dir) = app(true);
        app.lock.lock().unwrap().begin("c", Access::Operate).unwrap();
        for data in [
            json!({"type": "navigate", "url": "https://example.com"}),
            json!({"type": "input", "event": {"type": "mouseMoved", "x": 1, "y": 1}}),
            json!({"type": "clearProfile"}),
        ] {
            let error = app.handle("view/message", json!({"data": data})).await.unwrap_err();
            assert!(error.message.contains("强制接管"), "{data}");
        }
    }

    #[tokio::test]
    async fn panel_messages_require_a_license() {
        let (app, _rx, _dir) = app(false);
        let error = app.handle("view/message", json!({"data": {"type": "ready"}})).await.unwrap_err();
        assert_eq!(error.code, rpc::LICENSE_REQUIRED);
        // Visibility and settings are host plumbing and always accepted.
        assert!(app.handle("view/message", json!({"data": {"type": "visibility", "visible": false}})).await.is_ok());
        assert!(
            app.handle("view/message", json!({"data": {"type": "settings", "browserPro.browser": "system"}}))
                .await
                .is_ok()
        );
        assert_eq!(*app.source.lock().unwrap(), Source::System);
        assert!(
            app.handle("view/message", json!({"data": {"type": "settings", "browserPro.browser": "relative"}}))
                .await
                .is_err()
        );
    }

    /// Drives real Chrome: `cargo test -- --ignored e2e` (uses the system browser).
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local Chrome"]
    async fn e2e_system_chrome() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        const PAGE: &str = r#"<!doctype html><title>Form</title><h1>Sign up</h1>
            <label>Name <input id="name"></label>
            <button onclick="document.getElementById('out').textContent='Hello '+document.getElementById('name').value">Greet</button>
            <p id="out"></p>"#;
        let site = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://127.0.0.1:{}/", site.local_addr().unwrap().port());
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = site.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0; 2048];
                    let _ = socket.read(&mut buf).await;
                    let body = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{PAGE}",
                        PAGE.len()
                    );
                    let _ = socket.write_all(body.as_bytes()).await;
                });
            }
        });

        let (app, mut rx, _dir) = app(true);
        let token = "ab".repeat(32);
        app.config.lock().unwrap().token = Some(token.clone());
        *app.source.lock().unwrap() = Source::System;
        let media = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let media_port = media.local_addr().unwrap().port();
        // Play the host: answer media/open, collect view/post.
        let posts = Arc::new(Mutex::new(Vec::<Value>::new()));
        {
            let app = app.clone();
            let posts = posts.clone();
            tokio::spawn(async move {
                while let Some(line) = rx.recv().await {
                    let message: Value = serde_json::from_str(&line).unwrap();
                    if message["method"] == "media/open" {
                        let reply = json!({"jsonrpc": "2.0", "id": message["id"], "result": {"port": media_port}});
                        app.handle_line(reply.to_string().as_bytes());
                    } else if message["method"] == "view/post" {
                        posts.lock().unwrap().push(message["params"]["data"].clone());
                    }
                }
            });
        }

        let call = |name: &'static str, arguments: Value| {
            let app = app.clone();
            async move {
                app.handle("tool/call", json!({"name": name, "arguments": arguments, "callId": name}))
                    .await
                    .map(|r| r["text"].as_str().unwrap().to_owned())
            }
        };
        let opened = call("navigate", json!({"url": url})).await.unwrap();
        assert!(opened.contains("标题: Form"), "{opened}");

        app.handle("view/message", json!({"data": {"type": "visibility", "visible": true}})).await.unwrap();
        let (mut stream, _) = tokio::time::timeout(Duration::from_secs(10), media.accept()).await.unwrap().unwrap();
        let mut head = [0; 64];
        stream.read_exact(&mut head).await.unwrap();
        assert_eq!(&head[..], token.as_bytes());
        let mut len = [0; 4];
        tokio::time::timeout(Duration::from_secs(10), stream.read_exact(&mut len)).await.unwrap().unwrap();
        let mut body = vec![0; u32::from_be_bytes(len) as usize];
        stream.read_exact(&mut body).await.unwrap();
        assert_eq!(body[0], media::KIND_FRAME);
        assert_eq!(&body[9..11], &[0xFF, 0xD8], "JPEG payload");

        let located = call("locate", json!({"xpath": "//button[normalize-space()=\"Greet\"]"})).await.unwrap();
        assert!(located.contains("xpath=\""), "locate should return xpath: {located}");
        assert!(located.contains("sel=\""), "locate should return CSS selector: {located}");
        let snapshot = call("snapshot", json!({})).await.unwrap();
        let find = |role: &str| -> String {
            let line = snapshot.lines().find(|l| l.contains(role)).unwrap_or_else(|| panic!("{role} in {snapshot}"));
            line.split("[ref=").nth(1).unwrap().split(']').next().unwrap().to_owned()
        };
        let (textbox, button) = (find("textbox"), find("button \"Greet\""));
        assert!(snapshot.contains("xpath=\""), "rendered DOM snapshot should include XPath: {snapshot}");
        assert!(snapshot.contains("sel=\""), "rendered DOM snapshot should include CSS selectors: {snapshot}");
        call("hover", json!({"xpath": "//button[normalize-space()=\"Greet\"]"})).await.unwrap();
        call("fill", json!({"xpath": "//input", "text": "世界"})).await.unwrap();
        call("click", json!({"selector": "role=button[name=\"Greet\"]"})).await.unwrap();
        call("wait_for", json!({"xpath": "//*[contains(text(), \"Hello 世界\")]", "timeoutMs": 5000})).await.unwrap();
        // Verify legacy `ref` targeting remains backwards-compatible alongside XPath and CSS selectors.
        call("fill", json!({"ref": textbox, "text": "DOM"})).await.unwrap();
        call("click", json!({"ref": button})).await.unwrap();
        call("wait_for", json!({"text": "Hello DOM", "timeoutMs": 5000})).await.unwrap();
        assert_eq!(call("evaluate", json!({"expression": "document.title"})).await.unwrap(), "Form");
        assert!(call("press", json!({"key": "Tab"})).await.is_ok());
        assert!(call("scroll", json!({"y": 100})).await.is_ok());
        let shot = call("screenshot", json!({})).await.unwrap();
        assert!(shot.contains("截图已保存"), "{shot}");
        let tabs = call("tabs", json!({"action": "new", "url": url})).await.unwrap();
        assert!(tabs.contains("共 2 个标签页"), "{tabs}");
        let tabs = call("tabs", json!({"action": "close"})).await.unwrap();
        assert!(tabs.contains("共 1 个标签页"), "{tabs}");

        // Takeover while wait_for is blocked inside the browser.
        let waiting = tokio::spawn(call("wait_for", json!({"text": "never", "timeoutMs": 60000})));
        tokio::time::sleep(Duration::from_millis(500)).await;
        app.handle("view/message", json!({"data": {"type": "forceUnlock"}})).await.unwrap();
        assert!(waiting.await.unwrap().unwrap_err().message.starts_with("USER_TAKEOVER"));
        app.handle("view/message", json!({"data": {"type": "input", "event": {"type": "mouseMoved", "x": 5, "y": 5}}}))
            .await
            .unwrap();
        assert_eq!(call("click", json!({"ref": button})).await.unwrap_err().code, rpc::PAUSED_BY_USER);
        call("resume", json!({})).await.unwrap();

        app.handle("shutdown", Value::Null).await.unwrap();
        let posts = posts.lock().unwrap();
        for kind in ["cursor", "location", "lock"] {
            assert!(posts.iter().any(|p| p["type"] == kind), "no {kind} post");
        }
    }

    #[tokio::test]
    async fn line_dispatch_answers_requests() {
        let (app, mut rx, _dir) = app(true);
        app.handle_line(br#"{"jsonrpc":"2.0","id":1,"method":"nope"}"#);
        app.handle_line(b"garbage");
        let mut lines = Vec::new();
        while lines.len() < 2 {
            lines.push(serde_json::from_str::<Value>(&rx.recv().await.unwrap()).unwrap());
        }
        assert!(lines.iter().any(|l| l["id"] == 1 && l["error"]["code"] == rpc::METHOD_NOT_FOUND));
        assert!(lines.iter().any(|l| l["id"].is_null() && l["error"]["code"] == rpc::PARSE_ERROR));
    }
}
