# ide-gateway

ThoughtWorks Host 持有的本地模型网关。公共管理类型来自未改变字段的 `src/model.rs`，由 crate 根部 `pub use model::*` 导出；错误使用 `ide_core::IdeResult`。实现使用 Salvo 1.1（最低 Rust 1.95，兼容工作区 Rust 1.96）及工作区 reqwest 0.13。

## Host 接入

```rust,no_run
use std::{path::PathBuf, sync::Arc};
use ide_gateway::{GatewayService, ProviderSecretUpdate, UsageQuery};

async fn example(config_dir: PathBuf, data_dir: PathBuf) -> ide_core::IdeResult<()> {
    let gateway = Arc::new(GatewayService::new(config_dir, data_dir));
    let snapshot = gateway.snapshot()?;
    // 首次启动前，Host 用 snapshot.config 编辑 providers/routes/agentBindings。
    // save 必须携带读到的 revision；密钥只通过独立 updates 参数提交。
    let _snapshot = gateway.save(snapshot.config, Vec::<ProviderSecretUpdate>::new())?;
    let status = gateway.start().await?;
    let token = gateway.token()?;
    // Host 将 status.base_url、token 交给自己启动的代理进程。
    let _ = (status, token);
    let _usage = gateway.usage(UsageQuery::default())?;
    gateway.stop().await?;
    Ok(())
}
```

`new` 不启动服务器，也不写入默认配置；会创建存储目录和稳定的 `save.lock`，先获得排他锁再读取、迁移或扫描文件，避免与第一次保存的未提交目录竞争。加载失败时，`snapshot().status.error` 保存诊断，`save/start/probe` 返回错误；默认配置只是此时的显示占位，不能用于覆盖损坏文件。修复磁盘文件或解锁系统钥匙串后重建服务。没有自动启动、外部代理配置改写或环境变量修改。

`save/snapshot/usage/new` 含同步文件访问。Host 可在阻塞任务中调用保存与大型统计查询，避免阻塞 UI 线程。运行期间保存路由、价格、密钥会影响后续请求；每个请求的候选列表与价格在开始转发时固定。修改监听端口必须先停止服务。

## HTTP 接口

只绑定 `127.0.0.1`。端口范围 1–65535，不接受 0；超时范围 1–3600 秒。令牌由两个随机 UUID v4 构成，仅在内存保存，同一个服务实例的 stop/start 保持令牌，重建实例更换令牌。

所有接口要求以下之一：

- `Authorization: Bearer <gateway.token()>`
- `x-api-key: <gateway.token()>`
- `x-goog-api-key: <gateway.token()>`

多个载体或同名头重复提供时，必须逐项全部有效；任何错误值、空值或非 Bearer 的 Authorization 都拒绝整个请求。同名重复头全都有效时接受，逗号拼接的令牌不视为有效单个值。URL 查询参数不能用作鉴权。拒绝所有带 `Origin` 的请求和 OPTIONS；不输出 CORS 响应头。提供商重定向被拒绝并返回 502，不跟随 Location。上游请求遵循 ThoughtWorks 的 System Settings › HTTP Proxy：Auto 使用环境变量 `HTTP(S)_PROXY` / `NO_PROXY` 和系统代理，Manual 走所配代理（No proxy for 与回环地址直连），None 全部直连；代理设置变更后下一次请求重建客户端。不透传本地令牌、Cookie、任意客户端鉴权头。

| 接口 | 提供商协议 | 说明 |
| --- | --- | --- |
| GET `/v1/models` | 本地配置 | 返回启用路由 ID 与启用提供商的 `provider/model` |
| POST `/v1/chat/completions` | OpenAi | 保留工具、多模态、未知 JSON 字段 |
| POST `/v1/responses` | OpenAi | 保留 Responses 原生内容 |
| POST `/v1/embeddings` | OpenAi | `provider/model` 或路由映射，保留 input、dimensions、encoding_format；用量 kind 为 embedding |
| POST `/v1/messages` | Anthropic | 保留 Messages 原生内容；兼容 Claude Code 的 `?beta=true` |
| POST `/v1/models/{model}:generateContent` | Gemini | 也支持 `/v1beta/models/...` |
| POST `/v1/models/{model}:streamGenerateContent` | Gemini | 也支持 v1beta；上游固定 `alt=sse`，客户端可省略或传入该查询参数 |

