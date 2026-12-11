# OpenIDEA → ThoughtWorks 整合：0abaf6c7

## 基线与范围

- 任务：`plans/3.md`。
- 上一整合点：`fe69210ef089b7c2bc99429dfc098c062352c74b`（记录见 `docs/upstream-fe69210e.md`）。
- 本轮目标：本地 `references/openidea` HEAD `0abaf6c777239d909e598b55be60bcb03846dace`，共 25 个提交、161 个变更文件。
- `references/openidea` 只用于读取源码与历史；未修改参考树，未提交、暂存或重置工作区。
- 每个文件按“上游旧版 / 本地当前 / 上游新版”三方合并：117 个干净合并，13 个冲突逐一处理，31 个属于版本发布提交未合入（见下文）。
- 服务仍由 Rust 实现：新增的 Linux GTK 文件选择器、外部 Agent 会话扫描与导入、ACP 认证后重试、调试启动加载 `.env`、JUnit 使用构建 JDK、SQL Server 列出全部数据库、LSP 进度任务超时标记等均为 Rust，经 Tauri 命令暴露。

## 整合内容

| 领域       | 上游 PR                                                   | 本地结果                                                                                                                                                                                                                                                                                              |
| ---------- | --------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 文件选择器 | #2394                                                     | 所有打开/保存选择器统一经 `src/platform/dialog.ts`；Linux 上既无 xdg-desktop-portal 也无 zenity 时，改用后端 GTK 选择器（`file_dialog_needs_gtk`、`gtk_pick_paths`）。`dialog.test.ts` 守卫源码不再直接导入 `@tauri-apps/plugin-dialog`。                                                             |
| Agents     | #2640、#2637、#2631、#2645、#2652、#2653、#2655、c96206ce | 列出并导入在其他应用中开始的会话（Claude Code、Codex 等）；ACP 认证报错后重新建立会话；输入区显示 Codex ACP 的协作模式；工作行只显示 Working 与整轮耗时；去掉状态栏重复的 Changes 开关；拖选对话不进入输入框；回复中的列表选择不断开；不再列出 Claude Code、Codex 的 ACP 适配器，Quote 按钮改为方形。 |
| VCS        | #2605                                                     | 项目视图的仓库根旁显示分支与传入/传出提交数（设置 › 版本控制 › Git，默认关闭），仅在 `.git` 变化或根集合变化时查询。                                                                                                                                                                                  |
| 运行与调试 | #2627、#2633、#2615                                       | JUnit 运行配置使用构建的 JDK；调试启动加载运行配置的 `.env` 文件；Run 控制台跟随 设置 › 工具 › 终端 的字体，行高随字号变化。                                                                                                                                                                          |
| 终端       | #2638                                                     | 高亮可见区域内与选中文本相同的内容（设置 › 工具 › 终端）。                                                                                                                                                                                                                                            |
| 数据库     | #2629                                                     | SQL Server 连接列出主机上的全部数据库。                                                                                                                                                                                                                                                               |
| Maven      | #2639                                                     | 链接 Windows 路径的不同写法；选中项目外的 POM 时提示。                                                                                                                                                                                                                                                |
| 项目视图   | #2657                                                     | 工作区之外的项目根保留其图标。                                                                                                                                                                                                                                                                        |
| LSP        | #757                                                      | 长时间不再报告的进度任务标记为停滞。                                                                                                                                                                                                                                                                  |
| 编辑器     | #2632、#2634                                              | 无书签的文件中书签 gutter 完全收起；从 `.icls` 导入 WebStorm 的 JavaScript/TypeScript 颜色。                                                                                                                                                                                                          |
| 插件       | #2654、#2619、#2643                                       | 已安装标签页显示可用更新；与默认值相同的插件设置也会保存；官方示例测试命令预算加长。                                                                                                                                                                                                                  |
| 搜索       | #2625                                                     | 关闭预览时显示结果列表。                                                                                                                                                                                                                                                                              |

## 适配说明

- 品牌：上游新增的 `openidea-terminal-selection-*` 类名、`OPENIDEA_TERMINAL_SHOTS` 环境变量、`cm-openidea-bookmark*` 选择器和 `external.rs` 注释均改为 ThoughtWorks；Agents 文档表头的命令列保留 “ThoughtWorks 启动的命令”。协议与 ABI 标识不变。
- Run 控制台：本地已改用 DishUI 的 `useVirtual`，上游改的是 `@tanstack/react-virtual`，“跟随终端字体”按本地实现手工移植：行高参与估算、已测量缓存、跟随到底判断与重新测量。
- 冲突处理保留两侧：本地 Model Gateway 模块与上游 `external` 模块并存；本地 DishUI 导入与上游新增的导入（`DecorationSegment`、外部会话函数、Quote 样式）合并；工作行保留本地 DishUI `LoadingState`，按上游去掉工具名；Agents 测试保留本地 `thoughtworks.cursor.approval` 并加入上游的协作模式断言。
- 文案：en/zh 按键合并（en 新增 4 条、zh 新增 7 条，删除不再使用的 `Show changes`），俄语、德语同步补齐 7 条并删除 `Show changes`。本地还有一处测试点击 `Show changes` 按钮，已按上游改为点击 “N changed file(s)” 芯片。

## 未合入

- v0.1.41 发布提交（55bc093f，31 个文件）：上游 `Cargo.toml`、`package.json`、`tauri.conf.json` 的版本号，以及因此改变的 `Cargo.lock`；本地版本号独立维护，不跟随上游。
- 同一提交把插件 API 快照 `tests/api/released/` 从 1.4.0 同步为 1.5.0。按 `docs/release-preparation.md`，快照只在本地实际发布时由 `release:prepare` 同步；本地开发 WIT 为 1.5.0、快照保持 1.4.0，兼容性测试继续对比 1.5 与 1.4。

## 验证

| 检查                                                                                      | 结果                                                                                                     |
| ----------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------- |
| `cargo check --workspace --tests` / `cargo clippy --workspace --tests`                    | 通过，无警告                                                                                             |
| `pnpm gen:bindings`                                                                       | 通过；新增 GTK 选择器、外部会话扫描与导入等命令，及 `highlightSelection`、`showBranchInProjectView` 字段 |
| Rust 受影响 crate 测试（`ide-agent`、`ide-core`、`ide-lsp`、`ide-sdk`、`ide-host`、应用） | 1,616 项通过；`ide-sdk` 单线程 217 项全部通过                                                            |
| `pnpm exec tsc --noEmit`                                                                  | 通过                                                                                                     |
| `pnpm exec vitest run`（全量）                                                            | 817 个文件 10,036 项通过；6 项失败中 5 项单独重跑通过（负载），1 项为选择器差异，已修                    |
| `oxlint` / `oxfmt`                                                                        | 通过                                                                                                     |

负载相关：`ide-sdk` 的两个 Go 缓存用例与 `apply::java_compiler_tests::compiler_defaults_live_in_the_cache_and_preserve_other_options` 在整组并行时失败，单线程全部通过；上游本轮只给 `apply.rs` 加了 JUnit JDK 的逻辑，未改这些用例。前端 5 项（取色 gutter、快捷键参考、GitHub PR 列表、超长行对比、语言服务器页）只在 817 个文件同时运行时超时，单独运行通过。

选择器差异：上游新增的协作模式测试按 `button` 查找，DishUI 的 `Select` 渲染为 `combobox`，测试已按此调整并注明原因（产品渲染与上游一致，`aria-label` 为 “Collaboration mode”）。

未运行：原生 Tauri 多平台验收、Linux 无 portal 环境下的 GTK 选择器实测、真实 SQL Server 连接。
