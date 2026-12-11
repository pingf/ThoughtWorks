# OpenIDEA → ThoughtWorks 整合：2b75b79e 与原生 Antigravity CLI 支持

## 基线与范围

- 上游整合（`plans/3.md`）：从上一基线 `0590a255e85e9f5d2bf0484092e9a9d6ac6911f3` 三方合并只读参考树 `references/openidea` 至 `2b75b79ea090c6fcb7ed97e5779418f09e287054`（488 个提交、1,961 个变更文件）。
- `references/openidea` 严格只读未改动；合并前备份与报告位于 `plans/progress/upstream-2b75b79e/`。
- `dishui` 保持本地链接依赖（`"dishui": "link:../../references_can_update/dishui"`），`src/ui/` 保持零大写组件实现。
- 后端服务全部由 Rust 实现（Tauri 2 + Salvo `ide-gateway` + DuckDB 2.0 `ide-store` + Keychain 凭据引用 + 远程 `thoughtworks-server`）。

## 上游 2b75b79e 整合要点

| 领域 | 整合内容 |
| --- | --- |
| Rust 后端与 IPC 宏重构（`#3598`） | 合入 `ide-command`、`ide-flutter` 新 crate 与 `#[command]` / `#[desktop_command]` 统一命令目录；将 ThoughtWorks 本地 `gateway_*`、`wiki_*`、`ui_state_*`、`settings_*`、`project_config_*` 命令全部迁移到同一声明目录，`routes_exactly_the_commands_a_server_of_this_build_declares`、`blocking_commands` 与 `export_bindings` 全部通过。 |
| 插件 ABI 与官方插件 | 同步至 `openidea:plugin@1.14.0`（SDK 冻结发布快照保持 `1.4.0`，应用版本保持 `0.1.0`），重建全部 16 个官方插件与 32 个测试 fixture（`plugins/build.sh --check` 全绿）。 |
| DishUI 组件库补齐 | 在 `references_can_update/dishui` 中补齐 `HostAdapter.rowHeight`（联动 Compact Mode 与图标主题行高）、`Radio` `aria-label`、`Toast` 多行换行、`Popover` `data-resized`/`maxHeight`、`Select` 树缩进与 `keepOpen`、`SplitGroup.elementRef` / `SplitPanel.disabled`（保持编辑器跨模式不重挂载）、`EditorTabs.error` 波浪线、`VirtualTree.clearSelection()` 与 `⌘F/Ctrl+F` 速搜、`dialogFieldsetStyles` 导出并完成本地 `pnpm build`。 |
| 编辑器、VCS、设置与调试 | 合入窄窗口/窄 Dock 适配、VCS 回滚勾选树、多仓库分支菜单独立展开、MergeEditor 曲线连接带、Run 控制台折叠、Flutter DevTools / 设备选择、JDBC 驱动配置与 Markdown 分栏模式持久化（继续使用 DishUI `CodeEditor`、`CommitLog`、`Markdown` + 双向滚动与 DishUI AI 组件）。 |

## 原生 Antigravity CLI（`agy`）支持

- **原生内置驱动（`crates/ide-agent/src/native/antigravity/`）**：
  - 新增 `Driver::Antigravity` 与内置 provider `"antigravity"`（名称 `Antigravity`），直接检测并使用本机已安装的 `agy` CLI（通过 `native::newest_install("agy")` 定位最新安装，无需从市场下载 ACP 包）。
  - 通过进程内 ACP shim 包装 `agy acp --stdio`，完整支持会话创建/恢复/关闭、工具权限审批、系统提示追加（`systemPrompt`）、以及全部模型、按模型思考深度（`thought_level`）与执行模式（`mode`）的原生发现和实时切换。
- **实时额度查询（`quota.rs`）**：
  - 调用 `agy --print "/usage" --output-format json --print-timeout 15s`（0 LLM turns）解析 Gemini 与 Claude/GPT 5 小时/每周额度桶及重置时间，在会话建立与每轮对话结束后以 `thoughtworks_limits` 事件实时推送到前端。
- **IDE 内登录验证与账号管理**：
  - 新增 Rust IPC 命令 `agent_auth_status`、`agent_authenticate`、`agent_logout`、`agent_refresh_limits`。
  - 前端新增 `AntigravityStatusBar`（集成于 Agent 面板首页与 `Settings › Agents › Coding Agents`）及会话认证失败内联登录按钮：支持显示 CLI 版本与订阅等级（如 `Google AI Ultra`）、5h/7d 额度进度条与重置倒计时、手动刷新额度、以及 IDE 内一键选择登录方式（Google OAuth / Gemini Enterprise / Gemini API Key / Agent Platform）并自动刷新模型列表与额度。

## 验证

- `git -C references/openidea status --porcelain`：空（只读参考树未修改）
- `cargo check --offline --workspace --all-targets`：通过（0 错误，0 警告）
- `cargo test -p ide-agent native::antigravity`（含针对本机 `agy` 1.5.13 的实机 `--ignored` 集成测试）：通过
- `cargo test -p thoughtworks --lib commands::tests --test export_bindings --test blocking_commands`：全部通过
- `cargo test --manifest-path sdk/rust/thoughtworks-plugin/Cargo.toml --offline`：69 项全部通过
- `bash plugins/build.sh --check`：16 个官方插件 + 32 个测试 fixture 全部 `ok`
- `pnpm --dir references_can_update/dishui run build`：通过
- `pnpm --dir src/ThoughtWorks run typecheck`（7 套 tsconfig）：0 错误
- `pnpm --dir src/ThoughtWorks run lint`（2,875 文件）：0 警告，0 错误
- `pnpm --dir src/ThoughtWorks run build`（含 Safari 15.4 检查）：通过
- Vitest（DishUI 宿主、主题、密度、Antigravity、Agents、VCS、编辑器、Markdown 分栏等 470+ 用例）：全部通过
