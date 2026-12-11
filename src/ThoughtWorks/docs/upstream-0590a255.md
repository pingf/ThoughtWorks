# OpenIDEA → ThoughtWorks 整合：0590a255

## 基线与范围

- 任务：`plans/3.md`，同时接入新版 DishUI 的纸墨风格主题选择项（`dishui-scale` / `dishui-scale-dark`）。
- 上一整合点：`a8643366c8e0d91609a96e63638953f8d0c18e09`（记录见 `plans/progress/README.md`）。
- 本轮目标：本地只读 `references/openidea` HEAD `0590a255e85e9f5d2bf0484092e9a9d6ac6911f3`，共 515 个提交、1,879 个变更文件。
- `references/openidea` 严格只读（`git -C references/openidea status --porcelain` 为空）；未对工作区执行 `git add` / `commit` / `reset` / `checkout`。
- 每个文件按“上游基线 `a8643366` / 本地当前 / 上游目标 `0590a255`”三方合并：156 个策略跳过、1 个删除、451 个新增、7 个干净重命名、832 个未分化直接取上游、269 个干净三方合并、4 个语言包 JSON 合并、159 个冲突逐一解析。合并前的本地文件备份与报告位于 `plans/progress/upstream-0590a255/`。
- 后端服务全部由 Rust 实现：Tauri 2 主进程、Salvo `ide-gateway` 模型网关、DuckDB 2.0 `ide-store` 配置/Wiki/状态持久化、Keychain 不可变凭据引用以及远程 stdio `thoughtworks-server` 保持本地架构不变。

## 整合内容

| 领域 | 上游主要演进 | 本地整合结果 |
| --- | --- | --- |
| Rust 后端与远程服务 | `ide-streams`、系统原生通知（`tauri-plugin-notification`）、无标题文档与另存为（`doc_open_untitled` / `doc_save_as` / `doc_language`）、数据库控制台与外部工具（`db_consoles` / `db_tool_*`）、WSL 路径与离线目录处理 | 全量接入 Rust `crates/*` 与 `src-tauri`；保持 `com.thoughtworks.ide`、产品版本 `0.1.0`、远程协议解耦校验、DuckDB 扩展打包及 `trust.rs` 受限命令白名单（补入 `wiki_*`、`ui_state_*`、`settings_revisions` 等本地只读/状态命令）。 |
| Agents 与 MCP | `AgentCatalogs` 模型目录探测、Copilot 原生无头驱动 + ACP 回退、会话级 MCP 覆盖、MCP JSON 编辑/外部配置发现/连通性测试、任务归档与草稿附件 | 接入全部新命令与 DuckDB `KvRepo` 状态存储；MCP JSON 保存与导入走 `SettingsStore`（DuckDB）+ Keychain 不可变凭据引用；保留网关路由凭据预留、会话级 `instructions` 透传、`@wiki` 引用及 DishUI AI 组件（`Thinking`、`ToolChips`、`ApprovalCard`、`TaskRows`、`LoadingState`、`AgentRunCard`）。 |
| 插件 ABI 与官方插件 | WIT `openidea:plugin@1.10.0`（新增 `build-graph`、`lsp-requests`、`launch-configurations`），内置 Atom One 主题迁出为插件（`settings_removed_theme` 回退提示） | `wit/` 与 `sdk/rust/thoughtworks-plugin/wit/` 同步至 `1.10.0`，SDK 冻结发布快照保持 `1.4.0`；16 个官方插件与 30 个 Wasm 测试 fixture 重建并通过 `plugins/build.sh --check`；移除 `tokens.css` 中已迁出的 `one-light` / `one-dark` 块。 |
| 编辑器与语言视图 | Jupyter Notebook 多选/拖拽/目录大纲、Markdown/OpenAPI/GraphViz 视图增强、LSP 实现导航标记、Python/SQL/PHP/HTML/Astro 语法与补全演进 | 主编辑区、嵌入式编辑器与对比视图继续由 DishUI `CodeEditor` 承载；Markdown 预览与文档弹窗继续使用 DishUI `Markdown` 并保留分栏双向滚动联动。 |
| VCS、数据库、调试与运行 | `GitLog` 拆分为 `src/features/vcs/log/*`、变更列表按仓库分组与未版本化分组、JVM 堆快照抓取（`HeapCapture`）、测试树全部展开/折叠与重跑 | `CommitList.tsx` 继续使用 DishUI `<CommitLog>`（移除上游自绘 `CommitRow.tsx`）；调试器内存视图、测试树、数据库控制台及 HTTP Client 全量合入。 |
| 主题与纸墨风格（Paper & Ink） | 上游插件主题分组选择器与即时预览生命周期 | 接入新版 DishUI 内置的纸墨浅色/深色主题（`dishui-scale` / `dishui-scale-dark`），在设置“外观 → 主题”、跟随系统明暗首选主题、欢迎页定制、标题栏齿轮菜单与快速切换（`⌃\``）中提供选择项（`DishUI · Scale Paper` / `DishUI · 纸墨浅色`、`DishUI · Scale Dark` / `DishUI · 纸墨深色`），并在 `src/styles/dishui.css` 补齐朱砂焦点环、激活页签描边与硬偏移墨影。 |