查询按端点白名单解析：Messages 允许 `beta=true` 并转发，Gemini 流允许 `alt=sse`。支持标准百分号编码，拒绝重复参数、未知参数和查询凭据（包括 `key`、`api_key`、`access_token`）；`/v1/models` 同样执行该限制。代理前缀与普通路径遵守相同规则。

OpenAI/Anthropic 从 JSON `model` 取路由，Gemini 从 URL 的 `{model}` 取路由。支持路由 ID 或 `provider-id/model-id`，其中模型 ID 可以包含 `/`。未知模型不自动发现或发送。

Wiki 的 `config.embedding` 为可空对象：`{providerId, model, dimensions, consent, localOnly}`。首次启用必须明确同意发送 Wiki 文本（`consent: true`）；维度范围 1–8192。模型必须来自已启用的 OpenAI 兼容提供商。`localOnly` 只接受字面量回环 IP（如 `http://127.0.0.1:11434/v1` 或 `[::1]`），请求绕过代理且不跟随重定向。`embedding: null` 禁用发送。Wiki 通过 `embedding_settings()` 读取快照，`embed(&settings, texts)` 每批最多 64 段，直接调用同一提供商映射及用量账本，无需启动本地 HTTP 监听。模型或维度变化后拒绝旧批次，清空旧向量并后台重算；服务失败自动保留词法/模糊检索。

任何接口可加 `/agent/claude` 或 `/agent/codex` 前缀，例如 `/agent/codex/v1/responses`。生成请求仍须提供 model，但实际选择强制采用该 agent 的绑定路由；记录保留原请求 model、绑定路由和 agent 归属。缺失绑定会报错。保存配置时，绑定的路由必须启用，且至少有一个启用的同协议提供商目标：claude 对应 Anthropic，codex 对应 OpenAi。禁用绑定路由、禁用最后一个兼容提供商或将其改成不兼容协议时返回 `InvalidInput`，说明需要先解绑；用户也可在同一次保存中移除绑定。未绑定的路由/提供商仍可正常禁用。混合协议路由可以供两个代理共用，只要分别存在启用的兼容目标。加载时也执行此校验；旧的非法绑定配置会报告加载错误，保留磁盘文件供修复。此归属是 Host 提供的路由标识，不是独立用户权限隔离。

提供商 `base_url` 可为主机根地址，也可包含代理路径或协议版本。例如 `https://host/proxy/v1` 对 Responses 构造为 `https://host/proxy/v1/responses`。没有版本段时追加 `v1`；Gemini 追加所请求版本，探测默认 `v1beta`。显式配置的末尾 `v1`/`v1beta` 优先。

上游凭据分别使用 OpenAI Bearer、Anthropic `x-api-key`、Gemini `x-goog-api-key`。Anthropic 默认 `anthropic-version: 2023-06-01`；客户端的 `anthropic-version`、`anthropic-beta`、`openai-beta` 可透传。响应只转发内容类型/编码、request ID、Retry-After 和相关限流头，正文原样返回。JSON 请求只修改 model；任意精度数字保留，JSON 空白与对象键排列可能变化。SSE 字节不重写，HTTP 分块边界不保证相同。

`probe(id)` 调用提供商的模型列表接口，不发生成请求、不修改配置、不计入生成用量。支持 Gemini 与 Anthropic 分页，最多 32 页、10000 个模型、每页 4 MiB；OpenAI 读取标准 `data` 列表。

## 调度、失败与资源限制

