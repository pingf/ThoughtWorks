# ide-api 后端适配文档

> 面向后端实现者（Rust：Tauri 2 命令 和/或 salvo 独立服务）。
> 前端包：`src/packages/ide-api`（`@thoughtworks/ide-api`）。
> 约定全部来源于 OpenIDEA（`references/openidea`，只读参考），文中路径均相对该目录，除非以 `src/` 开头。

---

## 1. 总览

前端功能代码只调用 `commands.xxx(...)` 与 `onIdeEvent(...)`；底下的传输层（Transport）可替换，后端只需实现**同一份契约**：命令名 + camelCase 参数对象 → `IdeResult<T>`，外加单一事件流 `IdeEvent` 与按请求的流式 `Channel<T>`。

```mermaid
graph TD
    F[React 功能代码] --> C["commands.vcsLog(repo, query) 等"]
    F --> E["onIdeEvent(type 或 *)"]
    C --> K["call() 解包 Result 并抛 IpcError"]
    C --> I["invoke(cmd, args)"]
    I --> R{"setInvokeRoute 路由钩子"}
    R -->|返回 Promise| X[其他目标 例如 remote dev]
    R -->|返回 null| T{"当前 Transport"}
    E --> T
    T -->|tauriTransport| TA["@tauri-apps/api invoke 与 Channel 加 窗口级 ide://event"]
    T -->|httpTransport| HT["POST /invoke/cmd 加 WebSocket /events"]
    T -->|memoryTransport| MT[内存 handlers 用于测试与 mock]
    TA --> RT["src-tauri 命令 薄适配"]
    HT --> RS["salvo 分发器 薄适配"]
    RT --> OPS["ide-host ops 共享实现层"]
    RS --> OPS
    OPS --> CORE["ide-core: IdeError IdeEvent RequestId"]
```

| 层 | 前端 | 后端 |
| --- | --- | --- |
| 绑定 | `commands`（现为手写子集，未来由 tauri-specta 生成的 `bindings.ts` 替换） | `#[tauri::command] #[specta::specta]` |
| 运行时 | `call` / `IpcError` / `isCancelled` / `unavailableText` / `nextRequestId` / `onIdeEvent` / `ideEventsReady` / `emitLocalIdeEvent` / `isTauri` / `Channel` | `IdeResult<T>`、`EventSink`、`Requests`、`ops::Channel<T>` |
| 传输 | `tauriTransport()` / `httpTransport()` / `memoryTransport()` / `autoTransport()` | Tauri IPC / salvo HTTP+WS |

`autoTransport({ httpBaseUrl? })`：在 Tauri webview 内（`window.__TAURI_INTERNALS__` 存在）用 Tauri；否则给了 `httpBaseUrl` 用 HTTP；都没有则所有命令返回 `unavailable`。不依赖 `import.meta.env`。

---

## 2. 命名与序列化约定

| 项 | 规则 | 依据 |
| --- | --- | --- |
| 命令名 | Rust 函数名 snake_case，即 IPC 命令名：`vcs_log` | `src-tauri/src/commands/mod.rs` `collect_commands!` |
| 前端函数名 | 命令名转 camelCase：`commands.vcsLog` | tauri-specta 生成规则 |
| 参数 | **位置参数** → **命名参数对象**，键为 Rust 参数名的 camelCase：`vcsLog(repo, query)` → `invoke("vcs_log", { repo, query })`；`docEdit(doc, baseVersion, changes)` → `{ doc, baseVersion, changes }`（Rust 参数 `base_version`） | Tauri 2 默认对命令参数做 camelCase |
| 注入参数 | `window: tauri::Window`、`state: State<'_, AppState>` 不出现在前端签名里 | Tauri |
| 结构体字段 | `#[serde(rename_all = "camelCase")]`；枚举值 `rename_all = "camelCase"`（`ErrorKind::OutOfSync` → `"outOfSync"`） | `crates/ide-core/src/error.rs` |
| 标签联合 | `#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]`（`IdeEvent`、`SearchEvent`）；`SearchScope` 用 `tag = "kind"` | `crates/ide-core/src/event.rs` |
| `Option<T>` | 输出为 `null`；**输入可为 `null` 或缺省**。前端位置参数总是发送（`vcsBranchInfo(null)` 发 `{ repo: null }`），后端读取时缺省视为 `null`（OpenIDEA `rpc.rs` `Call::arg`：missing = null） | `crates/ide-host/src/rpc.rs` |
| 可选字段 | 带 `#[serde(default)]` 的字段在 TS 里是 `field?: T`（如 `LogQuery.order?`、整个 `DataSource` 的字段） | bindings.ts |
| `()` | 不可失败命令返回 `void`（JSON `null`）；可失败命令 `IdeResult<()>` 在 TS 里是 `Result<null>` | bindings.ts |
| `IpcPath` | 路径字段一律 `IpcPath`：输出时 `/` 分隔（Windows `C:\a\b`、`\\?\C:\a\b` → `C:/a/b`）；输入路径无需处理（Windows 接受 `/`）。参数用 `PathBuf` 即可 | `crates/ide-core/src/ipc_path.rs` |
| 位置坐标 | `Pos { line, col }`：**0-based 行 + UTF-16 列**；`TextChange { from, to }` 是整文档 **UTF-16 偏移** | `crates/ide-core/src/text.rs`、`crates/ide-text` |
| 时间 | epoch 毫秒，字段以 `Ms` 结尾（`timeMs`、`mtimeMs`、`sinceMs`），`Option<i64>` → `number \| null` | bindings.ts |
| 64 位整数 | `u64`/`i64` 导出为 `number`：`Builder::dangerously_cast_bigints_to_number()`。约束：值必须 ≤ 2^53（id、大小、毫秒时间都满足） | `src-tauri/src/lib.rs` `specta_builder()` |
| id 类型 | `RequestId`/`TaskId`/`DocId`/`ServerId`… 是 newtype（`u32`/`u64`），TS 为 `number` 别名 | `crates/ide-core/src/ids.rs` |

---

## 3. 结果与错误

### 3.1 形状

- Rust：每个可失败命令返回 `IdeResult<T> = Result<T, IdeError>`。
- Tauri IPC：`Ok(v)` 解析为 `v`；`Err(e)` 以 **普通对象** `{ kind, message }` reject。tauri-specta 的 `typedError` 把它包成 `{ status: "error", error }`；若 reject 的是 `Error` 实例（IPC 自身故障）则继续抛出。
- 前端：`commands.x()` → `Promise<Result<T>>`；`await call(commands.x())` 成功返回 `T`、失败抛 `IpcError`（`kind` + `message`）。
- 不可失败命令（Rust 直接返回 `T`）在前端是 `Promise<T>`；本包中若传输层失败（如 HTTP 不可达），会以 `IpcError(kind: "unavailable")` reject。

