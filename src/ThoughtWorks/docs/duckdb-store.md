# DuckDB 2.0 数据后台：实施记录（plans/4.md）

## 已完成并验证

| 范围 | 结果 | 验证 |
| --- | --- | --- |
| `ide-store` | DuckDB 2.0.0（`duckdb = "=1.20000.1"`，bundled，无联网下载）；共享 Store、单写线程与克隆读连接；离线扩展和配置锁；升级前快照保留 3 份；较新 schema 只读；损坏库保留原件后从有效快照恢复；无法打开时显式提示临时存储 | 最新 `cargo test -p ide-store`：56 项通过，含快照、恢复、读写并发、只读 Wiki、链接解析优先级和用量过滤归因 |
| 扩展分发 | `scripts/duckdb/extensions.lock.json` + `fetch-extensions.ts`（sha256 校验，离线可用 `THOUGHTWORKS_DUCKDB_EXT_DIR`）；`pnpm tauri dev/build` 先获取；`tauri.conf.json` `bundle.resources`；运行时 `resource_dir()`，debug 回退到检出目录 | 本机 `src-tauri/resources/duckdb/extensions/v2.0.0/` 已就位 |
| 设置 | 全局层 `<data>/thoughtworks.duckdb`（旧 config 路径自动迁移），项目层 `<project>/.thoughtworks/project.duckdb`；修订撤销与并发保护；默认关闭的只读 TOML 快照；导出 v2、兼容导入 v1；MCP 敏感配置及历史修订迁入钥匙串引用 | 最新 `ide-workspace` settings：24 项通过；共享密钥存储：14 项通过 |
| 运行配置 | `run` / `run.local` 文档存项目库，形状同旧 `run.toml` | `ide-run` 11 组测试全过 |
| 数据源 | 项目源存项目库，全局源存应用库；密码仍在钥匙串；插件源改为整表编辑（不再按字节保留 TOML 注释） | `ide-db` 79 项、`ide-host` plugin_data_tools 5 项通过 |
| 自定义 Agent | `agent` 文档存应用库；ACP Registry 安装/更新/删除/清理同库 | `ide-agent` 209 项通过 |
| 语言定义覆盖 | `language` 文档存应用库；内置定义不变 | `ide-language` 通过 |
| 一次性迁移 | 首次读取时导入旧 TOML，移入同级 `legacy/`（重名加序号）；解析失败的文件原地保留并跳过；`.thoughtworks/.gitignore` 自动加入 `/project.duckdb`、`/project.duckdb.wal`、`/legacy/` | 各模块迁移测试（导入一次、再出现的旧文件不覆盖库中数据） |
| 团队配置 | 文件 › 导出项目配置 → `.thoughtworks/project.export.json`（项目设置层、共享运行配置与模板、项目数据源；URL 中的密码去掉；插件源不导出）；打开受信任项目时内容 hash 与本机上次导出/导入不同则通知“导入团队配置？”；导入先整体校验，失败不改任何东西 | `ide-host --test project_export` 跨两台“机器”往返测试通过 |
| Gateway 用量 | `gateway_usage` 表，`report()` 用 SQL 聚合；旧 `<data>/ide-gateway/usage/*.json` 导入一次后移到 `<data>/legacy/ide-gateway-usage` | `ide-gateway` 37 项通过 |
| Wiki 存储 / 检索 / 图谱 | 页面、修订、按 op 回滚、链接解析与幽灵节点、别名、标签、index/log 视图；BM25（fts）+ 向量（vss / 暴力余弦）+ 模糊，RRF 融合，CJK bigram，三种降级；`USING KEY` 邻域、全局图、反链、最短路径、枢纽 | `ide-store` wiki 测试 |
| 前端文案 | 运行配置“存储为项目文件”等文案不再指向 TOML 文件，8 种语言同步 | `textCatalog.test.ts` 等 108 项通过 |
| 用户文档 | zh/en 全部页面改为数据库存储说明，新增存储位置、迁移与团队共享章节、changelog 条目 | 未跑 Mintlify 构建 |

## 行为变化