- Priority：按配置 targets 顺序。
- RoundRobin：每个逻辑请求轮换首选目标。
- Weighted：平滑加权轮询，权重 1–1000000；无需展开权重数组。
- 候选仅包含启用且协议匹配的提供商。路由可以包含多协议目标，但每次请求只使用同协议子集；没有兼容目标时报错，不做协议转换。
- 每个候选最多尝试一次。401/403/408/429/5xx、网络失败和超时允许切换；400、其他状态、重定向不切换。reqwest 自身重试被关闭。
- 读取请求正文、各次尝试和流共享配置总时限。提交响应前，剩余预算平均分配给尚未尝试的候选，使超时后仍可尝试备用目标。SSE 提交后使用剩余总时限，绝不重试；流错误、缺少完成事件、客户端断开均记最终失败。
- SSE 完成按端点判断：Messages 要求 `message_stop`，Responses 要求 `response.completed`；事件名称也可来自 SSE `event:`。Chat 与 Gemini 按候选 `index` 跟踪 finish 字段，要求所有已观察候选及请求 `n` / `generationConfig.candidateCount` 指定的候选均完成。Chat `[DONE]` 可结束未观察到候选的默认单候选流，但不能掩盖缺失或未结束的多候选。Gemini 的 token 用量和其他协议的结束标记不能表示流完成。最多跟踪 1024 个候选，超限按未完成处理，不扩张内存。
- Responses JSON `status: failed/incomplete` 与 SSE `response.failed/response.incomplete` 统一记为失败。即使 HTTP 为 200，也不会计为成功或触发重试，响应状态和正文仍保持原样。
- 最大 64 个本地 HTTP/1 连接；Salvo 默认握手/请求头超时保护启用。
- 请求正文最多 32 MiB；普通上游响应最多 32 MiB；单次 SSE 总量最多 256 MiB。SSE 按下游读取速度拉取上游，不维护无限队列，独立连接截止计时器会关闭不读响应的客户端。
- 用量旁路捕获最多 1 MiB JSON 正文或单个 SSE 事件。超过此值的内容仍在转发上限内原样传递，但相关用量可能为 `null`；大事件之后的小用量事件仍会被解析。
- 启停串行化、重复调用幂等。停止取消在途请求，等待连接与统计收尾；2 秒后强制关连接，整体 3 秒截止。停止 future 被取消后可继续 stop/start。释放最后一个服务 Arc 也会终止监听；Host 应显式 await stop 以获得完整统计。

## 配置、秘密与恢复

在传入的 `config_dir` 下使用：

```text
ide-gateway/
  save.lock
  current.json                 # version + generation，没有密钥
  <generation UUID>/
    config.json                # 公共配置，无密钥字段
    secrets.json               # provider ID -> API key（本地 0600 私有配置，不依赖系统钥匙串）
```

保存获取 OS 文件锁并核对磁盘与内存 revision；冲突返回 `OutOfSync`。同一服务中的编辑冲突可重新获取 snapshot；多个 Host 实例之间的外部修改需要重建服务以重新加载磁盘状态。

新版本在独立目录写入 `config.json` 与 `secrets.json`（Unix 目录 0700、文件 0600），文件刷盘后通过临时文件原子替换 `current.json` 提交。内存只在提交成功后更新，提交失败不会覆盖旧配置与旧凭据。所有读取与迁移都对同一个稳定锁文件加排他锁。成功保存后清理旧 UUID 版本目录（若旧目录含历史 `keychain:` 引用则顺带清理）；提交前失败保持旧清单。崩溃可能留下未提交目录，清单仍决定有效版本。清单丢失但版本目录存在时显式报错，不将其视为初始空配置。

Unix 文件权限为 0600（目录 0700），包括临时文件；加载时也修正秘密文件权限。**Windows 无 Unix 0600 语义，当前使用宿主私有配置目录继承的 ACL，未额外配置 Windows DACL，也未在 Windows 上验证。** 文件保存原子性依赖文件系统的原子 rename 能力；目录 fsync 在提交前检查，提交后的目录 fsync 尽力执行。外部直接编辑或删除存储文件不属于受锁保护的 API 操作。

密钥更新省略时保留，空字符串明确删除；移除提供商同时删除其密钥。`has_api_key` 总是从实际密钥重算，不能由调用方伪造。管理响应、日志记录和网关生成的错误不含密钥；上游模型响应本身按协议透传。网关凭据直接保存在本地 `0600` 权限的 `secrets.json` 中，不依赖 OS Keychain，避免本地构建/签名变化导致无法新建或保存。加载时若遇到历史版本的 `keychain:` 引用，能读取则自动迁回本地 `secrets.json` 并清理旧钥匙串条目，无法读取则记录告警并跳过该密钥（不阻塞配置加载与重新保存）。

## 用量和费用