```rust
// crates/ide-core/src/error.rs（同 OpenIDEA）
#[derive(Clone, Debug, thiserror::Error, Serialize, Deserialize, specta::Type)]
#[error("{kind:?}: {message}")]
pub struct IdeError { pub kind: ErrorKind, pub message: String }

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub enum ErrorKind { NotFound, AlreadyExists, PermissionDenied, InvalidInput, OutOfSync,
                     Cancelled, Unavailable, Io, Protocol, Internal }
```

各 crate 内部保留丰富的错误类型，只在公共边界转换（`From<std::io::Error>`：NotFound/AlreadyExists/PermissionDenied/InvalidInput|InvalidData 对应映射，其余 `Io`）。

### 3.2 各 kind 的语义与前端处理

| kind | 后端何时返回 | 前端处理 | HTTP 建议状态码 |
| --- | --- | --- | --- |
| `notFound` | 文件/文档/数据源不存在；窗口无项目（`"no project is open in this window"`） | 提示或静默降级 | 404 |
| `alreadyExists` | 创建/重命名目标已存在 | 提示改名 | 409 |
| `permissionDenied` | 只读、无权限；`db_connect` 缺/错密码 | `db_connect`：弹密码框；其余提示 | 403（鉴权失败用 401） |
| `invalidInput` | 参数反序列化失败（`"argument {name}: …"`）、越界、正则非法 | 表单校验提示 | 400 |
| `outOfSync` | `doc_edit` 的 `baseVersion` ≠ 当前版本 | **触发重同步**（等 `docPatched` 或 `doc_snapshot`，见 §8），不提示用户 | 409 |
| `cancelled` | 请求被 `cancel_request` 取消 | **静默**（`isCancelled(e)` 时不弹错） | 499（非标准，nginx 约定） |
| `unavailable` | 外部工具不可用（git、语言服务器、调试器），或命令在该后端不存在 | `unavailableText(e, fallback)`：消息形如 `"<server> doesn't support <feature>"` 时原样显示，否则显示 fallback | 503（命令不存在用 501） |
| `io` | 其他 I/O 错误 | 显示 message | 500 |
| `protocol` | 外部协议/远端回复不合法 | 显示 message | 502 |
| `internal` | bug、任务 panic、序列化失败 | 显示 message 并记录日志 | 500 |

**HTTP 传输下客户端以 body 为准**：只要 body 是 `{status:"ok",data}` / `{status:"error",error}`，状态码不影响结果（测试覆盖了 500 + ok body 的情况）。只有 body 不是该形状（如网关返回 HTML）时才按状态码兜底映射：400→invalidInput、401/403→permissionDenied、404→notFound、409→alreadyExists、499→cancelled、501/502/503→unavailable，其余 5xx→internal、其他→protocol。

---

## 4. 窗口 / 项目归属

OpenIDEA 一窗口一项目：`Host` 内 `projects: HashMap<window label, Arc<Project>>`。

- **Tauri**：项目相关命令都注入 `window: tauri::Window`，以 `window.label()` 调用 `ops`：`host.project(window)` → `projects.get(owner(window))`，找不到返回 `notFound("no project is open in this window")`（`crates/ide-host/src/lib.rs`）。
- **owner 规则**：设置窗口 label 为 `settings-<parent>`，归属其父窗口：`owner_window("settings-main") == "main"`（`src-tauri/src/windows.rs` `settings_parent`、`src-tauri/src/state.rs` `AppState::owner_window`）。因此设置窗口里的 `project_current`/`settings_get` 返回父窗口的项目。
- **事件**：项目内事件经项目的 sink `emit_to(label)` 只发给该窗口；全局事件（如全局设置变更）广播。
- **HTTP**：每个请求带 `x-ide-window: <label>`，WebSocket 用 `GET /events?window=<label>`。后端把它当作 Tauri 的 `window.label()`，同样经 owner 规则解析。缺省时建议视为 `main`。
- **页面标识**：`x-ide-client: <uuid>` 与 `?client=<uuid>` 标识一个页面（同一窗口刷新后是新页面）。channel 帧必须发回**传入该 channel 的那个页面**的 socket（见 §6），事件按 window 分发。
- 安全：`x-ide-window` 是客户端声明的，不是鉴权。见 §10.3 的本地 token。

---

## 5. 可取消请求

约定（`src-tauri/src/commands/mod.rs` 注释）：可取消的命令带一个 **UI 分配**的 `request: RequestId` 参数，通过 `cancel_request(id)` 取消（与普通命令同路径，HTTP 下就是 `POST /invoke/cancel_request {"id": n}`）。

- **随机起点**：`nextRequestId()` 从 `1 + random(0x7000_0000)` 起递增。原因：id 由后端所有窗口共享，且后端记得“早到的取消”，页面刷新后若从 1 开始，可能命中别的窗口/上一页面留下的记忆。
- **早到的取消**：UI 先显示任务（带 Cancel），然后还在 await 别的（保存文档、排队），或命令在 `begin` 前要等别的东西——此时取消先到。后端记住它（TTL 120 s，最多 1024 条，超出丢最旧），请求 `begin` 时立即处于已取消状态；**只生效一次**。已结束的请求再被取消不影响（会进入记忆队列，随 TTL 清理）。同 id 再次 `begin` 会取消旧的。
- 结束：命令完成后必须 `end(id)`（OpenIDEA `ops::search::start` 在流结束后 `host.end_request(request)`）。
- 取消后的返回：`Err(IdeError::cancelled())`（`kind: cancelled, message: "cancelled"`），或像 `search_start` 那样正常结束并在 `done.summary.cancelled = true`。

```rust
// crates/ide-host/src/requests.rs（与 OpenIDEA 相同的语义）
const EARLY_CANCEL_TTL: Duration = Duration::from_secs(120);
const EARLY_CANCEL_MAX: usize = 1024;

#[derive(Default)]
pub struct Requests { inner: Mutex<Inner> }
#[derive(Default)]
struct Inner { running: HashMap<RequestId, CancellationToken>, early: VecDeque<(RequestId, Instant)> }

impl Requests {
    pub fn begin(&self, id: RequestId) -> CancellationToken {
        let token = CancellationToken::new();
        let mut inner = self.inner.lock();
        inner.prune(Instant::now());
        if let Some(i) = inner.early.iter().position(|(e, _)| *e == id) {
            inner.early.remove(i);
            token.cancel();                       // 取消早于请求：一开始就是已取消
            return token;
        }
        if let Some(old) = inner.running.insert(id, token.clone()) { old.cancel(); }
        token
    }
    pub fn end(&self, id: RequestId) { self.inner.lock().running.remove(&id); }
    pub fn cancel(&self, id: RequestId) {
        let mut inner = self.inner.lock();
        match inner.running.remove(&id) {
            Some(t) => t.cancel(),
            None => { let now = Instant::now(); inner.early.push_back((id, now)); inner.prune(now); }
        }
    }
}
```

