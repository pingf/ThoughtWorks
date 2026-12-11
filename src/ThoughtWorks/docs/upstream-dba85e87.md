# OpenIDEA → ThoughtWorks 整合：dba85e87

## 基线与范围

- 任务：`plans/3.md`，将参考仓库最新 PR 适配到 `src/ThoughtWorks`，服务端保持 Rust，UI 保持 DishUI。
- 上一轮目标：`047cac209bbd171d556c543dc771359a3c4a9071`（见 [upstream-047cac20.md](upstream-047cac20.md)）。
- 本轮目标：本地 `references/openidea` HEAD `dba85e87`，**169 个提交**，涉及 1,008 个文件。
- 文件分类：538 直接采用、128 无冲突三方合并、203 新增、25 删除、43 二进制，其余逐个解决冲突。
- `references/openidea` 保持只读（`git status --porcelain` 为空）。未提交、未建分支。

## 已落地内容

| 范围 | 整合结果与保留项 |
| --- | --- |
| 编辑器 | 视图保留缓存（#2282）：`slot.ts` 采用上游 kept-view 模型，DishUI `CodeEditor` 宿主新增 `mount`/`unmount`，由宿主掌管视图生命周期；标签条在可见时跳过布局测量。 |
| Markdown / Mermaid | 查找与选区高亮（#2413）移植到本地 `live.ts`、`MarkdownEditor.tsx`；Mermaid id 作用域与 classic 外观（#2288、#2322）补入 DishUI。 |
| Agent | `SessionEditor` 保留 DishUI `ToolChips`/`Thinking`/`TaskRows`/`LoadingState`，接入上游折叠渲染（`Fold`/`FoldedContent`）、离屏行与加载失败/空状态。 |
| Git / 数据库 / Docker | GitLog 保留 DishUI `CommitLog`，增加滚动中悬停暂停（#2358）；接入 Compare with Revision（#2422）、分支重命名选中（#2398）、布尔/枚举单元格编辑（#2415）、Docker Services 面板与日志编辑器。 |
| 更新 | `UpdateSource` 移入 `ide_core::updates`，加入 nightly 标志；保留本地镜像 env `THOUGHTWORKS_UPDATE_MIRROR_ENDPOINT` 与空 updater endpoints，不接入上游 CNB 地址。 |
| 插件 | API 升至 `openidea:plugin@1.5.0`（host/SDK WIT 一致）；按上游移除 excalidraw 插件。 |
| 设置 / i18n | `zh.json` 键级三方合并（+204/−6）；主题文档继续放在 `docs/plugins/themes.md`，生成脚本与测试同步路径。 |

应用 `src/ui` 不恢复上游已由 DishUI 取代的组件（Spinner、LogPane、List 等）；导入统一走 `dishui/host`。

### DishUI 补齐（需手动发布）

- `CodeEditorHost` 可选 `mount(parent)` / `unmount(view)`。
- Mermaid：导出 `uniqueSvg`、`mermaidThemeVariables(palette)`，默认 `look: 'classic'`；新增宿主测试。
- 宿主适配器：`isActionRunning(id)`；`getAction(id, arg)` 按菜单项参数判断可用性（#2422）。
- `IconButton`：运行中的 `indicatesRunning` 动作显示 spokes Spinner，`aria-busy`/`aria-disabled`，忽略重复点击（#2371）。
- `Dialog`/`Modal`：`restoreFocus` 回调，关闭时可不归还焦点（#2403）。
- `Input`：`autoSelect`，首次聚焦选中预填值（#2398）。
- `Select`：选项 `verbatim`，用户值不经翻译（#2415）。
- `LogPane`：`actions` 工具栏插槽（Docker 日志）。
- `ConsoleFindBar`：窄面板两行布局（#2387）。
- `EditorTabs`：IntersectionObserver 记录完全可见的标签，切换时不强制布局（#2282）。

## 未采纳的上游内容

- nightly 发布 workflow 与 `scripts/nightly-prepare*.ts`（硬编码上游端点）；`release.yml` 保持本地。
- 上游 CNB 更新端点、README 社区/微信/贡献者区块与 `.github/assets`。
- 产品身份保持：Cargo 0.1.25、package/Tauri 0.1.0、`com.thoughtworks.ide`。
- 协议标识保持：`ai/openidea/usages` Java 包、`openidea-plugin/1` 签名域、远程 server 上游 v0.1.39 策略、插件市场与 SDK 仓库地址。

## 验证结果

| 检查 | 结果 |
| --- | --- |
| `cargo check --workspace --all-targets` | 通过 |
| `pnpm gen:bindings` | 重新生成，保留 Gateway 命令 |
| `pnpm typecheck` / `pnpm lint` | 通过 / 0 问题 |
| `pnpm vitest run`（全量） | 797 文件，9,726 passed / 6 skipped；沙箱内 `scripts/dev-session.test.ts` 3 项因禁止监听端口失败，沙箱外 5/5 通过 |
| `pnpm build` | 通过 |
| DishUI `npm run build` / `typecheck` / `npm test` | 通过；单测 3,640 项 0 失败 |

合入后修正的测试仅调整为 DishUI 的可访问结构（Select 为 `combobox`、调整手柄为 `button`、Tree 展开用 `data-chevron`、Thinking 块等），不改变被测行为。

### 待完成

1. **手动发布 DishUI**，再决定是否把 `link:` 依赖切到线上版本。
2. 未运行 `cargo test --workspace`、e2e 与原生 Tauri 多平台验收。
3. 插件 WASM 需真实重建后更新指纹。
