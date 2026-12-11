# OpenIDEA → ThoughtWorks 整合：047cac20

## 基线与范围

- 任务：`plans/3.md`，将参考仓库新增功能适配到真实应用，服务端保持 Rust。
- 内容基线：`f55cdcdc3124ee5fff0ef5cbb410844e3d3b0c87`。历史进度只记录到 `5c642819`，但本地 Rust、SDK 及新增文件已包含后续整合，不能从旧记录重复覆盖。
- 本轮目标：`047cac209bbd171d556c543dc771359a3c4a9071`，本地 `references/openidea` HEAD；相对内容基线 **441 个提交**。
- 远端查询曾超时；本记录不声称已核实 GitHub 此刻的最新提交。
- 初始差异清单 1,819 项：1,506 更新、145 无文本冲突合并、14 删除、118 冲突、28 本地删除、8 策略审查。这是上游增量统计，不是本次 Git 工作树修改数。
- 代码修改在本应用与允许更新的 DishUI 软链中；`references/openidea` 保持只读。没有提交、创建分支或修改暂存区。

**长期约束：DishUI 是本产品的新实现。合入上游新增功能时适配其业务与交互契约，不恢复上游旧 UI。库能力不足先补 DishUI，由用户手动发布，再决定切换线上依赖。**

## 已落地内容

| 范围 | 整合结果与保留项 |
| --- | --- |
| Rust / Tauri | 合入 CLI、MCP、运行调试、构建、工作区等更新；保留 Model Gateway、Tauri 2 产品身份、空 updater endpoints。重新生成 IPC 绑定，保留 7 个 Gateway 命令。 |
| Agent | 模型与 effort 合并选择、首任务前发现模型/命令、运行菜单等使用 DishUI；保留 Thinking、ToolChips、ApprovalCard 和 Gateway。补齐工具输出展开、字体/图标密度、流式 Mermaid 及国际化。 |
| Git / 数据 | 保留 DishUI CommitLog、HostedEditor/CodeEditor、SourcePreview，接入列拖拽与真实 DOM 顺序、commit 流程、Oracle、查询 console 等更新。 |
| 工作台 / 设置 | 接入 toolbar、status bar、toolwindow bars 显隐、最大化、缩放、完整 Project Structure 和多配色设置；保持本地主题和编辑器配色优先级。 |
| Markdown / 插件界面 | Markdown、Mermaid、Markmap 继续由 DishUI 渲染，保留源码双向滚动、缩放、安全链接策略和流式追尾。插件 API 1.4 页面、日志和设置使用 DishUI。 |
| DishUI | 补齐菜单/浮层/Tree/Tabs/分栏/原文上下文、CommitLog `columnOrder`、SearchField 平台快捷键提示、Select/SelectListbox `rowHeight` 等能力；修复 SSR 顶层 Image、Markmap 主题继承。新增展示能力归入库现有组件族，而非重建应用 UI。 |
| 启动与品牌 | 保留 DishUI 初始化和样式顺序，合入启动错误展示、page swipe 与挂载后 splash 清理；反馈链接使用实际 origin 对应的 `pingf/ThoughtWorks`，来源说明保留 OpenIDEA。 |

应用 `src/ui` 不恢复被删除的大写组件实现；功能控件从 DishUI 消费，应用只保留翻译、命令、图标资源、编辑器模型、拖放等宿主职责。

### 服务与协议边界

- `ide-gateway` 使用 **Rust + Salvo**；`thoughtworks-server` 是 **Rust stdio JSON-RPC** 服务。
- `docs/archs/ide-api-backend-adapter.md` 的通用 HTTP/WebSocket `ide-server` 仍是架构骨架，不应将 Gateway 编译成功称为该骨架已全部实现。
- 插件 ABI 保持 **`openidea:plugin@1.4.0`**；host/SDK WIT 一致。冻结快照保持 **1.3.0**，发布准备时才更新。
- 保留 `openidea-plugin/1`、`openidea-key/1` 签名域、manifest aliases、SDK package alias、`ai.openidea` Java 类与 `openidea.java.*` / Kotlin 命令。
- 保留插件页面 `window.openidea` / `window.thoughtworks` 双品牌兼容，不将显示品牌替换用于协议标识。
- 远程 SSH、WSL、container 不再用产品版本 `0.1.25` 选择上游协议 1 的 server；显式使用兼容协议 2 的 **上游 v0.1.39**。本地同构建 binary 仍优先，握手/校验和不放宽。上游 server 不保证具备本地 Gateway 扩展，需要时提供 `THOUGHTWORKS_SERVER_BINARY`。

## 发布与仓库策略