Tauri 命令（薄适配）：

```rust
#[tauri::command]
#[specta::specta]
pub fn cancel_request(state: State<'_, AppState>, id: RequestId) {
    state.host.cancel_request(id);
}

#[tauri::command]
#[specta::specta]
pub async fn search_start(window: Window, state: State<'_, AppState>, request: RequestId,
                          query: SearchQuery, on_event: Channel<SearchEvent>) -> IdeResult<()> {
    let emit = Arc::new(move |e| { let _ = on_event.send(e); });
    ide_host::ops::search::start(&state.host, window.label(), request, query, emit).await
}

// ops 层（Tauri 与 salvo 共用）
pub async fn start(host: &Host, window: &str, request: RequestId, query: SearchQuery,
                   on_event: Emit<SearchEvent>) -> IdeResult<()> {
    let project = host.project(window)?;
    let cancel = host.begin_request(request);
    let summary = host.blocking(move || search(&project, &query, &cancel, &on_event)).await;
    host.end_request(request);                 // 无论成败都要 end
    on_event(SearchEvent::Done { summary: summary? });
    Ok(())
}
```

salvo handler（同一个 `Requests`，见 §10.2 分发器）：

```rust
d.add("cancel_request", |c| async move {
    c.host.cancel_request(c.arg::<RequestId>("id")?);
    Ok(())
});
```

`cancel_request` 本身不可失败（TS：`Promise<void>`）；对未知 id 也返回成功。

---

## 6. 流式：`Channel<T>`

- **Tauri**：参数类型 `tauri::ipc::Channel<T>`，前端传 `@tauri-apps/api/core` 的 `Channel`。本包的 `Channel` 与其公开面一致（`new Channel(onmessage?)`、`id`、`onmessage`），`tauriTransport` 在 invoke 时把它桥接成真正的 Tauri `Channel`，所以后端拿到的就是原生 `tauri::ipc::Channel`。
- **共享实现层**不依赖 Tauri：`ops::Emit<T> = Arc<dyn Fn(T) + Send + Sync>`（或 `ops::Channel<T>`）。Tauri 侧用 `commands::sender(channel)` 包一层；salvo 侧用 `Call::channel(name)` 包成 WS 帧发送（`crates/ide-host/src/ops/mod.rs`、`rpc.rs`）。
- **HTTP 编码**：顶层参数中的 Channel 被替换为 `{ "$channel": <id> }`（与 OpenIDEA `src/platform/remote.ts` `encodeArgs` 同规则；只处理顶层参数）。id 由客户端（每个页面）分配。后端读取：`args[name]["$channel"]` 为 `u64`，否则 `invalidInput("argument {name}: expected a channel")`。
- **WS channel 帧**：`{"kind":"channel","id":<id>,"data":<JSON 值>}`，发给传入该 channel 的页面（`x-ide-client`）。可选 `{"kind":"channel","id":n,"end":true}` 让客户端提前释放。
- **结束 / 错误语义**：**命令本身的返回值表示完成**。`search_start` 在发出 `done` 后才返回 `Ok(())`；出错则返回 `Err(IdeError)`，此后不再发帧。前端在命令 promise settle 后即可丢弃 channel。
- **HTTP 下的顺序保证**：channel 帧走 WS、回复走 HTTP，两条连接没有先后保证。后端在回复头加 `x-ide-channel-frames: <id>=<本次调用发送的帧数>[,<id>=<n>…]`，客户端在 resolve 前等待该数量的帧到达（上限 `channelDrainMs`，默认 5 s）。不发这个头也能工作，只是尾部帧可能晚于 promise resolve。
- **背压与批量**：高频流（搜索命中、终端字节、进程输出）走 Channel，**不要**走事件总线（`crates/ide-core/src/event.rs` 头注释）。建议：按文件或按 ~16 ms 合并一批再发（`SearchEvent::File` 本身就是“一个文件的所有命中”）；设置上限（`SearchQuery.maxMatches`，0 表示 10000）；WS 发送队列有界，满了就丢弃最旧的进度类帧，但不能丢结果帧——宁可降速（阻塞生产者）。

---

## 7. 事件总线

- 单一事件名 **`ide://event`**，载荷 `IdeEvent`（`src-tauri/src/events.rs` `IDE_EVENT`）。
- `IdeEvent`：`#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]` 的判别联合，前端按 `type` 分发，`"*"` 收全部。
- **窗口级**：前端用 `getCurrentWebviewWindow().listen(IDE_EVENT, …)`（全局 `listen` 会收到发给其他窗口的事件）。后端 `TauriSink { window: Some(label) }` 用 `app.emit_to(label, IDE_EVENT, &event)`，`None` 时 `app.emit` 广播。每个项目持有自己窗口的 sink；`host.window_sink(window)` 给“由该窗口启动的东西”（运行、终端、调试）用。
- **WS 帧**：`{"kind":"event","event":<IdeEvent>}`。按 `?window=` 路由：项目事件只发给该 window（含其 `settings-<window>`），广播事件发给全部。
- 本包已建模的事件：`fsChanged`、`docPatched`、`docDirty`、`docLanguage`、`diagnostics`、`task`、`indexState`、`vcsChanged`、`languageServer`、`languageServerRemoved`、`lspRefresh`、`terminalExited`、`runExited`、`notify`、`settingsChanged`、`projectRootsChanged`、`askpass`、`askpassDone`（字段与 OpenIDEA 完全一致；`debug`、`notebookKernel` 未建模）。
- **本地事件 `ide-api:reconnected`**（不是后端事件）：HTTP 传输 WS 断线后按指数退避重连（默认 250 ms 起，×2，上限 10 s，±25% 抖动），重连成功后在前端本地派发 `{ type: "ide-api:reconnected", attempt }`。后端**不应**发送这个类型。
- **重连后前端应重拉**（断线期间的事件已丢失，后端不做回放）：
  - `project_current`、`settings_get`（错过 `settingsChanged`）；
  - 每个打开文档的 `doc_snapshot`（错过 `docPatched`/`docDirty`/`docLanguage`；版本不一致即按 §8 重同步）；
  - `vcs_roots` / `vcs_branch_info` / 状态（错过 `vcsChanged`）；
  - 文件树已展开目录的 `fs_read_dir`（错过 `fsChanged`）；
  - 诊断（错过 `diagnostics`，由语言服务器重新推送或重新请求）；
  - 进行中的任务：断线期间的 `task` 进度视为未知；进行中的流式命令仍以 HTTP 回复为准。