- 设置、运行配置、数据源不再是可手改的文件；团队共享改走 `project.export.json`。
- 插件写数据源时不再保留同文件中用户的 TOML 注释与格式（数据本身保留）。

## 当前验收与剩余范围

- 2026-11-12 本机执行 `RUST_LOG=info,ide_store=info pnpm tauri dev`，通过实际 WebView IPC 调用 `wiki_spaces` 返回 `global` 空间；应用日志记录 `DuckDB v2.0.0`、`fts=true`、`vss=true`，加载路径为 `target/debug/duckdb/extensions/v2.0.0/osx_arm64`。扩展在 Wiki 首次访问时加载。
- 以上启动结果仅覆盖本机开发构建，不代表跨平台安装包、签名公证或完整计划验收。
- 状态/历史/密钥迁移、远程 server 分发、恢复、Knowledge 资料与操作工作流已落地；剩余正式发布门禁依赖跨平台 runner、签名凭据和 DishUI 发布版。用户已允许在手动发布前使用本地 DishUI 完成图谱接入与验收。
- §4.3 工作流代码已接入：Knowledge Sources 支持 UTF-8 md/mdx/txt/html（8 MiB）、URL、剪藏、项目文档与 Agent 会话；HTML 不执行脚本。远程模式通过同名 RPC 在当前 host 处理，不回落本机。Ingest/Query/Lint 启动时在当前入口选择已安装的 Agent，取消不创建任务，选择不覆盖新任务草稿。WIKI 规则通过独立指令通道发送，原始资料留在用户消息的 JSON 数据中：原生 Claude 使用 system prompt，原生 Codex 使用 developer instructions；内置 `omp acp` 通过 `--append-system-prompt` 启动参数传入并在进程重建时重发，其他 ACP 提供方必须声明 `systemPrompt` 能力，否则明确失败。现有会话的 `@wiki` 仅附加只读资料，不改变其系统规则。操作预览/接受/原子回滚与团队 Markdown id/hash 合并、冲突页已实现；54 项存储测试已覆盖操作关闭、删除页恢复、并发编辑拒绝和团队冲突合并。后续检查结果见下文。
- OMP Ingest 修正验证：本机 OMP 18.19.0 的真实 ACP 握手未声明 `systemPrompt`；使用独立临时会话和检查扩展确认 `--append-system-prompt` 的标记存在于系统提示且默认提示仍保留，未调用模型。前端 3 个文件的 38 项测试、TypeScript 和聚焦 lint 通过；Rust 会话指令 3 项回归通过，含 OMP 启动/重载、标准 ACP 与不支持能力时拒绝发送资料。重建后的原生应用已运行 OMP Ingest，未再出现该指令能力报错；该任务因本机 IDE MCP 服务关闭而缺少 Wiki 工具。
- 本地 Ingest/Query/Lint 选择 Agent 后检查 IDE MCP 服务；关闭时明确询问是否启用，确认后设置全局开关并检查启动结果，取消或启动失败不创建任务。远程窗口不修改本机 MCP 设置。原生窗口已验证 Agent 选择、中文启用提示与取消分支；取消后全局开关仍关闭。启用成功和启动失败分支已由回归测试覆盖，本轮未在真实服务启用后验证模型完成 Wiki 写入。
- DishUI：库类型检查、构建、10 项图算法/wikilink 测试、4 项浏览器交互/主题测试及帧预算测试通过。Chrome 157，1 万节点/5 万边：Canvas draw p95 0.4 ms、约 59 fps；WebGL draw p95 6.1 ms、约 40 fps。该轮与编译并行，不能据此声称 WebGL 达到 60 fps。React StrictMode 的挂载/清理已由实际浏览器交互覆盖；本轮补充本地接入后重新执行的 14 项组件测试与库构建通过。
- 集成回归修正：历史表 SQL 避免保留字 `at`；Wiki 的 180 天检查使用不依赖 ICU 的 `epoch_ms`；只读 Wiki 不再尝试初始化写入，恢复/临时存储会通知打开窗口。搜索范围切换、Composer、Gateway 和存储守卫的聚焦前端检查为 7 文件、167 项通过；Knowledge、HomeEditor 与状态/远程切换另一个分组为 7 文件、63 项通过。较大分组曾在 600 秒超时，未记为全量通过。
- React 异步数据加载改为按页面、空间和请求版本推导状态，避免 effect 内同步重置 state 及切换时显示旧目标数据。设置读取失败显示错误而非“无迁移记录”，兼容快照开关保持禁用；Embedding 设置复选框使用 DishUI 的 `label` 契约。最新 `pnpm lint` 通过；资料面板 3 项测试通过，新增用例验证切换时隐藏旧内容、空文本结束加载。绑定生成完成后继续 TypeScript 与原生验收。
- 最新集成检查：CLI 22 项、Gateway 43 项、host Wiki 6 项、UI 状态 1 项、团队配置 2 项、RPC 3 项、信任 13 项、插件 API 21 项、Docker 状态 5 项、最近项目 4 项、窗口状态 29 项、远程适配 20 项、server 归档 6 项、资料抽取与团队路径边界 5 项通过。macOS 真实 Keychain 写入、明文迁移、重新打开与删除 smoke 通过。
- Agent 全组执行结果为 222 项通过、1 项失败、5 项忽略；失败的 Claude 指令用例把只启动后停止的进程也录成有用户回合，修正夹具后该项单独通过。标准 ACP 指令、原生 Claude/Codex 指令及会话恢复均在执行范围内；未执行需真实登录的 CLI 用例。
- 已重新生成 IPC 绑定；`pnpm build` 通过（TypeScript、Vite 与 Safari 16 启动 API/语法检查）。补齐远程连接的 capability 传递和测试契约；聚焦前端分组 175 项先通过，失败的远程恢复夹具补齐 `remote_current` 返回值后，该文件 114 项通过。Rust clippy 门禁继续处理本轮代码的诊断。
- 原生双窗口验证：主窗口写入 UI 状态后设置窗口立即读到，设置窗口反向写入后主窗口同步更新；localStorage 中仅剩主题镜像。CLI 经运行中应用的 socket 完成项目设置 get/set/export/import，导入恢复导出值，撤销导入恢复先前值。
- 原生 Wiki 验证：新建/编辑/保存页面；项目 Wiki 添加剪藏并显示抽取正文；创建 Ingest 修订，在真实 diff 编辑器显示 before/after，整体回滚恢复正文且修订号递增。团队导出后编辑 Markdown 再回导：页面 UUID 保持不变、正文更新，结果为 1 页导入 / 0 冲突 / 1 未变；操作接受后状态为 accepted。截图见 [原生操作审阅](../../../plans/progress/p4-wiki-operation-acceptance-06f94821-3019-4440-9496-4d2d3ba0387d.png)。
- 本轮原生验收发现并修正两个问题：Tauri 语义搜索适配器改走 blocking pool，避免在 Tokio worker 中嵌套 `block_on`；兼容快照先反序列化为原生 TOML 值，避免完整应用启用 serde_json arbitrary_precision 后把数字写成私有表示的表。针对数值快照，测试直接解析 TOML 的整数与浮点类型，避免 JSON 往返掩盖错误；修正后的原生验证均已通过。
- 性能实现：检索候选一次批量读取；BM25 在复用的两个工作线程上与精确向量/模糊检索重叠执行，索引写连接在整个检索期间保持占用，FTS 快照与 freshness 在同一边界内选择。向量入库时缓存文档范数，精确检索按点积除以文档范数排序（查询范数对所有候选相同）；索引 schema 2 为已有向量补算范数，未裁剪向量维度或候选集合。保存批量解析与写入关系，跳过未变化的关系；用量报告合并聚合扫描，并保留过滤范围外最终失败的归因语义。
- 最终检查：相关 10 个 Rust package 的 `cargo clippy --all-targets -- -D warnings` 通过，原生构建通过；数值快照的 24 项设置测试显式启用 `serde_json/arbitrary_precision`。修正响应式布局后，聚焦 oxlint 与 `pnpm build`（TypeScript、Vite、Safari 16 检查）再次通过。
- 最终 `pnpm tauri dev --no-watch` 已启动。重启恢复了双窗口写入的持久状态和 3 维 embedding 设置；旧索引升级后查询返回向量结果。切换到 4 维时即时查询只返回词法结果，后台实际请求重建 12 块后恢复向量召回；停止测试提供方后查询继续返回词法结果。原生兼容快照已实测输出 `[editor]` 下的 `fontSize = 15`。
- 原生截图揭示窄侧栏的双列布局挤压，已改为按 Knowledge 容器宽度切换上下布局，表单单列、长标题省略；300 px 侧栏实测无横向溢出、字段宽 266 px，710 px 时恢复双列。资料标签与行号文案使用独立翻译上下文，避免误显示“源代码”“折线图”。见 [修正后的窄侧栏](../../../plans/progress/p4-wiki-search-acceptance-06f94821-3019-4440-9496-4d2d3ba0387d.png)。验收后恢复原 Gateway 配置，移除测试页面、状态键与临时项目。
- 补充安装包验证：`pnpm tauri build --debug --bundles app --no-sign --config '{"bundle":{"createUpdaterArtifacts":false}}'` 生成 macOS arm64 `ThoughtWorks.app`（365.36 MiB，调试构建）。从 `/tmp` 启动包内二进制，HTTP/HTTPS/ALL_PROXY 指向不可用端口；WebView 地址为 `tauri://localhost`，实际 Wiki IPC 成功，日志确认从 `.app/Contents/Resources/duckdb/extensions/v2.0.0/osx_arm64` 加载 fts/vss。`otool -L` 未列出外部 DuckDB 动态库。此项不替代发布包体积预算、签名公证或全系统断网测试。
- 图谱接入：Knowledge 的图谱标签与页面 Connections 共用 `KnowledgeGraph`，支持全局/局部图、深度、类型/标签/日期筛选、分组、固定节点、布局力度和时间回放；偏好按 host、空间与项目持久化。Markdown Wiki 链接支持预览、跳转和未解析目标建页，Wiki 搜索结果可打开图谱。
- 查询契约：`wiki_graph(space, options)` 在本地 IPC 与远程 RPC 使用相同的 `root/depth/ghosts/maxNodes/filters` 对象；全局/局部查询在节点上限之前执行筛选，多个标签要求全部匹配。`wiki_connections` 提供入链、出链与未链接提及；路径由后端 `wiki_path` 判定，递归查询保留最短已访问深度并校验空间内起点，避免环或绕路覆盖短路径。
- 本轮增量检查：图查询 6 项回归、Wiki host 集成 7 项、绑定生成通过；前端相关 85 项测试、聚焦 lint、TypeScript/Vite/Safari 16 检查通过。打开当前页图谱保留未保存草稿，新建/删除页面清除旧焦点，保存后使用真实页面 ID。
- 原生图谱验收：修复生产构建中布局 Worker 的资源路径，DishUI 改为内联 Worker；独立消费构建的 4 项浏览器交互/主题测试和库构建通过。打包后的 macOS WebView 实测画布绘制、页面局部图、节点打开目标页面、反链/出链/未链接提及、两节点最短路径、空筛选与重置；固定坐标和颜色分组经真实 `ui_state_read` 确认已持久化。见 [原生图谱截图](../../../plans/progress/p4-graph-native-graph-acceptance-38e774cb-70e2-4de5-8dc2-69de37ce23a1.png)。
- 图查询仅构建一次筛选后的边表，默认显示孤立页面时不额外扫描完整边投影；递归遍历保留已访问节点的最短深度。临时 SQL 诊断程序已移除。
- 最终重新执行 `pnpm tauri build --debug --bundles app --no-sign --config '{"bundle":{"createUpdaterArtifacts":false}}'` 成功，含 TypeScript、Vite、Safari 16 检查与 Rust 构建；macOS arm64 调试 `.app` 为 366.30 MiB。从 `/tmp` 启动该包，最新图查询返回预期的 4 节点/5 条边，空筛选返回零节点；重启后的持久状态仍含固定坐标和颜色分组。图查询 6 项回归再次通过；验收后删除 4 个夹具页面、3 个作用域状态键，并停止验收实例。

