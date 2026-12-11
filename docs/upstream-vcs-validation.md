# Upstream VCS 收尾验证

## 范围

本轮仅修改 `src/ThoughtWorks/src/features/vcs/**`、`src/ThoughtWorks/e2e/dishui.spec.ts` 和本文档。未恢复已经移除的 `plans/progress/upstream-047cac20` 或任何备份；未修改 DishUI 库、其他 feature、共享 UI、bindings、依赖或 Playwright 配置，未提交。

保留工作区已有整合内容；Git diff 相对于仓库 HEAD 包含此前整合，不代表全部由本轮产生。

## 三项 E2E 失败的根因

读取原有 `test-results` 中三份 `error-context.md`，并解析对应 `trace.zip` 的 DOM snapshot 后确认：

| 用例 | 证据与根因 | 本轮处理 |
| --- | --- | --- |
| merge editor panes are DishUI CodeEditors | 三个 HostedEditor/CodeEditor 均已挂载，初始内容断言已通过。trace 中实际状态为 `1 change left, 1 conflict`，不是旧的 `1 conflict left`。逐变更 Accept/Ignore 已位于左右侧 gutter；底部 Accept Theirs 是接受整份文件并保存的独立功能。 | 按当前上游交互，在 Their version 的 gutter 使用带主修饰键的 Accept，断言 `All changes processed`、结果包含 hers 且不含 old/mine；再执行 Revert Conflict Resolution，断言恢复冲突计数和 base 内容。不改变 MergeEditor 产品逻辑。 |
| the Git log is a DishUI CommitLog driven by the IDE log store | CommitLog 已渲染 5 行。trace 中实际图形为 `renderGraph` 注入的 `svg[aria-label="Commit graph"]`，路径带 `stroke="var(--accent)"` / `var(--syn-annotation)`；旧测试等待内置 `.dishui-commit-log-graph path`，并读取不存在的 inline style。 | 验证 5 个自定义 graph、主线及分支的精确语义颜色属性，保留 store 选择、键盘父提交导航、右键菜单等断言。保留自定义 graph 的上游交互功能及 DishUI CommitLog。 |
| project tree context menu is a DishUI menu… | 原失败为实际 28px 对旧 `--h-list-row` 的 24px。只读检查库 `Menu/style.css`：普通 `.dishui-menu` 的 `--dishui-menu-row` 明确为 28px，`data-dense` 为 24px；当前 host 未将菜单密度绑定通用列表行高。应用仍将 overlay border 映射到 IDE token。 | 验证当前普通菜单 token 精确为 28px、实际行高与该 token 一致，保留 popup border、键盘子菜单、Escape/layer stack 和焦点断言。不改库或产品样式来迎合旧测试。 |

**库契约通知：**菜单普通/密集行高采用 DishUI 自己的 28px/24px 契约，不再假定与 IDE 通用列表行高相同。本轮无需新增库能力，也未修改或发布库。

## VCS lint 与最新回调语义

### `GitLog.tsx`

- 将 `visible.current = commits` 从 render 移到依赖 commits 的 `useLayoutEffect`。
- 稳定 graph handler 代理保持不变；每次提交后的 layout effect 发布最新 `rowEvents` 闭包。事件读取最新已提交的 projection，而不会读取中止渲染的状态；未用空依赖固定旧闭包，也未以忽略 lint 的方式绕过。
- 错误空列表 early return 放在所有 hooks 之后，避免加载失败/恢复时改变 hook 顺序。
- 新增 `gitLogDishui.test.tsx` 回归：挂载后替换 commit projection，验证 Shift 范围选择使用新 commits；开启线性折叠后通过稳定 graph callback 展开新 fragment，验证最新状态及选择不被污染。

### `gitMenuDialogs.tsx`

本轮可复现的 effect 告警为 PullDialog 的 repo，以及 RemotesDialog/WorktreesPanel 的 reload 依赖（当前源中没有字面量 `fetch.reload`）：

- PullDialog 补齐 repo 依赖。
- RemotesDialog 的 reload 使用 `useCallback([repo])`，effect 依赖 reload。
- WorktreesPanel 的 reload 使用 `useCallback([repos])`，effect 依赖 reload；保留请求序号及 last-reload-wins 行为。

## 验证

最多两次 E2E 执行，均使用系统 Google Chrome、2 workers、终端上限 180 秒。没有 skip、放宽超时或第三次尝试。

| 验证 | 结果 |
| --- | --- |
| 第一轮三项失败用例定向 E2E | **3 passed，13.1 秒** |
| 第二轮 boot + dishui 完整 E2E | **12 passed，23.7 秒** |
| VCS 定向 Vitest，2 workers，120 秒上限 | **6 文件、71 tests passed，13.82 秒** |
| `pnpm exec oxlint src/features/vcs` | **215 文件，0 errors / 0 warnings** |
| `pnpm exec tsc --noEmit --pretty false`，120 秒上限 | **通过，exit 0** |
| 本轮 4 个代码/测试文件 oxfmt check | **通过** |
| 授权 VCS 与 E2E 范围 `git diff --check` | **通过** |

Vitest 覆盖：`gitLogDishui`、`logUiFeatures`、`logGraphCorrectness`、`GitMergeDiff`、`mergeModel`、`worktreesPanel`。jsdom canvas 未实现提示仍存在，但上述测试通过。

### 命令

以下在 `src/ThoughtWorks` 执行。独立 output 避免覆盖原有失败 trace；没有恢复旧 progress 报告。

```sh
E2E_CHROME='/Applications/Google Chrome.app/Contents/MacOS/Google Chrome' pnpm exec playwright test e2e/dishui.spec.ts --workers=2 --grep 'merge editor panes|the Git log|project tree context menu' --output=test-results/vcs-focused-attempt-1

E2E_CHROME='/Applications/Google Chrome.app/Contents/MacOS/Google Chrome' pnpm exec playwright test e2e/boot.spec.ts e2e/dishui.spec.ts --workers=2 --output=test-results/vcs-final-validation

pnpm exec vitest run src/features/vcs/__tests__/gitLogDishui.test.tsx src/features/vcs/__tests__/logUiFeatures.test.tsx src/features/vcs/__tests__/logGraphCorrectness.test.tsx src/features/vcs/__tests__/GitMergeDiff.test.tsx src/features/vcs/__tests__/mergeModel.test.ts src/features/vcs/__tests__/worktreesPanel.test.tsx --maxWorkers=2

pnpm exec oxlint src/features/vcs
pnpm exec tsc --noEmit --pretty false
pnpm exec oxfmt --check src/features/vcs/GitLog.tsx src/features/vcs/gitMenuDialogs.tsx src/features/vcs/__tests__/gitLogDishui.test.tsx e2e/dishui.spec.ts
```

## 限制

以上为浏览器模式与定向单元/组件验证，不代表全部 E2E、全部 Vitest 或原生 Tauri/真实 Git 后端联调通过。没有修改原生端、网络后端或执行 Git 写操作。