---

## 8. 文档同步协议

规则（`crates/ide-text/src/lib.rs`、`crates/ide-workspace/src/documents.rs`、前端 `src/editor/core/sync/DocSync.ts`）：

- `doc_open(path) → DocumentInfo { id, text, version, … }`；`doc_snapshot(doc)` 返回同形的全量快照。
- `doc_edit(doc, baseVersion, changes: { changes: TextChange[] }) → number`（新版本）。
  - `changes` 有序、不重叠，**全部用原文档（`baseVersion` 时）的 UTF-16 坐标**（CodeMirror `ChangeSet` 语义），`from ≤ to ≤ len`，否则 `invalidInput`。
  - `baseVersion ≠ 当前版本` → `outOfSync`（`"change made against version {base}, document is at {cur}"`）。
  - 每次成功应用 **版本 +1**。
- 后端主动改文档（磁盘重载、格式化、重构、Replace in Files）→ 事件 `docPatched { doc, baseVersion, version, changes }`，前端在 `serverVersion == baseVersion` 时应用；早到的补丁暂存。
- 前端每文档同时只有一个 `doc_edit` 在途；收到 `outOfSync` 时：若对应 `docPatched` 已到，变换后重发；否则等 60 ms，仍未到则取 `doc_snapshot`，与已确认文本求差得出缺失补丁再变换重发；超过 5 次或异常则硬重同步（用快照覆盖本地）。
- 后端必须保证：**同一文档的 `docPatched` 版本连续**（不跳号），并且先更新版本再发事件。

```mermaid
sequenceDiagram
    participant UI as 前端 DocSync
    participant BE as 后端 Documents
    UI->>BE: doc_open(path)
    BE-->>UI: DocumentInfo version 5
    UI->>BE: doc_edit(doc, 5, changes A)
    BE-->>UI: 6
    Note over BE: 格式化 磁盘重载等后端修改
    BE--)UI: docPatched base 6 version 7 changes P
    UI->>BE: doc_edit(doc, 6, changes B)
    BE-->>UI: outOfSync 文档已在版本 7
    Note over UI: 已收到 P 则把 B 变换为 B2
    UI->>BE: doc_edit(doc, 7, changes B2)
    BE-->>UI: 8
    Note over UI: 若 60ms 内未收到 docPatched
    UI->>BE: doc_snapshot(doc)
    BE-->>UI: DocumentInfo text version
    Note over UI: 对快照求差得补丁 变换后重发
```

---

## 9. 命令对照表

`openidea` 列为参考实现位置（Tauri 薄适配 → 共享实现）。“remote” 表示 OpenIDEA 的远程服务器 `Dispatcher` 也提供此命令（`crates/ide-host/src/rpc.rs` `Dispatcher::standard` 或各 `ops::*::register`）——这些是 salvo 服务首批应提供的命令。

| 前端函数 | 命令 | 参数（顺序） | 返回 | fallible | 流式 | Tauri 命令 | 共享实现 | remote |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `appInfo` | `app_info` | — | `AppInfo` | 否 | 否 | `src-tauri/src/commands/app.rs` | （内联） | 否 |
| `openProject` | `open_project` | `path` | `ProjectInfo_Serialize` | 是 | 否 | `commands/app.rs` → `src-tauri/src/state.rs` | `crates/ide-host/src/ops/project.rs` `open` / `info` | 是 |
| `projectCurrent` | `project_current` | — | `{root,name,isGit,settings} \| null` | 否 | 否 | `commands/app.rs` | `ops/project.rs` `current` | 是 |
| `closeProject` | `close_project` | — | `void` | 否 | 否 | `commands/app.rs`、`state.rs` | `crates/ide-host/src/lib.rs` `Host::close_project` | 是 |
| `settingsGet` | `settings_get` | — | `Settings_Serialize` | 否 | 否 | `commands/app.rs` | `ops/project.rs` `settings` | 是 |
| `cancelRequest` | `cancel_request` | `id` | `void` | 否 | 否 | `commands/app.rs` | `ide-host/src/lib.rs` → `requests.rs` | 是 |
| `cancelTask` | `cancel_task` | `id` | `boolean` | 否 | 否 | `commands/app.rs` | `crates/ide-core/src/task.rs` `cancel` | 是 |
| `logFrontend` | `log_frontend` | `level, message` | `void` | 否 | 否 | `commands/app.rs` | （`tracing`） | 否 |
| `fsReadDir` | `fs_read_dir` | `path` | `FileEntry[]` | 是 | 否 | `src-tauri/src/commands/fs.rs` | `crates/ide-host/src/ops/fs.rs` `read_dir` | 是 |
| `fsCreateFile` | `fs_create_file` | `path` | `null` | 是 | 否 | `commands/fs.rs` | `ops/fs.rs` `create_file` | 是 |
| `fsCreateDir` | `fs_create_dir` | `path` | `null` | 是 | 否 | `commands/fs.rs` | `ide_vfs::create_dir` | 是 |
| `fsRename` | `fs_rename` | `from, to` | `null` | 是 | 否 | `commands/fs.rs` | `ide_vfs::rename` | 是 |
| `fsDelete` | `fs_delete` | `path` | `null` | 是 | 否 | `commands/fs.rs` | `ops/fs.rs` `delete` | 是 |
| `fsReadText` | `fs_read_text` | `path` | `string` | 是 | 否 | `commands/fs.rs` | `ops/fs.rs` `read_text` | 是 |
| `docOpen` | `doc_open` | `path` | `DocumentInfo` | 是 | 否 | `src-tauri/src/commands/doc.rs` | `crates/ide-host/src/ops/doc.rs` `open` | 是 |
| `docClose` | `doc_close` | `doc` | `null` | 是 | 否 | `commands/doc.rs` | `ops/doc.rs` `close` | 是 |
| `docEdit` | `doc_edit` | `doc, baseVersion, changes` | `number` | 是 | 否 | `commands/doc.rs` | `ops/doc.rs` `edit` → `ide-workspace/src/documents.rs` | 是 |
| `docSave` | `doc_save` | `doc` | `null` | 是 | 否 | `commands/doc.rs` | `ops/doc.rs` `save` | 是 |
| `docSnapshot` | `doc_snapshot` | `doc` | `DocumentInfo` | 是 | 否 | `commands/doc.rs` | `ops/doc.rs` `snapshot` | 是 |
| `vcsRoots` | `vcs_roots` | — | `VcsRoot[]` | 是 | 否 | `src-tauri/src/commands/vcs.rs` | `crates/ide-host/src/ops/vcs/commands.rs` `vcs_roots` | 是 |
| `vcsBranchInfo` | `vcs_branch_info` | `repo` | `BranchInfo` | 是 | 否 | `commands/vcs.rs` | `ops/vcs/commands.rs` `vcs_branch_info` | 是 |
| `vcsLog` | `vcs_log` | `repo, query` | `Commit[]` | 是 | 否 | `commands/vcs.rs` | `ops/vcs/commands.rs` `vcs_log` | 是 |
| `vcsCommitFiles` | `vcs_commit_files` | `repo, commit` | `ChangedFile[]` | 是 | 否 | `commands/vcs.rs` | `ops/vcs/commands.rs` `vcs_commit_files` | 是 |
| `vcsBranches` | `vcs_branches` | `repo` | `Branch[]` | 是 | 否 | `commands/vcs.rs` | `ops/vcs/commands.rs` `vcs_branches` | 是 |
| `vcsConfigGet` | `vcs_config_get` | `repo, key` | `string \| null` | 是 | 否 | `commands/vcs.rs` | `ops/vcs/commands.rs` `vcs_config_get` | 是 |
| `vcsTags` | `vcs_tags` | `repo` | `string[]` | 是 | 否 | `commands/vcs.rs` | `ops/vcs/commands.rs` `vcs_tags` | 是 |
| `dbSources` | `db_sources` | — | `DataSource[]` | 是 | 否 | `src-tauri/src/commands/db.rs` | `crates/ide-db/src/lib.rs` `sources` | 否 |
| `dbSaveSources` | `db_save_sources` | `sources` | `null` | 是 | 否 | `commands/db.rs` | `ide-db/src/lib.rs` `save_sources` | 否 |
| `dbTest` | `db_test` | `source, password, sshSecret` | `string`（服务器版本） | 是 | 否 | `commands/db.rs` | `ide-db/src/lib.rs` `test` | 否 |
| `dbConnect` | `db_connect` | `id` | `null` | 是 | 否 | `commands/db.rs` | `ide-db/src/lib.rs` `pool`（`conn.rs` `connect`） | 否 |
| `dbDisconnect` | `db_disconnect` | `id` | `null` | 是 | 否 | `commands/db.rs` | `ide-db/src/lib.rs` `disconnect` | 否 |
| `searchStart` | `search_start` | `request, query, onEvent` | `null` | 是 | `onEvent: Channel<SearchEvent>` | `src-tauri/src/commands/search.rs` | `crates/ide-host/src/ops/search.rs` `start` | 是 |