## DishUI 组件库补齐（`references_can_update/dishui`）

为承接本轮上游交互演进并保持 `src/ui/` 零大写组件实现，已在 `references_can_update/dishui` 中补齐并完成 `pnpm build`（**待维护者手动发布线上版本后再切换 `src/ThoughtWorks/package.json` 中的 `link:` 依赖**）：

- `HostAdapter`（`src/host/adapter.tsx` / `style.css`）：新增 `registerKeyClaim`，补齐双态叠层关闭图标样式与 `chip` 变体触发器悬停态。
- `IconButton`（`src/components/IconButton/index.tsx` & `Button/host.tsx`）：`icon="close"` 支持宿主双态图标；默认 `tooltipAttributes` 置于 `{...rest}` 之前，尊重调用方显式传入的 `data-tooltip`（如调试器堆快照说明）。
- `VirtualTree`（`src/components/VirtualTree/*`）：支持 `TreeHandle.reveal()`、`speedSearchField` 搜索栏与“仅显示匹配项”过滤切换、`rowTint`、修饰键退格（`⌘⌫` 清空 / `⌥⌫` 按词删除）及折叠父节点时连带收起已展开后代。
- `Select` / `VirtualList` / `Menu` / `Resizable` / `EditorTabs` / `TooltipHost` / `ConsoleFindBar` / `Markdown`：补齐闭合态键入即搜、`initialQuery`、`renderAction`、`autoFocus`、`MenuItem.preview`、`SplitGroup` 命令式句柄与动态 `storageKey` 恢复、`showCloseButton`、`tintStrength`、`autoEllipsis`（4 层截断祖先探测并拼接自身 `data-tooltip`）及 `<center>` 标签白名单。

## 验证

| 检查项 | 结果 |
| --- | --- |
| `git -C references/openidea status --porcelain` | 通过（输出为空，参考目录未改动） |
| `cargo check --offline --workspace --all-targets` | 通过（0 错误，0 警告） |
| `cargo test -p thoughtworks --test export_bindings --test blocking_commands` | 通过（`src/bindings.ts` 与 `commands.snap` 已同步更新） |
| `cargo test --manifest-path sdk/rust/thoughtworks-plugin/Cargo.toml` | 66 项全部通过（含 `1.4.0` 冻结快照与 `1.10.0` WIT 覆盖率） |
| `bash plugins/build.sh --check` | 通过（16 个官方插件 + 30 个测试 fixture 最新） |
| Rust 核心 crate 单测（`ide-agent`、`ide-workspace`、`ide-streams`、`ide-plugin`、`ide-sdk`、`thoughtworks`、`ide-host`） | 1,226 项通过，0 逻辑失败 |
| `pnpm --dir references_can_update/dishui run build` | 通过 |
| `pnpm --dir src/ThoughtWorks run typecheck` | 通过（全部 6 套 tsconfig 0 错误） |
| `pnpm --dir src/ThoughtWorks run lint`（`oxlint`） | 通过（2,594 个文件 0 警告、0 错误） |
| `pnpm --dir src/ThoughtWorks run build` | 通过（Vite 生产构建 + Safari 15.4 启动语法检查通过） |
| 定向与架构门禁 Vitest（DishUI 宿主、主题与纸墨配色、对比度、间距 token、自定义属性、持久化门禁、弹窗门禁、多语言目录 `textCatalog`、编辑器、Agents、VCS、调试器、运行等） | 全部通过 |

## 后续提醒

- `references_can_update/dishui` 已在本地更新并构建 `dist/`，请**手动发布新版 DishUI** 后，再将 `src/ThoughtWorks/package.json` 中的 `"dishui": "link:../../references_can_update/dishui"` 更新为线上版本号。