每次上游尝试写入应用数据库 `gateway_usage`，包含 `kind='chat'|'embedding'`。旧 `data_dir/ide-gateway/usage/*.json` 导入后移至 legacy。持久化失败显示在 `snapshot().status.error`，`usage()` 返回错误，避免将不完整统计伪装为完整结果。

- `attempts`：过滤范围内的尝试数，包含失败切换。
- `requests`：过滤范围内不同 request_id 数量，一次请求多次尝试只计一次。
- `failures`：这些请求的最终结果为失败的数量；备用目标成功不会因首个目标失败重复计失败。最终结果从整个账本查找，因此提供商/时间过滤不改变已知的请求最终结果。
- token 与费用总计包含过滤范围内所有尝试；缓存计数独立展示。SSE 累计计数按字段取最大值，合并 Messages message_start/message_delta 等局部事件，不重复累加快照。
- `input_tokens` 保留上游语义：OpenAI/Gemini 通常含缓存输入，Anthropic 普通输入与缓存输入分开。费用计算按各协议处理，避免将已包含的缓存 token 重复收费。Gemini 输出包含 thoughtsTokenCount。
- Anthropic SSE 的 `message_start.usage.output_tokens` 是初始计数；即使为 0，也不表示最终费用已知。没有观察到最终 `message_delta.usage.output_tokens` 时，保留已观察的输入/输出/缓存 token，但 estimated_cost 为 `null`。只有 message_stop 而缺少最终 usage 时同样不计费；明确报告的最终零输出可以按零消耗计算。
- Anthropic 缓存写入会合并 5m/1h 明细为公共 cache_write_tokens；只要观察到正数 `ephemeral_1h_input_tokens`，费用就是 `null`，因为当前公共契约没有独立的一小时写入价格。仅 5m（或明确 1h=0）时可使用 cache_write_price；不将混合 TTL 套用单价。
- 所有价格约定为 USD / 百万 token，`estimated_cost` 为 USD。必要用量或实际消费类别的价格缺失时为 `null`，计入 `unpriced_attempts`，不伪造零费用。已知零消耗类别无需价格。汇总 estimated_cost 仅累加已知费用。
- since_ms/until_ms 为包含端点的尝试开始时间过滤。limit 默认 200、最大 10000，0 仅返回汇总；按时间降序返回记录，limit 不影响汇总。

明细保留最近 180 个完整日；更早的已完成请求在事务内汇总至 `gateway_usage_daily` 再移除明细。未完成请求保留明细直到结果明确。每日汇总按请求首个尝试所在日期归属，保留提供商/Agent 筛选与 token、费用、失败数；历史时间筛选包含边界整日。旧汇总仍计入总计，但不会伪造成明细记录。进程崩溃或强制退出可能丢失尚未完成的尝试；没有后台计费对账或提供商账单保证。

## 明确边界

不支持跨协议翻译、WebSocket Responses、文件上传、压缩请求正文、自定义任意鉴权/请求头、OAuth/订阅账户、配额熔断、自动模型发现写入或外部代理配置改写。Gemini 流提供 SSE 形式，不提供 JSON 数组流。大正文用量受上述捕获上限约束；未知用量不会估算成 token。上游忽略 identity 并返回压缩内容时保留压缩字节，但不解压统计。

## 验证

内嵌测试位于 `src/tests.rs` 与 `src/review_tests.rs`，使用本地 Salvo mock，无真实模型调用。审查回归覆盖 beta 查询白名单、多载体/重复鉴权、Messages 最终用量、多候选完成、Responses HTTP 200 失败、一小时缓存费用、首次读写加锁与绑定兼容性。测试临时目录创建于 crate 内并自动清理。仅验证本 crate，不运行 Host/Tauri 全量测试。

```sh
CARGO_TARGET_DIR=crates/ide-gateway/.target cargo test -p ide-gateway --locked
CARGO_TARGET_DIR=crates/ide-gateway/.target cargo clippy -p ide-gateway --all-targets --no-deps --locked -- -D warnings
CARGO_TARGET_DIR=crates/ide-gateway/.target cargo check -p ide-gateway --locked
```

从工作区根运行。首次 Cargo 解析会自动更新工作区 Cargo.lock；无需手工改 workspace Cargo.toml 的 members，因为已有 `crates/*`。Host 的依赖声明和命令注册由集成方处理。