补充：`repo: string | null` 为 `Option<PathBuf>`，`null` 表示主仓库。`LogQuery.limit == 0` 表示不限（`crates/ide-vcs/src/lib.rs`），前端 `logQuery()` 默认 `skip: 0, limit: 300`。`DataSource.vendor` 为 `""` 时表示驱动本身；预设见本包 `DB_VENDORS` / `vendorPreset()`（16 个厂商，数据同 OpenIDEA `src/features/database/vendors.ts`）。

机器可读版本：`npm run commands:json`（`COMMANDS` 元数据：`name`、`cmd`、`params`、`fallible`、`channels`、`streaming`、`cancellable`、`domain`）。

---

## 10. Rust 骨架

### 10.1 Tauri 2 + tauri-specta

建议版本（2026-10-31 用 `cargo search` / `cargo info` 核实）：`tauri = "2"`（当前 2.12.4；crates.io 最新是 `3.0.0-alpha.5`，**不要**用 alpha），`tauri-specta = "=2.0.0-rc.26"`（features `derive`, `typescript`），`specta = "=2.0.0-rc.27"`（feature `derive`），`specta-typescript = "0.0.14"`。specta 系列是 rc 版本，需**精确锁定**且三者互相兼容——OpenIDEA 锁的是 `tauri-specta`/`specta` `=2.0.0-rc.25` + `specta-typescript 0.0.12`；上面的最新组合**尚未实际编译验证**，若不兼容就退回 OpenIDEA 的组合。前端 `@tauri-apps/api` 2.12.4。

```rust
// src-tauri/src/commands/vcs.rs — 薄适配：解析窗口，调用共享 ops
use ide_core::IdeResult;
use ide_vcs::{Commit, LogQuery};
use std::path::PathBuf;
use tauri::{State, Window};

#[tauri::command]
#[specta::specta]
pub async fn vcs_log(
    window: Window,
    state: State<'_, AppState>,
    repo: Option<PathBuf>,
    query: LogQuery,
) -> IdeResult<Vec<Commit>> {
    ide_host::ops::vcs::vcs_log(&state.host, window.label(), repo, query).await
}

// src-tauri/src/commands/mod.rs
pub fn builder() -> tauri_specta::Builder<tauri::Wry> {
    tauri_specta::Builder::<tauri::Wry>::new().commands(tauri_specta::collect_commands![
        app::app_info, app::open_project, app::project_current, app::close_project,
        app::settings_get, app::cancel_request, app::cancel_task, app::log_frontend,
        fs::fs_read_dir, fs::fs_create_file, fs::fs_create_dir, fs::fs_rename, fs::fs_delete, fs::fs_read_text,
        doc::doc_open, doc::doc_close, doc::doc_edit, doc::doc_save, doc::doc_snapshot,
        vcs::vcs_roots, vcs::vcs_branch_info, vcs::vcs_log, vcs::vcs_commit_files,
        vcs::vcs_branches, vcs::vcs_config_get, vcs::vcs_tags,
        db::db_sources, db::db_save_sources, db::db_test, db::db_connect, db::db_disconnect,
        search::search_start,
    ])
}

// src-tauri/src/lib.rs
pub fn specta_builder() -> tauri_specta::Builder<tauri::Wry> {
    // IdeEvent 不是任何命令的参数/返回值，需显式导出；u64 等导出为 number
    commands::builder().typ::<ide_core::IdeEvent>().dangerously_cast_bigints_to_number()
}

pub fn export_bindings(builder: &tauri_specta::Builder<tauri::Wry>) {
    builder
        .export(
            specta_typescript::Typescript::default()
                .header("// @ts-nocheck\n/* eslint-disable */\n// Generated by tauri-specta. Do not edit."),
            concat!(env!("CARGO_MANIFEST_DIR"), "/../app/src/bindings.ts"),
        )
        .expect("failed to export TypeScript bindings");
}

pub fn run() {
    let builder = specta_builder();
    #[cfg(debug_assertions)]
    export_bindings(&builder);              // 调试构建启动时重新生成
    tauri::Builder::default()
        .invoke_handler(builder.invoke_handler())
        .setup(move |app| { builder.mount_events(app); /* manage(AppState) */ Ok(()) })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

// src-tauri/tests/export_bindings.rs —— CI / `cargo test --test export_bindings` 生成
#[test]
fn export_bindings() { app_lib::export_bindings(&app_lib::specta_builder()); }
```

