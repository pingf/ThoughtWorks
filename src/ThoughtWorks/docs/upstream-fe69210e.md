# OpenIDEA → ThoughtWorks 整合：fe69210e

## 基线与范围

- 任务：`plans/3.md`。
- 上一整合点：`4779d845712e4d071ff14f28d66e66f2ffca2cf7`（记录见 `docs/upstream-4779d845.md`）。
- 本轮目标：本地 `references/openidea` HEAD `fe69210ef089b7c2bc99429dfc098c062352c74b`，共 91 个提交、503 个变更文件。
- `references/openidea` 只用于读取源码与历史；未修改参考树，未提交、暂存或重置工作区。
- 每个文件按“上游旧版 / 本地当前 / 上游新版”做三方合并，本地品牌适配、DishUI 迁移、俄语/德语目录及近期修复全部保留。
- 服务仍由 Rust 实现：新增的 MCP 配置、Agent 回滚、Oracle thin 驱动、cURL 互转、ESLint、Compose LSP、npm 版本补全、窗口缩放等后端均为 Rust，经 Tauri 命令暴露。

## 整合内容

| 领域          | 上游 PR                                                                                                                      | 本地结果                                                                                                                                                                                                                                                                                                        |
| ------------- | ---------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Agents        | #789、#2599、#2519、#2502、#2563、#2589、#2590                                                                               | 为 Coding Agent 配置外部 MCP 服务器（增删、启停、导入）；回滚 Agent 任务改动并保留用户编辑；选中文本浮出 Quote 按钮；流式回复可向上滚动；错误带 Agent 详情；恢复会话先连接再读对话；Claude 各模型会话前即可选择 effort。设置页为 Coding Agents（450）、External MCP Servers（475）、本地 Model Gateway（480）。 |
| 插件运行时    | #2383、#2524、#2565、#2012、#2602                                                                                            | 插件依赖与扩展点（API 1.5）、读取项目文件字节、MyBatis 按 namespace 查找 mapper XML（0.4.1）、Windows 路径与带扩展名程序查找修复。WIT 包 `openidea:plugin@1.5.0`、SDK 包名 `openidea-plugin` 与签名身份不变。                                                                                                   |
| 插件界面      | #2481、#2574、#2383、#2524                                                                                                   | 行标记按行和图标分组、图标收进 14px 列；Blocked 状态、Requires / Required by / Extension points；停用被依赖插件前确认；WebView `document.bytes()`。                                                                                                                                                             |
| VCS           | #2531、#2484、#2546、#2499、#2444、#2584、#2595、#1680、#2611、#2500                                                         | 拖入 changelist、blame 弹窗与按提交着色、嵌套仓库、两种忽略目标、显式命令反馈、按仓库更新/推送、移动 worktree、推送目标分支补全、Compare 工具窗口文件列表、模态 Local Changes 双击打开源文件。                                                                                                                  |
| 数据库与 HTTP | #2129、#2592、#2547、#2609                                                                                                   | Oracle 改用纯 Rust `oracledb` thin 驱动，删除 Instant Client 路径；包节点；HTTP 请求与 cURL 互转、环境文件、按编辑器检测编码读取（含 BOM）。                                                                                                                                                                    |
| 编辑器        | #1751、#2566、#2568、#2434、#2482、#2549、#2551、#2554、#2564、#2586、#2552、#2553                                           | 彩虹缩进参考线、空图标 gutter 折叠、取色器定位与完整控件、类型层级子类型回退、位置选择行容器列、Kotlin 注解着色、Introduce Variable 链式调用、按 Code Style 缩进格式化、Vim IME 与 `af`/`if` 文本对象、层级视图可关闭与无子类型箭头。                                                                           |
| 工作区与运行  | #2448、#2522、#2585、#2588、#2440、#2597、#2580、#2485、#2487、#2578、#2548、#2455、#2603、#2596、#2604、#2613、#2579、#2572 | 依赖项目导航、项目类型识别与排序、Maven 生成源码与 JDK、JUnit 运行配置、Django `src/` 环境、窄窗口运行配置、16px 测试图标、调试控制台输出、Compose 模式关联与端口转发、npm 版本补全、终端 Ctrl/Command+滚轮缩放、安装工具后重启语言服务器、隐藏项目根路径。                                                     |
| 设置          | #716、#2575、#2616、#2572                                                                                                    | 导入 IntelliJ IDEA keymap XML、Java 5–25 全部语言级别、插件格式化器移入 Code Style › Formatter、IDE MCP Server 与 External MCP Servers 分开命名、仅配置项目作为依赖候选。                                                                                                                                       |
| 原生平台      | #2459、#2516、#1916、#2614、#1450、#2561、#2587、#2545                                                                       | 凭据存储移出异步运行时（修复 Linux 嵌套运行时 panic）、ZIP 多字节路径、inotify 耗尽时轮询、窗口单步缩放、DAP 非 UTF-8 输出、启动页说明过旧的系统网页引擎、未处理的 Promise 拒绝不再中断启动。                                                                                                                   |
| 界面框架      | #2523、#2538、#2560、#2493、#2496、#2460、#2567                                                                              | 对话框避开 macOS 窗口按钮、主菜单按钮跟随工具窗口条、拖拽 splitter 保持光标、Find/Usages 16px 图标与 spinner、Search Everywhere 预览分栏可调、Mermaid 全屏与 PNG 导出、Select In 数字助记键。                                                                                                                   |
| 文本与文档    | #2576、#2577、#2601、#2449                                                                                                   | 上游新增 132 条中文译文，俄语、德语同步补齐；JUnit 不翻译；双语文档更新（数据库 thin 驱动、MCP、设置参考、插件格式化器位置）；新增 `SECURITY.md`。                                                                                                                                                              |