## 本机性能门禁（2026-11-12）

图谱接入后的最新 `THOUGHTWORKS_DUCKDB_EXT_DIR=… node perf/rust.ts --package ide-store`：图谱、保存、FTS 重建和用量预算通过，精确余弦混合检索仍超预算，不能标记性能门禁全部通过。磁盘库、1 万页、10 万块、1024 维向量、5 万边、10 万条用量；每项 120 个独立请求采样，FTS 为 3 次完整重建的最大耗时。后台索引 worker 关闭，保存仍经过真实事务、修订、链接和同步分块路径；采样期间已停止原生验收应用。原始数据位于 `target/perf/store-metrics.json`。

| 指标 | 实测（ms） | 预算（ms） |
| --- | ---: | ---: |
| BM25 + 模糊 p95 | 58.55 | 80 |
| 精确余弦混合检索 p95 | **85.30（未通过）** | 80 |
| HNSW 混合检索 p95 | 65.21 | 80 |
| 保存页面 p95 | 19.11 | 20 |
| FTS 全量重建最大值 | 5288.89 | 30000 |
| 全局图 p95 | 41.66 | 150 |
| 二跳邻域 p95 | 26.30 | 30 |
| 用量汇总 p95 | 17.52 | 50 |

`wiki/search` 门禁取三种模式最慢的 p95，即 85.30 ms。HNSW 构建耗时 12.25 s；真实查询计划含 `Hnsw Index Scan`。未降低预算、样本数、维度或候选数。本次结果替代此前全部通过的记录。另以同一完整向量夹具比较列表点积与固定数组转换，排序结果一致但数组转换更慢，因此保留列表实现；未用更换候选或缩短维度掩盖超限。