事件 sink（与 OpenIDEA `src-tauri/src/events.rs` 相同）：

```rust
pub const IDE_EVENT: &str = "ide://event";
pub struct TauriSink { pub app: AppHandle, pub window: Option<String> }
impl ide_core::EventSink for TauriSink {
    fn emit(&self, event: IdeEvent) {
        let r = match &self.window {
            Some(label) => self.app.emit_to(label.as_str(), IDE_EVENT, &event),
            None => self.app.emit(IDE_EVENT, &event),
        };
        if let Err(e) = r { tracing::warn!("failed to emit ide event: {e}"); }
    }
}
```

**用生成的 `bindings.ts` 替换手写 `commands` 的步骤**：

1. `cargo test --test export_bindings` 生成 `bindings.ts`（含 `commands`、全部类型、`typedError`）。
2. 生成文件 `import { invoke as __TAURI_INVOKE, Channel } from "@tauri-apps/api/core"`。让它经过本包的路由与传输：在 Vite 中只为该文件把 `@tauri-apps/api/core` 指向 `@thoughtworks/ide-api/tauri-core`（导出 `invoke`、`Channel`、`setInvokeRoute`），或生成后改写这一行 import。纯 Tauri 部署也可不改（直接走 Tauri IPC，但失去 HTTP/内存传输与路由钩子）。
3. 在 `src/packages/ide-api/src/domains/index.ts` 改为 `export { commands } from "<bindings>"`，类型从 `bindings` 再导出（`export type * from`），删除 `src/types/*` 中与之重复的手写类型。`COMMANDS` 元数据：生成的函数没有元数据——保留 `domains/*.ts` 仅用于契约测试，或从 `collect_commands!` 侧导出命令表（见 §11）。
4. 运行时（`call`、`IpcError`、`isCancelled`、`unavailableText`、`nextRequestId`、`onIdeEvent`、`ideEventsReady`、`emitLocalIdeEvent`、`isTauri`、传输层）**保持不变**，功能代码无需改动。
5. `npm run typecheck && npm test`；`test/contract.test.ts` 中的契约表会暴露任何改名/参数顺序变化。

### 10.2 salvo 独立服务

版本（2026-10-31 `cargo info salvo` 核实）：`salvo = { version = "1.0.1", features = ["websocket", "cors", "affix-state"] }`（默认 features 已含 `server`、`http1`、`http2`）。另需 `tokio`（`rt-multi-thread`, `macros`）、`serde`/`serde_json`、`futures-util`、`parking_lot`、`tokio-util`（`CancellationToken`）、`uuid`（token）。**以下为骨架/伪代码，未对 salvo 1.0.1 实际编译**，API 细节（`#[handler]`、`WebSocketUpgrade`、`affix_state`、`Cors`）以 docs.rs 为准。

分层建议（对应 OpenIDEA `ide-host::ops` + `src-tauri/commands` 薄适配 + `ide-host::rpc::Dispatcher`）：

```text
crates/ide-core      IdeError / ErrorKind / IdeEvent / ids / EventSink / Pos / TextChange
crates/ide-host      Host（窗口→项目、Requests、sinks） + ops/*（真正实现，参数：&Host, window: &str, 命令参数, Emit<T>）
                     + dispatch.rs（按命令名分发：Call::arg / Call::channel，与 OpenIDEA rpc.rs 同形）
src-tauri            #[tauri::command] 薄适配 → ops；TauriSink
crates/ide-server    salvo：/invoke/{cmd} → dispatch；/events WS；WsSink
```

同一个 `ops` 函数被三处调用：Tauri 命令、salvo 分发器、（可选）SSH 远程 JSON-RPC。只在适配层处理“窗口怎么来”“流怎么发”。

```rust
// crates/ide-host/src/dispatch.rs —— 与 OpenIDEA rpc.rs 的 Call / Dispatcher 同形，传输无关
pub struct Call {
    pub host: Arc<Host>,
    pub window: String,
    pub args: serde_json::Value,
    pub frames: Arc<dyn Fn(u64, serde_json::Value) + Send + Sync>, // 由传输层提供：发 channel 帧
    pub sent: Arc<Mutex<HashMap<u64, u64>>>,                        // 每个 channel 已发帧数
}
impl Call {
    /// 缺省 = null，所以 Option 参数可省略
    pub fn arg<T: DeserializeOwned>(&self, name: &str) -> IdeResult<T> {
        let v = self.args.get(name).cloned().unwrap_or(Value::Null);
        serde_json::from_value(v).map_err(|e| IdeError::invalid(format!("argument {name}: {e}")))
    }
    /// `{ "$channel": id }` → Emit<T>
    pub fn channel<T: Serialize + 'static>(&self, name: &str) -> IdeResult<ops::Emit<T>> {
        let id = self.args.get(name).and_then(|v| v.get("$channel")).and_then(Value::as_u64)
            .ok_or_else(|| IdeError::invalid(format!("argument {name}: expected a channel")))?;
        let (frames, sent) = (self.frames.clone(), self.sent.clone());
        Ok(Arc::new(move |data: T| {
            if let Ok(v) = serde_json::to_value(&data) {
                *sent.lock().entry(id).or_default() += 1;
                frames(id, v);
            }
        }))
    }
}

pub fn standard() -> Dispatcher {
    let mut d = Dispatcher::default();
    d.add("project_current", |c| async move { Ok(ops::project::current(&c.host, &c.window)) })
     .add("cancel_request", |c| async move { c.host.cancel_request(c.arg("id")?); Ok(()) })
     .add("fs_read_dir", |c| async move { ops::fs::read_dir(&c.host, &c.window, c.arg("path")?) })
     .add("doc_edit", |c| async move {
         ops::doc::edit(&c.host, &c.window, c.arg("doc")?, c.arg("baseVersion")?, c.arg("changes")?)
     })
     .add("vcs_log", |c| async move {
         ops::vcs::vcs_log(&c.host, &c.window, c.arg("repo")?, c.arg("query")?).await
     })
     .add("search_start", |c| async move {
         let on_event = c.channel("onEvent")?;
         ops::search::start(&c.host, &c.window, c.arg("request")?, c.arg("query")?, on_event).await
     });
    // …其余命令；参数名用 camelCase，与前端 COMMANDS.params 一致
    d
}
```