## 适配说明

- 品牌：上游新增代码中的 `openidea` 存储键、CSS 变量、类名、环境变量、Vim 动作名、Maven 跟踪文件（`thoughtworks.repositories`）、Oracle 驱动名和测试变量（`THOUGHTWORKS_ORACLE_TEST`）均改为 ThoughtWorks；协议与 ABI 标识（jdtls 命令、`openidea:plugin` WIT、`openidea-plugin` 包名、已签名插件身份）保持不变。
- DishUI：上游 `src/ui` 中已被 DishUI 替代的 Dialog、Menu、List、Splitter、Popup 改动移植到 `references_can_update/dishui` 对应 host 组件；新组件（MCP 设置页、Quote、取色器、blame 弹窗、推送分支补全等）只使用 `dishui/host`，未在应用内重建组件。
- 冲突处理保留两侧：本地 Model Gateway 注册与绑定、层级视图递归保护、运行配置 DishUI 分栏、调试器本地测试等均保留，并接入上游新增逻辑。
- 设置文档：上游设置表仍把 Chat、MCP Server 列在 Tools 下；本地实际在 Agents 分组，中英文文档按本地结构调整。
- 已删除过期文本：模块依赖占位、Oracle Instant Client 设置项、旧 `MCP Server`、`Format on save`（插件格式化器页）、`Export`。
- 插件二进制：本地原有的测试夹具与官方插件二进制与上游旧版逐字节相同，沿用上游新版；其中源码与二进制内嵌名称一致的直接沿用。以下 4 个从合并后的本地源码重新编译：MyBatis（本地构建，且含本轮 namespace 查找改动）、`test-runner` 与 `container-runner`（本地源码调用的外部程序名为 `thoughtworks-example-tests` / `thoughtworks-example-wrapper`，上游二进制内嵌 `openidea-example-*`，插件运行时找不到程序）、`misbehave` 测试夹具（`thoughtworks-process-2027` 等，同时保留上游新增的 `read-bytes` 命令）。WIT 中的 `openidea:plugin@1.5.0` 属于插件 ABI，不改。沿用的 `.sources` 指纹与本地源码指纹本来不一致，`plugins/build.sh --check` 合并前后均报 STALE，未改变。
- 示例脚本权限：`plugins/official/test-runner/thoughtworks-example-tests` 与 `container-runner/thoughtworks-example-wrapper` 是早先本地改名生成的，丢了可执行位（上游同名脚本为 755），插件在 PATH 上找到却无法运行。已恢复为 755；提交时需确认 git 记录了执行位。
- 端到端场景：上游新增场景按上游组件的 DOM 编写。DishUI 的 `Select` 渲染为 `combobox`、树展开图标为 `[data-chevron]`、分栏面板用 `id`、调整大小手柄为按钮、标签页关闭按钮名称带标签名；6 个场景按此调整选择器，每处注明原因。`e2e/fixtures.ts` 改为等启动页 `#splash` 移除后再开始测试。
- Vim：上游 IME 用例断言 Normal 模式下的原生输入会写入文档；本地在合并前已有 `modalInput`，Normal 模式不写入原生文本。实现与上游一致，该用例改按本地语义断言。

## 未移植

- `.github/ISSUE_TEMPLATE/config.yml`：本仓库没有 issue 表单，`blank_issues_enabled: false` 会阻止所有 issue，其中“最新版本”链接也指向不存在的发布。
- `SECURITY.md` 中的私密漏洞报告链接需要仓库所有者在 GitHub 设置中开启 Private vulnerability reporting（API 显示当前关闭）。

## DishUI 变更