## §7.3–7.7 发布实现与平台门禁（2026-11-12）

打包代码已完成静态脚本类型检查及 `actionlint`（CI/release）；本机已构建并启动 macOS arm64 调试 `.app`，尚未完成其他平台构建、签名或发布。各项运行证据按下表与正文分别记录。

- 远程解析顺序保持：`THOUGHTWORKS_SERVER_BINARY` → 校验后的 local data 缓存 → 安装包 `server/<os>-<arch>/` → `pingf/ThoughtWorks` 对应产品版本的 release；失败报错。binary 与扩展归档均有 SHA-256，缓存回执覆盖实际解压文件，SSH/WSL/container 传输摘要包含完整包。协议 `store`/`wiki` 能力位继续用于旧服务端降级。
- 桌面安装包携带两种 Linux musl 架构的远程分发；macOS server 按需下载。fts/vss 从 HTTPS 官方扩展源获取，压缩与解压 hash 均由锁文件约束；离线目录接受 `<version>/<platform>/*.duckdb_extension[.gz]`。`duckpgq` 未纳入锁文件与安装包，图查询使用核心能力。
- musl 的静态 CRT 无法 `dlopen` 签名扩展。因此保留 cargo-zigbuild/Zig 和静态 libc++，仅 musl CRT 改为动态链接。`package-musl.ts` 在匹配架构的 Linux runner 上从 Alpine 3.22 获取 musl/GCC 运行库，检查 ELF interpreter，并递归检查 server、fts、vss 的每个 `DT_NEEDED`；缺库或动态 libc++ 立即失败。包内 `thoughtworks-server` 脚本直接调用随包 `runtime/ld-musl-<arch>.so.1` 和 `thoughtworks-server.bin`，指定仅本包的库搜索目录；安装/启动无需联网或目标主机安装 musl。实际包版本写入 `runtime/packages.txt`，运行库许可证随包，原始运行库体积输出到 CI 日志。
- 运行库和真实 ELF 与扩展放入同一校验归档，客户端仅解压允许的普通文件，拒绝链接、重复成员及路径越界；缓存及传输摘要覆盖运行库。现有传输的原子目录安装保持不变。
- CI 的 musl x64/arm64 使用匹配 runner；桌面与 server release 运行 `extension_smoke`，必须真正加载签名 fts/vss、执行 BM25/HNSW，并确认禁止自动安装、未签名扩展与外部访问、配置锁生效。普通降级测试成功不能替代此门禁。Windows 使用短 `CARGO_TARGET_DIR`；Rust/C++ 缓存继续纳入 libduckdb-sys 版本。
- CI/release 的 `cargo deny check` 包括 advisories 且阻断失败。本机已更新兼容约束内的补丁依赖（crypto-bigint、ctutils、rustix、Wasmtime、webpki-root-certs、SQLite 及 tauri-plugin-updater），未添加 advisory 忽略项；复查结果为 advisories、bans、licenses、sources 全部通过。`NOTICE` 与 `THIRD_PARTY_LICENSES.md` 随 Tauri 资源与 release 分发。
- release 汇总体积、与上一稳定版比较并按桌面 40 MiB / 两种 musl 分发合计 70 MiB 预算告警。动态 loader 的实际增量必须由两种 Linux runner 测得；本机没有 musl ELF 或对应扩展，未填写估算值冒充测量。
- 本机 Docker 已启动并确认 `linux/aarch64`，但 Rust 1.96 Alpine 镜像拉取被 Docker 已配置且不可达的 `127.0.0.1:7890` 代理阻断；直接访问 Docker Hub registry 也超时。本轮不能以容器 smoke 替代 Linux runner 门禁。