```rust
// crates/ide-server/src/main.rs —— salvo 适配
use salvo::prelude::*;
use salvo::websocket::{Message, WebSocketUpgrade};
use salvo::cors::Cors;

struct App { host: Arc<Host>, dispatcher: Dispatcher, hub: Arc<Hub>, token: String }
/// Hub：client id → WS 发送端（mpsc，有界）+ 所属 window；按 window 发事件，按 client 发 channel 帧
struct Hub { clients: RwLock<HashMap<String, Client>> }
struct Client { window: String, tx: tokio::sync::mpsc::Sender<String> }

fn window_of(req: &Request) -> String {
    req.header::<String>("x-ide-window").unwrap_or_else(|| "main".into())
}

#[handler]
async fn invoke(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    let app = depot.obtain::<Arc<App>>().unwrap().clone();
    if !authorized(req, &app.token) {                    // Bearer token 或 ?token=
        return reply(res, StatusCode::UNAUTHORIZED, Err(IdeError::new(ErrorKind::PermissionDenied, "bad token")));
    }
    let cmd = req.param::<String>("cmd").unwrap_or_default();
    let window = app.host.owner_window(&window_of(req)).to_owned();   // settings-<parent> → parent
    let client = req.header::<String>("x-ide-client").unwrap_or_default();
    let args: Value = match req.parse_json().await {
        Ok(v) => v,
        Err(e) => return reply(res, StatusCode::BAD_REQUEST, Err(IdeError::invalid(format!("arguments: {e}")))),
    };
    let Some(handler) = app.dispatcher.get(&cmd) else {
        return reply(res, StatusCode::NOT_IMPLEMENTED,
                     Err(IdeError::unavailable(format!("command {cmd} is not available"))));
    };
    let hub = app.hub.clone();
    let sent = Arc::new(Mutex::new(HashMap::new()));
    let frames = Arc::new(move |id: u64, data: Value| {
        hub.send_to_client(&client, json!({ "kind": "channel", "id": id, "data": data }).to_string());
    });
    let result = handler(Call { host: app.host.clone(), window, args, frames, sent: sent.clone() }).await;
    let counts = sent.lock().iter().map(|(id, n)| format!("{id}={n}")).collect::<Vec<_>>().join(",");
    if !counts.is_empty() { res.add_header("x-ide-channel-frames", counts, true).ok(); }
    let status = match &result { Ok(_) => StatusCode::OK, Err(e) => status_of(e.kind) };
    reply(res, status, result);
}

fn reply(res: &mut Response, status: StatusCode, r: IdeResult<Value>) {
    res.status_code(status);
    res.render(Json(match r {
        Ok(data) => json!({ "status": "ok", "data": data }),
        Err(error) => json!({ "status": "error", "error": error }),
    }));
}

fn status_of(k: ErrorKind) -> StatusCode {
    use ErrorKind::*;
    match k {
        NotFound => StatusCode::NOT_FOUND, AlreadyExists | OutOfSync => StatusCode::CONFLICT,
        PermissionDenied => StatusCode::FORBIDDEN, InvalidInput => StatusCode::BAD_REQUEST,
        Cancelled => StatusCode::from_u16(499).unwrap(), Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        Protocol => StatusCode::BAD_GATEWAY, Io | Internal => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

#[handler]
async fn events(req: &mut Request, depot: &mut Depot, res: &mut Response) -> Result<(), StatusError> {
    let app = depot.obtain::<Arc<App>>().unwrap().clone();
    if !authorized(req, &app.token) { return Err(StatusError::unauthorized()); }
    let window = req.query::<String>("window").unwrap_or_else(|| "main".into());
    let client = req.query::<String>("client").unwrap_or_default();
    WebSocketUpgrade::new().upgrade(req, res, move |ws| async move {
        let (mut sink, mut stream) = ws.split();
        let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(1024);   // 有界：背压
        app.hub.register(&client, &window, tx);
        let writer = tokio::spawn(async move {
            while let Some(text) = rx.recv().await {
                if sink.send(Message::text(text)).await.is_err() { break; }
            }
        });
        while let Some(Ok(_msg)) = stream.next().await {}                // 客户端不发业务帧
        app.hub.unregister(&client);
        writer.abort();
    }).await
}

/// 事件 sink：项目事件发给 window（及其 settings-<window>），None 广播
struct WsSink { hub: Arc<Hub>, window: Option<String> }
impl ide_core::EventSink for WsSink {
    fn emit(&self, event: IdeEvent) {
        let frame = json!({ "kind": "event", "event": event }).to_string();
        match &self.window {
            Some(w) => self.hub.send_to_window(w, frame),
            None => self.hub.broadcast(frame),
        }
    }
}

#[tokio::main]
async fn main() {
    let token = std::env::var("IDE_TOKEN").unwrap_or_else(|_| uuid::Uuid::new_v4().to_string());
    // HostConfig.sink_for = |window| Arc::new(WsSink { hub, window: Some(window.into()) })
    let app = Arc::new(App { /* host, dispatcher: dispatch::standard(), hub, token */ });
    let cors = Cors::new()
        .allow_origin(["http://localhost:5173", "tauri://localhost"])   // 只放行开发前端与 Tauri
        .allow_methods(vec![Method::POST, Method::GET])
        .allow_headers(vec!["content-type", "authorization", "x-ide-window", "x-ide-client"])
        .expose_headers(vec!["x-ide-channel-frames"])                    // 否则浏览器读不到
        .into_handler();
    let router = Router::with_path("ide")
        .hoop(affix_state::inject(app))
        .push(Router::with_path("invoke/{cmd}").post(invoke))
        .push(Router::with_path("events").get(events));
    let service = Service::new(router).hoop(cors);
    let acceptor = TcpListener::new("127.0.0.1:7777").bind().await;     // 只监听回环
    Server::new(acceptor).serve(service).await;
}
```

### 10.3 CORS 与鉴权建议