| 初始策略审查项 | 最终决定 |
| --- | --- |
| `.github/pull_request_template.md` | 不接管上游协作模板；本轮不改变父仓库 PR 流程。 |
| `.github/workflows/ci.yml` | 保留产品流程，增加本地四个 job 的 timeout；未将上游新增 CI 部署配置直接覆盖本地。 |
| `.github/workflows/cnb-mirror.yml` | 不引入、不启用镜像发布。脚本需要显式 `CNB_REPO` / `GITHUB_REPO`；默认 dry-run，`--apply` 才写远端，删除还需 `--prune`。Bearer 请求限制 HTTPS CNB API 与仓库前缀、禁用重定向并设置超时。 |
| `.github/workflows/language-smoke.yml` | 保留本地产品环境与产物命名；本轮不宣称已执行完整多平台语言工具链 smoke。 |
| `.github/workflows/plugins-index.yml` | 保留真实上游 registry 和本地工具身份；加入 fork 的定时触发限制。未执行远端 release 写入。 |
| `.github/workflows/release.yml` | 保留产品产物、签名设置；补回发布前 API snapshot 门禁，不为通过门禁伪造开发快照。 |
| 应用 `AGENTS.md` | 不引入会覆盖根项目规则、恢复旧 UI 体系的上游指令。 |
| 应用 `README.md` | 保留 ThoughtWorks 说明，纠正来源和下载/源码入口，明确性能表属于上游测量、不是本 DishUI 版本实测。 |

这些 workflow 位于应用子目录，并不是父仓库根的自动发布入口；未授权发布或调整远端仓库。

发布准备工具保留真实 WIT namespace，并在修改版本或调用 Cargo 前校验输入；失败恢复和镜像操作边界有临时目录/mock 测试。详情见 [release-preparation.md](release-preparation.md)。

## 验证结果

本轮包含以下实际通过的检查；不同批次有重叠，不将它们相加作为全量测试数。

| 检查 | 结果 |
| --- | --- |
| `pnpm lint` | **0 warnings / 0 errors** |
| `pnpm typecheck` | 应用、Node、perf、scripts、smoke 全部通过 |
| `pnpm build` | TypeScript、Vite 生产构建、Safari 16 startup API / bundle syntax 检查通过；保留大 chunk 提示 |
| `CARGO_TARGET_DIR=../../.cargo-target cargo check --workspace --all-targets --locked --offline` | 通过 |
| Rust 定向测试 | 前期相关集 411 passed / 6 ignored；后续安全集 5 passed、远程版本纯单测 6 passed；未运行完整 workspace 测试套件 |
| SDK / 插件离线检查 | SDK 53 项、41 个独立 crate、Java 离线契约及 Lombok javac 回归通过；不等于已重建 WASM |
| `boot.spec.ts` + `dishui.spec.ts` | 系统 Chrome **12/12** 通过，含启动失败/超时、CodeEditor、merge/diff、菜单、GitLog；见 [upstream-vcs-validation.md](upstream-vcs-validation.md) |
| 收尾单测批次 A | 11 文件 **288 passed / 6 原有 skipped**：平台、国际化、debug toolwindow、图标行高、发布脚本等 |
| 收尾单测批次 B | 5 文件 **189 passed**：release prepare、CNB mirror、Markdown links、GitLog UI、Paste History |
| DishUI 库 | 构建通过；菜单/Tree/Tabs/Select/CommitLog、SSR、Markdown/Markmap 等定向浏览器及单测通过 |
| 参考目录 | 最终 `git status --porcelain` 为空，HEAD 未改动 |
| 差异空白检查 | 排除生成的 `src/bindings.ts` 后通过；该生成器仍产生尾随空白，未手改生成结果 |

### 尚未完成的验证与发布步骤

1. **完整前端套件未取得最终通过汇总。** 首轮发现的具体失败已分组修复并复验；恢复会话后两个 `--shard=1/2`、`--shard=2/2` 分片各在 240 秒上限超时，没有继续自动增加预算。不能把定向通过等同于全量通过。
2. 未完成原生 Tauri/WebKit、多平台打包、真实远程 server、Oracle/JDT LS 等外部集成验收。
3. **需要用户手动发布 DishUI。** 当前仍为本地 link，未改版本、未发布 npm、未擅自切换线上依赖。独立 checkout 的可复现发布仍依赖后续固定库版本。
4. **42 份 WASM 源码指纹需要在真实重建后更新。** 保留上游预构建组件，不伪造指纹；发布前执行真实 plugin build 与校验。
5. 产品的 package/Tauri 与 Cargo 版本仍有既有差异，实际发布前需明确统一版本；发布预检会拒绝不一致输入，不隐式改号。

恢复会话时原 `plans/progress/upstream-047cac20/` 临时清单、备份与分组日志已不可用；本摘要记录可验证结果，但不声称这些备份仍存在。已移除本轮一次性合并脚本，避免无清单情况下再次重放旧基线转换。未来整合应从本轮目标重新核对内容基线和本地差异，不能全树覆盖。