发布前仍须实际完成以下门禁：

| 门禁 | 所需环境 / 证据 |
| --- | --- |
| Linux musl ×2 | 匹配架构 runner、Docker、Zig、官方锁定扩展；完整依赖闭包与签名扩展 smoke、断网 SSH/container 启动、产物尺寸 |
| Linux GNU 桌面 | Ubuntu 22.04 构建与最低支持发行版的 AppImage 启动，验证 GLIBCXX/扩展依赖 |
| Windows MSVC | Windows runner 的短路径构建、CRT 与 `/MANIFEST:EMBED` 链接、安装后离线加载；WSL 中真实远程连接 |
| macOS ×2 | 对应架构执行（交叉构建的 x64 在 ARM runner 上需 Rosetta），安装包资源离线加载、签名/公证及 DMG staple；需配置 Apple secrets |
| 许可证 | 已检查 crate 内 25 个 third_party 目录与 d3-force 3.0.0 ISC；随后经 GitHub API 补核 DuckDB v2.0.0 的 Unicode-DFS-2015 原文及 tdigest NOTICES。锁定的 osx_arm64 扩展元数据指向 FTS `2266e67d01c737cb65114e77c7c672e58869a635`、VSS `3685131eacaf0d467d430be5c4e5e7d1d483437a`；已按这些精确提交保留 Snowball BSD-3、FP16 MIT 和 USearch/SimSIMD Apache-2.0 notices。其他平台的扩展元数据与动态运行库许可获取仍须 release runner 确认 |
| DishUI 发布 | 用户在本轮续接中明确允许先使用现有本地 `link:` 完成图谱接入和验收，再手动发布 DishUI。当前 npm latest 仍为 `0.0.139`，无 `./graph` 导出；正式 release 前仍须发布新版、切换版本依赖并更新 lockfile，release checkout 不能依赖本机软链接 |
| 真实发布产物 | 配置签名/updater secrets；确认 `pingf/ThoughtWorks` 对应 tag 的四种 server、扩展归档和 `.sha256` 均存在。本机 `gh` 未鉴权，`v0.1.0` 匿名 API 返回 404，无法确认资产；此记录未创建或发布 release |

DuckDB 升级时：同时修改精确 crate 版本与扩展锁中的版本/每平台两个 hash；获取脚本不提供 `--update`，不自行信任新下载。运行上一版本 fixture 库兼容/迁移检查、全平台 extension_smoke 与安装包矩阵，比较包体积和冷/热编译时间，再复核源码归档及扩展/运行库许可证。尚未获得这些平台结果前，不标记 §7/P0/P1 完整验收。
