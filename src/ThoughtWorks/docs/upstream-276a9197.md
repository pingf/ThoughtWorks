# OpenIDEA → ThoughtWorks 整合：276a9197

## 基线与范围

- 任务：`plans/3.md`。
- 上一整合点：`0abaf6c777239d909e598b55be60bcb03846dace`（记录见 `docs/upstream-0abaf6c7.md`）。
- 本轮目标：本地 `references/openidea` HEAD `276a91973cbdf8cb75a7266f9bb53354043e72a9`，共 11 个提交、42 个变更文件。
- `references/openidea` 只用于读取源码与历史；未修改参考树。
- 每个文件按“上游旧版 / 本地当前 / 上游新版”三方合并：19 个本地未改直接取上游、2 个新增、20 个本地已分化（13 个干净合并、7 个冲突逐一处理）、1 个删除。合并前的本地文件备份在 `plans/progress/upstream-276a9197/backup/`。
- 服务仍由 Rust 实现：单文件 javac 编译与 Maven 增量跳过（`ide-build` 的 `compile/single.rs`、`compile/up_to_date.rs`、指纹记录）、SSH Java 启动同步项目外 classpath（`ide-remote`）、语言服务器 JDK 探测缓存（`ide-sdk`）均为 Rust，新命令 `build_compile_file` 经 Tauri 暴露。

## 整合内容

| 领域   | 上游 PR / 提交                         | 本地结果                                                                                                                                                                                                                                                                                                                                                              |
| ------ | -------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 构建   | #2476、#2646                           | Build › Compile File：用 javac 只编译当前 Java 文件，不构建其模块；菜单触发的 Maven 构建在输入未变时按指纹记录跳过。                                                                                                                                                                                                                                                  |
| 远程   | #2641、#2669                           | SSH 上启动 Java 时把项目根之外的 classpath 条目同步到远端 `.remote-libs/` 下并改写参数。                                                                                                                                                                                                                                                                              |
| Java   | #2679                                  | 成功运行过的语言服务器 JDK，在可执行文件大小、修改时间、权限不变时不再重复探测；失败的探测仍 10 秒后重试。                                                                                                                                                                                                                                                            |
| 编辑器 | #2680、#2674                           | “被实现 / 被覆盖” gutter 标记改为一次子类型遍历求出整个类型的方法；字形高于行高时选区不再涂到上下行（`1lh` 封顶，旧 Safari 退回纯色），编辑器、Notebook 单元格与对比/合并视图一致。                                                                                                                                                                                   |
| 终端   | #2606                                  | Find 栏使用编辑器的搜索配色；当前匹配位于选区之上；Find 栏已打开时 ⌘F 用新选区填充查询。                                                                                                                                                                                                                                                                              |
| 启动   | cb3c0baf                               | 30 秒启动超时只在窗口可见时计时，隐藏时暂停、恢复后继续。                                                                                                                                                                                                                                                                                                             |
| Agents | 9474af4d、18b286e7、71072dbe、4a0efbae | 推理与工具调用（含运行中的调用）折叠为同一个运行块，摘要显示当前调用；工作行（Working / Starting / Retrying 与计时）移到对话末尾；选中文本不再弹出 Quote 按钮（保留右键菜单）；滚动到上方时发送消息回到末尾；进行中的标签扫光（shimmer），对话中只保留一个 spinner；推理按回复节奏流式显示、只在字素边界截断、最高 60 Hz；读者展开过的运行块/回合在重挂载后保持展开。 |

## 适配说明

- 品牌：上游新增的 `--openidea-selected-bg` 变量、`.cm-openidea-selected` 选择器、`openidea:boot-*` 事件、e2e 中的 `.cm-openidea-selectionLayer`、`.openidea-terminal-selection-match`、`OPENIDEA_TERMINAL_SHOTS`，以及 `ide-remote/target.rs` 注释中的 `.openidea*` 均改为 ThoughtWorks 对应名称。`ide-sdk` 测试中的 `ai/openidea/...` 为 Java 包路径（ABI），保持不变。
- Agents 会话（`SessionEditor.tsx`）：本地使用 DishUI 的 `Thinking`、`ToolChips`、`LoadingState`，上游改的是自绘 `<details>` / `Spinner`。按本地组件手工移植：
  - 推理：保留 DishUI `Thinking`，接入上游的 `useRevealedText` 流式节奏；标题在进行中为扫光的 “Thinking”，完成后为首行预览（`thoughtPreview`）。
  - 工具：保留 `ToolChips`，运行中的工具标题加扫光；运行中的调用随上游并入运行块，不再单独显示。
  - 工作行：上游的 `WorkingRow` 放到对话流末尾，内部仍用 DishUI `LoadingState`（会话与子代理两种）。
  - 本地已无 `SelectionQuote.tsx` 之外的引用，随上游删除；`selectionIn` 移到 `selection.ts`。
- CSS：上游为自绘推理折叠新增的 `.thought summary` 等规则不适用于 DishUI `Thinking`，只取 `.thoughtPreview`（加 `display: block` 以便在 DishUI 标题内省略号截断）；`.shimmer`、`.processParts`、`.processCurrent`、`.processBody` 高度上限按上游合入。
- 测试：`sessionState.test.tsx` 的推理折叠用例改为按 DishUI `Thinking` 按钮名（首行预览）断言并验证可展开；运行中工具用例取上游新行为。`dishuiSession.test.tsx` 中已完成推理的按钮名由 “Thinking” 改为首行文本。
- 文案：en/zh 各新增 2 条（Compile File 及其说明），zh 冲突两侧保留；德语、俄语同步补齐这 2 条。
- 格式：合并后 `selectionMarks.ts`、`SessionEditor.tsx`、`terminal/session.ts` 按 `oxfmt` 重排。

## 未合入

无。本轮无版本发布提交。

## 验证

| 检查                                                                            | 结果                                                                                                                      |
| ------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------- |
| `cargo clippy --workspace --tests`                                              | 通过，无警告                                                                                                              |
| `pnpm gen:bindings`                                                             | 通过；新增 `buildCompileFile`                                                                                             |
| `cargo test -p ide-build -p ide-remote -p ide-host`                             | 55 个测试组 877 项通过                                                                                                    |
| `cargo test -p ide-sdk java -- --test-threads=1`                                | 36 项通过                                                                                                                 |
| `pnpm exec tsc --noEmit`                                                        | 通过                                                                                                                      |
| `vitest run`：agents、terminal、build、editor cm/navigation、vcs、boot、locales | 218 个文件 3,117 项通过；2 项失败：1 项为 DishUI 推理标题断言（已改），1 项超长行对比在整组运行时超时；两者单独重跑均通过 |
| `oxlint`（涉及目录） / `oxfmt`（本轮改动文件）                                  | 通过                                                                                                                      |

未运行：全量 vitest、Playwright e2e、原生 Tauri 多平台验收、真实 SSH 远程 Java 启动、真实 Maven 项目的单文件编译。