应用直接链接本地 `references_can_update/dishui`（`link:`），本轮改动已构建到 `dist`。**需要维护者手动发布 DishUI 新版本**，再将应用依赖切换到线上版本。DishUI 仓库中与本轮无关的已有改动（GamePro、artifacts 等）未触碰。

| 组件                    | 改动                                                                                                                                                                                           | 来源         |
| ----------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------ |
| host adapter / Modal    | `HostAdapter.dialogTopInset`；Dialog/Modal `topInset`、`restoreFocus`；顶部弹出式最大高度；拖拽、缩放限制避开 macOS 窗口按钮；可调大小对话框高度上限改为遮罩层的 `100%`（`vh` 不随根缩放变化） | #2523、#2485 |
| `lockDragCursor`        | 拖拽期间锁定光标（`html[data-drag-cursor]`），从 `dishui/host` 导出；应用 `src/ui/index.ts` 转导出                                                                                             | #2560        |
| Menu                    | `numbers` 数字助记键（Menu、MenuList、`showContextMenu`）                                                                                                                                      | #2567        |
| VirtualList / List      | 稳定的行 id（`virtualListRowId`）；视口高度变化时保持当前行可见                                                                                                                                | #2496        |
| Resizable / SplitHandle | `focusOnPointerDown` 选项（默认 `true`）；键盘步长默认 5%，作用于应用内所有分栏                                                                                                                | #2496        |
| Markdown                | `mermaidDecorate`；`dishui/markdown` 导出 `renderMermaidIn`、`hasMermaid`、`MERMAID_SELECTOR` 等；滚轮缩放步长                                                                                 | #2460        |
| HighlightedText         | 支持 `tone`（推送分支补全的当前项高亮）                                                                                                                                                        | #1680        |
| Spinner                 | 尺寸改由 `--dishui-spinner-size` 控制，可用 class 覆盖                                                                                                                                         | #2487        |
| 构建                    | 新增 `dishui/core` 入口                                                                                                                                                                        | —            |

文档已同步更新：`HOST-ADAPTER.md`、`components/Modal.md`、`components/Menu.md`、`MARKDOWN-COMPONENT.md`、`components/VirtualTree.md` 及 CHANGELOG。

## 验证

| 检查                               | 结果                                                                                                                      |
| ---------------------------------- | ------------------------------------------------------------------------------------------------------------------------- |
| `cargo check --workspace --tests`  | 通过                                                                                                                      |
| `pnpm gen:bindings`                | 通过；新增 MCP、回滚、worktree 移动、cURL、窗口缩放等命令与类型，删除 `instantClient`                                     |
| Rust 受影响 crate 测试             | 17 个 crate 2,061 项通过；`ide-host`、`ide-run` 全部通过；应用库 129 项通过；MyBatis 插件 14 项通过                       |
| `pnpm exec tsc --noEmit`           | 通过                                                                                                                      |
| `pnpm exec vitest run`（全量）     | 816 个文件，10,010 项通过、8 项跳过                                                                                       |
| 端到端（本轮新增与改动的场景）     | 48 个中 47 个通过；`workspaceProjectTypes` 需要录像，代理阻止下载 Playwright ffmpeg，未能运行（去掉录像的临时副本已通过） |
| `oxlint`                           | 通过                                                                                                                      |
| `vite build` / WebKit 检查         | 通过；Safari 16 启动 API 与产物语法检查通过                                                                               |
| `cargo clippy --workspace --tests` | 通过（修正 1 处测试中的多余 `clone`）                                                                                     |
| DishUI                             | `pnpm run build`、`tsc` 通过；Resizable、Modal、IdePrimitives 浏览器测试 36 项通过                                        |

负载相关：`ide-dap` 的 `a_second_stop_kills_the_program_instead_of_waiting`（要求 2 秒内）在 18 个 crate 并行测试时失败过一次，单独连跑 3 次均通过；`ide-sdk` 的两个 Go 缓存用例（要求假 `rustc` 5 秒内启动）在整组并行时失败，单线程 217 项全部通过；应用的 `logging::tests::panic_record_names_thread_location_and_message` 与其他测试并行时争用全局 panic 钩子，单独运行通过。上游本轮未改这些逻辑与测试。

顺带修复（非本轮引入）：本地 `tokens.css` 早先把调色板公共规则改为 `:root[data-color-theme]:not([data-color-theme^="dishui-"])`，而 `src-tauri/src/theme_frame.rs` 只识别原选择器，Solarized、One 主题的原生窗口框架色读成了默认浅色。已让 Rust 端同时识别新选择器，`theme_frame`、`windows` 两项测试恢复通过。

未运行：全量端到端、原生 Tauri 多平台验收、Windows/Linux 平台测试、真实 Oracle 服务器连接（需 `THOUGHTWORKS_ORACLE_TEST`）。