- 只绑定 `127.0.0.1`；CORS 白名单只含开发服务器 origin 与 Tauri origin（`tauri://localhost`、`http://tauri.localhost`），并 `expose_headers("x-ide-channel-frames")`。
- 本地 token：服务启动时生成随机 token，通过环境变量 / 文件 / Tauri 侧 sidecar 参数交给前端；HTTP 用 `authorization: Bearer <token>`，WebSocket（浏览器无法设头）用 `?token=`。前端 `httpTransport({ token })` 两者都会带上。校验失败返回 401 + `permissionDenied`。
- 对 WS 也校验 `Origin`（防 CSRF 式跨站 WebSocket 连接）。
- `x-ide-window` 只是路由，不是权限边界。

---

## 11. 一致性检查清单

新增命令：

1. **Rust 实现**：在 `ide-host::ops::<domain>` 写 `pub async fn xxx(host: &Host, window: &str, …) -> IdeResult<T>`；类型 `#[derive(Serialize, Deserialize, specta::Type)] #[serde(rename_all = "camelCase")]`；路径字段用 `IpcPath`；可取消的带 `request: RequestId` 并 `begin_request`/`end_request`；流式参数用 `Emit<T>`。
2. **注册**：Tauri 薄适配 `#[tauri::command] #[specta::specta]` + 加入 `collect_commands!`；salvo/远程 `Dispatcher` `d.add("xxx", …)`（参数名 camelCase，与 Tauri 一致）。
3. **生成 / 更新前端**：生成 `bindings.ts`；在未切换到生成绑定之前，在 `src/packages/ide-api/src/domains/<domain>.ts` 加一行：
   `xxxYyy: fallible<[a: A, b: B], R>("xxx_yyy", ["a", "b"])`（流式加 `{ channels: ["onEvent"] }`；不可失败用 `infallible`）。
4. **前端调用**：`await call(commands.xxxYyy(a, b))`；可取消：`const id = nextRequestId(); … commands.cancelRequest(id)`；`isCancelled(e)` 静默。
5. **测试**：`memoryTransport({ xxx_yyy: (args, ctx) => … })` 写前端测试；在 `test/contract.test.ts` 契约表补一行；后端契约测试见下。

用 `COMMANDS` 做后端契约测试：

```sh
cd src/packages/ide-api && npm run commands:json > ../../crates/ide-server/tests/commands.json
```

```rust
// crates/ide-server/tests/contract.rs
#[derive(serde::Deserialize)]
struct Cmd { cmd: String, params: Vec<String>, fallible: bool, channels: Vec<String>, cancellable: bool }

#[tokio::test]
async fn every_frontend_command_is_served() {
    let cmds: Vec<Cmd> = serde_json::from_str(include_str!("commands.json")).unwrap();
    let d = ide_host::dispatch::standard();
    for c in &cmds {
        assert!(d.commands().contains(&c.cmd.as_str()), "{} not registered", c.cmd);
        // 只传 null / {"$channel":1} 参数：允许业务错误，但不允许“未知参数名”或“命令不存在”
        let args: serde_json::Map<_, _> = c.params.iter().map(|p| (p.clone(),
            if c.channels.contains(p) { serde_json::json!({ "$channel": 1 }) } else { serde_json::Value::Null })).collect();
        let r = call(&d, &c.cmd, args.into()).await;
        if let Err(e) = r { assert_ne!(e.kind, ErrorKind::Unavailable, "{}: {}", c.cmd, e.message); }
    }
}
```

也可反向：Rust 侧导出 `Dispatcher::commands()`（OpenIDEA 远程协议的 `commands` 请求就是这个），在前端测试里断言 `COMMANDS` 是其子集。Tauri 侧最可靠的契约仍是重新生成 `bindings.ts` 后跑 `tsc`。

---

## 12. 与 OpenIDEA remote dev 的关系与差异

OpenIDEA 的远程开发：桌面端 webview → 本地 Tauri 命令 `remote_invoke(cmd, args: string, onChannel: Channel<ChannelFrame>)` → JSON-RPC 2.0（`Content-Length` 分帧，经 SSH exec 通道的 stdio）→ `openidea-server` 的 `Dispatcher`（`crates/ide-host/src/rpc.rs`、`src-tauri/src/remote_dev.rs`、`src/platform/remote.ts`）。

| 方面 | OpenIDEA remote dev | 本包 HTTP 传输 |
| --- | --- | --- |
| 入口 | 路由钩子 `setInvokeRoute`（`tauriCore.ts`），按 `session.commands` 决定本地 / 远程 / 两边 | 同一个 `setInvokeRoute` 概念仍可用；HTTP 是**整个传输**，不是按命令路由 |
| 命令调用 | JSON-RPC `invoke { window, cmd, args }` | `POST /invoke/{cmd}`，window 在 `x-ide-window` |
| 参数 | 同（camelCase 对象，channel 为 `{ "$channel": id }`） | 同 |
| 结果 | `remote_invoke` 返回 JSON **文本**，前端 `JSON.parse`；错误为 JSON-RPC 错误，message 是 `IdeError` 的 JSON | body 直接是 `{status, data \| error}` |
| channel 帧 | 服务端 `channel { id, data: Value }` 通知 → 桌面端转成 `ChannelFrame { id, data: String }`（`data.to_string()`）经**一个** Tauri Channel 送给前端，前端 `JSON.parse(frame.data)` | WS `{"kind":"channel","id":n,"data":<JSON 值>}` |
| 事件 | 服务端 `event { window, event }` 通知 → 桌面端 `TauriSink` 以 `ide://event` 发给该窗口 | WS `{"kind":"event","event":…}` |
| channel id | 前端分配，桌面端重映射为每连接自增的 id | 前端每页面自增，配合 `x-ide-client` 唯一 |

**为什么 HTTP 的 channel 帧 `data` 用 JSON 值而不是字符串**：`ChannelFrame.data: String` 是因为它要再经过一次 Tauri Channel，而 `ChannelFrame` 必须是一个固定的 specta 类型（无法表达“任意 T”），只好把载荷序列化成文本；WS 帧本身就是 JSON 文本，没有这层类型约束，嵌套字符串只会多一次编码/解码与转义开销。OpenIDEA 服务端 `ChannelMessage { id, data: Value }` 本来也是 JSON 值——HTTP 传输与它保持一致，只有 Tauri 中转那一跳才是字符串。

**为什么额外需要 `x-ide-channel-frames`**：remote dev 中 channel 通知与 invoke 回复走同一条有序的 JSON-RPC 流，天然保证帧先于回复；HTTP 下两者分属不同连接，需要这个计数头恢复“帧先于完成”的语义（§6）。

落地建议：salvo 服务与未来的远程服务器共用 `ide-host::dispatch`（OpenIDEA `Dispatcher` 的同构物），只换外层协议（HTTP+WS vs. JSON-RPC stdio）。
