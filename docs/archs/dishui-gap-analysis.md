# DishUI × OpenIDEA 前端改写：组件缺口与缺陷评审

> 评审对象：`references_can_update/dishui`（`package.json` 版本 0.0.138，React 19 + Tailwind 4 + daisyUI 5.7.50）
> 参照对象：`references/openidea/src/ui/**`、`src/workbench/**`（React 19 + Tauri 2，依赖 `@floating-ui/react-dom`、`@tanstack/react-virtual`、`react-resizable-panels`、`@xterm/xterm`、`@codemirror/merge`）
> 方法：逐行**静态阅读源码**（未在浏览器/Tauri 中运行）。标注"推断"的结论需要实测确认。
> 范围外：`pro/CodeEditor` 本身由其他同事负责，本文只列出编辑器**周边**缺口。

---

## 0. 结论速览

- DishUI 的定位是"企业级 Web 后台"（表单、表格、卡片、路由壳），**IDE 外壳（chrome）所需的四类基础设施基本都没有**：
  1. **浮层基础设施**：没有通用 Popover/Popup，没有统一的层栈（Escape 只关最上层、z-index 规范），也没有全局 ContextMenu；
  2. **大数据量组件**：`Tree`、`List`、`Select`、`FileExplorer`、`CommandSearch`、`DataTable` 都**没有虚拟化**；
  3. **IDE 键盘模型**：`Tree`/`List`/`FileExplorer` 的行既不能聚焦也不能用方向键操作；
  4. **IDE 布局**：没有底部面板、工具窗口侧边条（stripe）和分区，`Resizable` 只支持百分比，不能折叠、也不能持久化。
- 能直接用的只有原子控件（`Button`、`Checkbox`、`Switch`），以及几块可以作为扩展起点的组件：`Modal`（焦点作用域）、`ButtonMenu`（定位算法较完善）、`Resizable` 的 `useResize` 引擎、`ai/CommandSearch`、`PagePanel`（收起时保持挂载）。
- 共发现 **55 个缺陷/风险点**（高 14 / 中 23 / 低 18，见第 2 节）。最集中的问题在 `Tree`、`Input`、`Modal/focusScope`、`Resizable`、`Tooltip`。
- 建议在 DishUI 中新增一个 `dishui/ide` 子入口（与 `dishui/flow` 等并列），承载 P0 组件，避免拖重主入口。

对照表满足度统计（第 1 节，共 52 项）：**完全 3 / 部分 24 / 缺失 24 / 不适用 1**。

---

## 1. OpenIDEA 组件 → DishUI 对照表

### 1.1 UI 原语（`src/ui/**`）

| OpenIDEA 组件 | DishUI 对应 | 满足度 | 缺口说明 |
| --- | --- | --- | --- |
| `Popup`（floating-ui，flip/shift/size，锚点可以是 Element / Ref / VirtualElement / `{x,y}`，窗口失活关闭，可选 Tab 陷阱，焦点恢复） | 无。`ButtonMenu`、`Select` 内部各写了一套私有定位 | 缺失 | 没有通用锚定浮层，不支持虚拟锚点（光标位置、编辑器 caret 矩形）。`Select` 只用估算高度定位；`ButtonMenu` 的定位比较完善，但无法复用 |
| `popupState`（全局层栈：`isTop`、`containsFromHere`、`acquirePopup`、`onWindowDeactivate`） | `Modal/focusScope.ts`（只服务模态框） | 缺失 | 各浮层各自监听 Escape（`ButtonMenu`、`Select`、`ArticleContextMenu`、`Modal` 分别实现），没有"只关最上层"的语义；z-index 从 1 到 10000 分散写死（见 2.4） |
| `Menu` / `MenuList`（separator / header / action / submenu / checked / danger / shortcut，悬停延迟打开子菜单，首字母跳转） | `ButtonMenu` | 部分 | 只支持扁平 `items`，没有分隔符、分组标题、子菜单、快捷键列、多选 checked、danger、首字母跳转；只能锚定在自身的 Button 上 |
| `ContextMenuHost` / `showContextMenu(e, items)` 全局单例 | `pro/ArticleContextMenu`（以及 RichTextEditor、Flow 内部的私有 ContextMenu） | 缺失 | `ArticleContextMenu` 绑定"文章选区"语义，id 为 `copy`/`stats` 以外的项在没有选中文本时一律禁用（`index.tsx:164`）；没有键盘导航和 menu role，不能通用 |
| `Dialog` / `DialogButtons`（平台按钮顺序、Enter 触发默认按钮且排除 IME、可拖动标题栏、`position:"top"` 弹出式、失活关闭） | `Modal` | 部分 | 焦点陷阱和恢复做得好；缺少按钮角色/平台排序、Enter 默认按钮、可拖动、顶部弹出式、`footerStart`、帮助按钮；关闭按钮文案写死为 `"Close"` |
| `messages.ask/confirm`（Promise 化，栈式渲染） | `ConfirmDialog` | 部分 | 只覆盖"破坏性确认"一种场景；没有 Promise API，也没有命令式 Host |
| `inputDialogs.promptInput/chooseItem` | 无 | 缺失 | 可以用 `Modal` + `Input` 组合，但 `FileExplorer` 自身在用 `window.prompt`（见 2.2） |
| `Tooltip` / `TooltipHost`（属性驱动，单 Host 委托，600ms 延迟 + 400ms 预热，滚动/按键时隐藏，可显示快捷键） | `Tooltip` | 部分 | 纯 CSS 的 daisyUI tooltip：需要包一层 span，没有 Portal，会被 `overflow:hidden` 裁剪，不会 flip，不能显示快捷键，读屏器读不到（见 H-10） |
| `List`（`@tanstack/react-virtual`，section 行，`listNavigate` 支持外部输入框驱动，hoverSelects，多选） | `List`（`List.Row/Header/ColWrap/ColGrow`） | 缺失 | 只是 daisyUI `list` 的展示性封装：没有虚拟化、键盘导航、选择模型、`role=listbox/option`；行最小高度 40px（IDE 需要 22–24px） |
| `Tree`（扁平化 + 虚拟化，懒加载，多选/Shift 扩选，IDEA 键盘模型，速搜，`TreeHandle.reveal/selectOccurrence`） | `Tree` | 部分 | 只适合几十个节点的导航菜单。全量递归渲染，折叠的子树仍挂在 DOM 上，没有键盘、多选、懒加载、受控展开，也没有右键菜单回调（见 2.1） |
| `Tabs`（可关闭、中键关闭、Delete、滚轮、溢出下拉、拖拽重排/跨栏、竖排、modified/tint/italic/trailing、`TabStripRegistry`） | `Tabs`（受控页签条）/ `Tab`（含 Pane） | 部分 | 只有切换和 roving focus。缺少关闭、中键、双击、右键、溢出、拖拽、modified 标记；`Tab` 只渲染激活的 Pane，其他 Pane 会卸载 |
| `TabStripRegistry`（容器内用 ⌘W 关闭选中标签） | 无 | 缺失 | — |
| `Splitter`（react-resizable-panels：1px 发丝线 + 宽命中区） | `Resizable`（`Panel/Handle` + `useResize`） | 部分 | 只支持百分比约束，不支持 px 最小值、collapsible、持久化（autoSaveId）和命令式 API；面板数量变化会直接 throw（见 H-4） |
| `Button`（primary/secondary/ghost，normal/small） | `Button` | 完全 | 需要注意默认 `variant='primary'`，IDE 里大多数按钮应为 secondary/ghost；`states` 模式会写死中文调试 title（L-12） |
| `IconButton`（`action` 绑定，tooltip + 快捷键，`aria-pressed`，`aria-keyshortcuts`，tone） | `Button square variant="ghost"` | 部分 | 没有 tooltip/快捷键，`active` 只加 `btn-active` 类、不输出 `aria-pressed` |
| `BarButton`（状态栏/标题栏文字按钮） | 无 | 缺失 | — |
| `Input`（转发全部原生属性，`invalid`、`mono`、`bare`） | `Input` | 部分 | Props 用 `Pick` 只放行少数属性，不支持 `onKeyDown/onFocus/onBlur/autoFocus/ref`；DOM 结构会随 props 切换导致 input 重挂载（见 H-1、H-2） |
| `SearchField`（Match Case/Words/Regex 切换、历史、多行、计数 trailing） | 无（`ai/CommandSearch` 的输入框不可复用） | 缺失 | — |
| `Select`（基于 Popup + List，type-ahead，ghost 变体，`renderValue`） | `Select` | 部分 | 有键盘和 combobox 语义；缺少 type-ahead、ghost 变体、自定义 trigger、图标/detail 列、虚拟化；有几个样式 bug（见 M-12、M-13） |
| `Checkbox`（三态） | `Checkbox` | 完全 | 支持 `indeterminate` |
| `Toggle`（`role=switch`） | `Switch` | 完全 | — |
| `ProgressBar`（2px，确定/不确定） | 无组件（daisyUI 自带 `progress` 类） | 缺失 | — |
| `Spinner` | 无组件（各处内联 `loading loading-spinner`） | 缺失 | — |
| `Badge`（tone + dot） | `Badge` | 部分 | 没有 dot 模式；渲染成 `div`，不能放在行内文本里 |
| `EmptyState`（IDEA 风格灰字） | `EmptyState` | 部分 | 默认是虚线卡片 + 图标的 Web 风格，需要 `className` 覆盖 |
| `Toast`（level 图标、actions、meta、hover 暂停） | `Notification` | 部分 | 没有 actions、meta、hover 回调；每条通知自带 toast 容器，多条会重叠（M-9） |
| `HighlightedText`（按匹配下标高亮） | 无（`CommandSearch` 内部有一个只高亮第一处子串的私有函数） | 缺失 | — |
| `Kbd`（binding → `⇧⌘O` 格式化） | 无（构建产物 `dist/dishui.css` 中也没有 `.kbd`） | 缺失 | — |
| `SourcePreview`（行号 + 高亮范围，按窗口加载） | `ai/CodeView`（Prism 只读） | 部分 | 没有"高亮范围 + 定位到行"的能力 |
| `icons.tsx`（expui 547 + 自绘 188，名称契约，light/dark，`@20x20`，SVG id 唯一化） | `Icon`（尺寸/颜色容器） | 部分 | 没有图标注册表和按名称取图，没有暗色变体与尺寸变体；默认 `fill: transparent` 会让实心图标消失（M-20） |
| `pointerDrag`（绕开 Tauri 原生拖放与 HTML5 DnD 的冲突） | 无 | 缺失 | Tabs/ToolWindow 拖拽的前提 |
| `ansi.ts`（跨 chunk SGR 解析） | 无 | 缺失 | Run/Build 控制台需要 |
| `match.ts`（fuzzyMatch：连续 > 词首/驼峰 > 子序列） | 无（`CommandSearch` 只做 `includes`） | 缺失 | — |
| `selectableText`（chrome 不可选 + 内容区可选，附带 Copy 菜单） | 无 | 缺失 | — |
| `lazy.tsx` | — | 不适用 | 属于应用层能力 |

### 1.2 工作台部件（`src/workbench/**`）与编辑器周边

| OpenIDEA 组件 | DishUI 对应 | 满足度 | 缺口说明 |
| --- | --- | --- | --- |
| `TitleBar` / `MainToolbar`（`data-tauri-drag-region`、macOS 红绿灯内缩、Windows 自绘、widget 左右排序） | `layouts/headbar/Headbar`（left/middle/right navbar）、`PageHeader` | 部分 | 只是三段式 navbar：没有拖拽区，不感知平台，middle 在 `lg` 以下隐藏 |
| `WindowControls`、`MainMenu`（Windows ☰ 菜单栏） | 无 | 缺失 | 需要 Menubar（多级菜单 + 助记键） |
| `MainToolbarDialog`（可排序的自定义工具栏） | 无 | 缺失 | 需要可排序列表（依赖 DnD） |
| `StatusBar`（左右 priority 排序，右键切换可见性，`TaskStatus` 进度） | `Page.Footer`（left/center/right） | 部分 | 只是容器，没有 widget 与紧凑 22px 样式；`PagePanel` 的 autoHide 对状态栏没有意义 |
| `ToolWindowLayout`（CSS Grid 左/右/底 + split 区，GapHandle 拖拽时只改 CSS 变量，拖过半折叠，最大化） | `LayoutSuite` / `Page`（Header/Left/Main/Right/Footer） | 缺失 | 没有底部面板和分区；宽度小于 768px 时会变成移动端纵向堆叠（M-17）；`left/right` 强依赖 TanStack Router（H-8） |
| `ToolWindowStripe`（按钮 + badge + 拖到其他侧 + "…"） | `layouts/Sidebar` 的 rail 模式 | 缺失 | rail 是路由菜单，不能承载工具窗口 |
| `ToolWindowView` header（标题下拉、headerContent 标签、actions、⋮ 菜单） | `PageHeader compact` / `Section` | 部分 | 只有布局，没有约定的 actions/菜单结构 |
| `EditorArea` / `EmptyEditor`（快捷键提示） | `EmptyState` | 部分 | 缺 `Kbd` |
| `Notifications`（Balloons ≤3、粘性、"Don't show again"、通知工具窗口、未读 badge） | `Notification` + `List` | 部分 | 没有 store/队列/计时/动作，也没有 Host |
| `TaskStatus`（后台任务进度 + 取消） | 无 | 缺失 | 依赖 ProgressBar + Popover |
| `OverlayHost` / `ErrorBoundary` + `Slot` | 无 | 缺失 | DishUI 没有提供 ErrorBoundary |
| 浮动工具窗口 | `FloatWindow` | 部分 | 可拖动/缩放；没有 Portal、Esc、dialog 语义、最小化/停靠；拖动时每帧 setState（M-19） |
| Search Everywhere / Find Action | `ai/CommandSearch` | 部分 | 结构合适（combobox + 分组 listbox + kbd）；缺虚拟化、模糊匹配、分类标签页、异步分段、弹出模式和 onClose |
| Project View | `Tree` / `pro/FileExplorer` | 部分 | `FileExplorer` 是 Web 文件管理器（面包屑 + 平铺列表/网格），不是项目树 |
| `DiffEditor` / `MergeEditor`（`@codemirror/merge`） | 无（`ai/DiffTable` 是表格行级 diff） | 缺失 | 见 3.3 |
| Terminal（xterm 6 + fit/search，分屏，会话挂在组件外的 host 元素上） | 无 | 缺失 | 见 3.3 |
| Database 结果网格 | `pro/DataTable`（TanStack Table） | 部分 | 没有虚拟化（源码中没有任何 virtual 相关代码），不适合万行结果集 |

---

## 2. 重点组件深度核查：缺陷清单

> 路径相对 `references_can_update/dishui/src/components/`（另注明的除外）。行号以当前源码为准。

### 2.1 高严重度

| # | 文件:行号 | 问题 | 影响 | 建议修复 |
| --- | --- | --- | --- | --- |
| H-1 | `Input/index.tsx:186`（及 239、276 三套分支） | DOM 结构取决于 `label \|\| leftSection \|\| rightSection \|\| type==='password'`：裸 `<input>` 和 `<label><input/></label>` 是两套结构 | 典型用法 `rightSection={q ? <Clear/> : null}` 中，用户输入第一个字符时 input 被**卸载再挂载**，焦点和光标丢失 | 始终渲染同一个包裹结构（`label.input > input`），用 CSS 隐藏空的 section |
| H-2 | `Input/index.tsx:4` | `InputProps` 用 `Pick` 只放行 `id/name/readOnly/aria-*`；不支持 `onKeyDown/onFocus/onBlur/autoFocus/spellCheck/autoComplete/maxLength/defaultValue`，也不转发 `ref` | 无法用它做搜索框（↑↓/Enter 驱动列表）、行内重命名、聚焦请求；在 TS 下直接报错 | 改为 `Omit<InputHTMLAttributes,'size'\|'onChange'>` 并透传；React 19 下接收 `ref` 作为 prop 并挂到 `<input>` |
| H-3 | `Tree/Tree.tsx:446` + `:461` | 展开容器用 `overflow:hidden` + `max-height:5000px` 做动画 | 子孙内容总高度超过 5000px 时会被**截断**（单层约 160 行，按每行约 32px 计算），大目录下半部分看不到也点不到 | 去掉 max-height 动画，改用 `grid-template-rows: 0fr→1fr` 或直接不做动画；IDE 场景应换成虚拟树 |
| H-4 | `Resizable/index.tsx:81-83`、`:88`、`:99` | 子元素必须严格是 Panel/Handle 交替，否则 throw；受控 `sizes` 的长度与面板数不一致时也 throw；非受控模式下面板数变化会把尺寸重置为均分 | IDE 里显示/隐藏工具窗口（`{open && <Panel/>}`）会让**整棵 React 树崩溃**（受控），或丢失用户拖好的尺寸（非受控） | 用 Panel 的 `id/order` 做键来记忆尺寸，面板增减时按比例重新分配，不要 throw；提供 `collapsible/collapsed` 来代替条件渲染 |
| H-5 | `Modal/focusScope.ts:41-52` | `isolate()` 把 `document.body` 下所有不在白名单里的子节点设为 `inert` + `aria-hidden`。白名单只有 overlay、panel，以及通过 aria-controls 关联的 menu 和展开中的 listbox | 模态框打开期间，所有外部 Portal 都会变得**不可交互**：通知气泡、全局 ContextMenuHost、TooltipHost、第三方浮层（CodeMirror tooltip、xterm 等）。例如在设置对话框的树上右键，弹出的菜单点不了 | 提供 `data-dishui-layer` 白名单或层栈 API：比当前模态更晚打开的层自动放行；只对"打开前就存在"的节点设置 inert（`scope.existing` 已经有这个集合，可以直接复用） |
| H-6 | `Modal/focusScope.ts:100-101` | `MutationObserver(isolate)` 以 `childList + subtree:true` 监听整个 body | 模态框内外**任何** DOM 变化（编辑器输入、终端输出、虚拟列表滚动）都会触发全量 isolate（先恢复再锁定所有 body 子节点）；提交对话框里嵌 Diff 编辑器时，每次按键都有额外开销 | 去掉 `subtree`，只观察 body 的直接子节点（childList），aria 属性变化由 ButtonMenu/Select 主动通知；或用 rAF 合并 |
| H-7 | `Tree/Tree.tsx:351-357`、`:452-457`、`:249-384` | 折叠节点的子树**照样渲染**（只靠 `max-height:0; opacity:0` 隐藏）；每次 state 变化都会重建 `renderTreeNode` 并递归整棵树；没有虚拟化 | 万级节点的项目树会产生数万个 DOM 节点，展开一次就全量重渲染；被隐藏的折叠按钮仍能被 Tab 聚焦（没有 `inert/hidden`），键盘用户会在不可见的元素间跳转 | 短期：折叠时不渲染 children，或加 `inert`。长期：新增 `VirtualTree`（扁平化 + 虚拟化，见 3.1） |
| H-8 | `../layouts/Sidebar.tsx:3`、`:129-130`；`LayoutSuite/index.tsx:125` | `LayoutSuite` 的 `left/right` 内部一定会渲染 `Sidebar`，而 `Sidebar` 调用 `useRouterState/useNavigate` | OpenIDEA 没有用 TanStack Router。一旦使用 `AdminSuite/MailSuite/WikiSuite` 的侧栏，就会因为缺少 RouterProvider 而报错（推断：会抛错或无法读取 router store） | 把导航注入抽象成 `onNavigate/currentPath` props，Router 依赖改为可选适配层（例如 `SidebarRouterAdapter`） |
| H-9 | `Tree/Tree.tsx:256-281` | 节点内容是带 `onClick` 的 `div`，没有 `tabIndex`、`role=tree/treeitem/group`，也没有 `aria-level/aria-expanded/aria-selected`；只有折叠按钮可聚焦 | 完全不能用键盘操作，读屏器也读不出树结构；无法实现 IDEA 的 ←→ 折叠、Enter 打开 | 采用 roving tabindex 或 `aria-activedescendant` 的 treeitem 模型（参考 OpenIDEA `Tree.tsx`） |
| H-10 | `Tooltip/index.tsx:60-70` | 纯 CSS 实现：外包 `span.tooltip`（`inline-block; position:relative`），没有 Portal，提示用 `::before{content:attr(data-tip)}` 渲染 | ① 被工具窗口头部、标签条等 `overflow:hidden/auto` 容器**裁剪**；② 不会 flip/shift，窗口边缘处溢出视口；③ 读屏器读不到（没有 `role=tooltip`/`aria-describedby`），注释里"可访问性良好"并不成立；④ 包裹层会改变 flex 子项的布局；⑤ 无法配置延迟 | 新增 `TooltipHost`（属性驱动、单例 Portal + floating-ui，见 3.1），现有 `Tooltip` 保留为装饰用途 |
| H-11 | `pro/ArticleContextMenu/index.tsx:164` | 没有选中文本时，id 不是 `copy`/`stats` 的菜单项一律禁用（魔法 id） | 通用右键菜单（文件树、标签页、状态栏）里的项**全部变灰** | 移除硬编码，改为每项提供 `enabled?: (ctx) => boolean`；通用 ContextMenu 另行实现 |
| H-12 | `pro/ArticleContextMenu/index.tsx:154-195` | 没有 `role=menu/menuitem`，打开后焦点不进入菜单，没有方向键，也没有 Portal | 菜单只能用鼠标；放在 transform/contain 祖先中时，`fixed` 定位会偏移 | 基于新的 `Menu` + `Popover` 重写（见 3.1） |
| H-13 | `pro/FileExplorer/ListView.tsx:136-141`、`GridView.tsx:50-55` | 行/格子是带 onClick 的 div，不可聚焦，没有选中态、`role=grid/row`，也没有右键回调 | 文件列表无法用键盘操作，无法多选，也接不上右键菜单 | 改用 `VirtualList` + 选择模型；暴露 `onContextMenu(entry, e)` |
| H-14 | `List/index.tsx:24-31`、`:57-72` | `List.Row` 是普通 `<li onClick>`：不能聚焦，没有 `role=option`，`selected` 只改背景，没有虚拟化 | 不能作为 IDE 列表（Search Everywhere、Problems、通知列表等）的基础 | 保留为展示组件；新增 `VirtualList`（见 3.1） |

### 2.2 中严重度

| # | 文件:行号 | 问题 | 影响 | 建议修复 |
| --- | --- | --- | --- | --- |
| M-1 | `Tree/Tree.tsx:475`、`:490`、`:568` | 使用 daisyUI 4 变量：`var(--fallback-bc, oklch(var(--bc)/0.2))`、`oklch(var(--b2))` | daisyUI 5 中这些变量不存在，声明无效：**节点 hover 背景没有了**，`showLine` 的连接线和圆点不显示（亮色、暗色主题都受影响） | 改为 `color-mix(in oklch, var(--color-base-content) 20%, transparent)` 和 `var(--color-base-200)`（或 `--dishui-surface-muted`） |
| M-2 | 同类变量残留（非 CodeEditor） | `pro/ArticleControl/ArticleControl.css:20-21, 47-49, 53, 104`（`--fallback-p/--p/--b2/--bc`）、`pro/Gantt/Gantt.tsx:501`（`--bc`）、`pro/Flow/panels/ContextMenu.tsx:52` 与 `pro/Flow/Flow.tsx:1022`（`--er`） | 颜色或阴影失效：danger 菜单项不变红、进度文字没有颜色 | 统一替换为 `--color-*`；建议在 CI 中加 `grep -E "var\(--(bc\|b[123]\|p\|er)\)\|--fallback-"` 检查 |
| M-3 | `Tree/Tree.tsx:141-149` | `defaultExpandedIds` 每次变化都会**并入**展开集合，"默认值"实际上变成了粘性值；没有受控的 `expandedIds` | 父组件只要传入新数组（内联数组或重新计算），用户刚折叠的节点就会被重新展开；外部也无法"定位到文件并展开祖先" | 拆成 `expanded/defaultExpanded/onExpandedChange` 三件套，与 OpenIDEA `useControllableSet` 一致 |
| M-4 | `Tree/Tree.tsx:186-205` | 搜索过滤后不会自动展开命中节点的祖先 | 命中项藏在折叠的父节点里，用户看到的是"有结果但看不见" | 搜索时把命中路径上的祖先临时加入展开集合 |
| M-5 | `Tree/Tree.tsx:251` | 是否可展开只看 `children.length>0`，没有 `isLeaf/hasChildren/loadChildren` | 不能懒加载。`FileExplorer/Breadcrumb.tsx:55` 只能塞一个 id 为 `_dummy`、文案为 `"Loading..."` 的假子节点来绕过 | 增加 `isExpandable(node)` 与 `loadChildren(node)`，展开时显示 loading 行 |
| M-6 | `Tree/Tree.tsx:85-87`、`:11`、`:253` + `../../styles/themeStyles.ts:11-78, 85` | 激活态样式按 `[data-theme="xxx"]` 为 13 个内置主题逐一生成；不支持多选，也没有右键回调 | OpenIDEA 自定义的 `data-theme` 值（以及没有 data-theme 的根节点）下，激活节点**没有高亮**；`border-left:4px` 加上 padding 补偿还会引起布局抖动 | 激活态改用 `--dishui-accent-subtle-*` token，不再枚举主题；增加 `selected` 集合与 `onContextMenu` |
| M-7 | `Tree/Tree.tsx:438-570` | 每个 Tree 实例都内联一份约 130 行的全局 `<style>`（`Sidebar.tsx` 也一样） | 多个实例时样式重复，选择器是全局的，会互相污染；还会和 Tailwind 的层级顺序竞争 | 移到 `Tree.css` 静态导入 |
| M-8 | `Tab/index.tsx:114-117` | 使用 daisyUI 4 类名 `tabs-boxed`、`tabs-lifted`。`components.css:397` 为 `tabs-boxed` 补了样式，但 `tabs-lifted`（v5 中改名为 `tabs-lift`）在 `dist/dishui.css` 中不存在 | `variant="lifted"` 显示成普通平铺标签 | 映射为 `tabs-lift` / `tabs-box` |
| M-9 | `Notification/index.tsx:63-64`、`:40` | 每条 `Notification` 都自带一个 `toast` 固定定位容器；所有级别都是 `role="alert"`；没有计时、动作和 Host | 多条通知**叠在同一位置**；info 级别也会被读屏器强制播报；与 `Modal` 同为 `z-50`，且会被 H-5 设为 inert | 拆成 `Toast`（单条）和 `ToastHost/notify()`（队列）；info 和 success 用 `role=status` |
| M-10 | `Tab/index.tsx:145-146` | 只渲染激活 Pane 的 children | 切换后其他标签内容被卸载，状态丢失（终端会话、编辑器滚动位置、表单输入）。IDE 工具窗口要求"隐藏但保持挂载" | 增加 `keepMounted`：非激活的 Pane 加 `hidden` 或 `inert` |
| M-11 | `Tabs/index.tsx:108-115`、`:117-144` | daisyUI `.tabs` 默认 `flex-wrap:wrap`；没有溢出滚动或溢出菜单，也没有关闭、中键、拖拽 | 打开二三十个文件时，标签会**折成多行**并挤压编辑器；不能用作编辑器标签 | 新增 `EditorTabs`（见 3.1）；现有 Tabs 至少加上 `flex-nowrap overflow-x-auto` 选项 |
| M-12 | `Select/index.tsx:322-326` | 模板字符串里写了 `// Enable horizontal scroll …`、`// Keep tooltip for overflow` 这样的"注释"，它们其实是字符串内容 | 这些单词会变成 className：`tooltip` 类被**无条件加上**（`position:relative` 和 `::after` 箭头始终存在），还多出 `Enable/horizontal/scroll,` 等垃圾类名 | 删除字符串内的注释，改用 `cn()` |
| M-13 | `Select/index.tsx:121-134` | 弹出层定位用估算高度 `min(n,8)*36+8`，但实际高度上限是 `max-h-60`（240px）；没有水平方向的夹取；用的是 `innerHeight` 而不是 `visualViewport` | 向上弹出时与触发器之间出现空隙或重叠；靠近窗口右侧时会溢出 | 打开后测量真实尺寸，或直接复用 `ButtonMenu` 的定位逻辑，最好统一改用 Popover |
| M-14 | `FileExplorer/FileExplorer.tsx:82-97` | 切换目录时 `adapter.list` 没有请求序号或 AbortController | 快速连续进入目录时，慢请求的结果会覆盖新目录的内容（竞态） | 用请求序号，或在 effect 清理时 abort |
| M-15 | `FileExplorer/FileExplorer.tsx:151`、`:138-146` | 重命名使用 `window.prompt`；删除时**不做任何确认** | Tauri WebView（尤其是 macOS WKWebView）中 prompt 可能不可用或表现不一致（推断，需实测）；删除不确认违反 `DESIGN.md` 的破坏性操作规则 | 行内重命名（Input）；删除走 `ConfirmDialog` |
| M-16 | `FileExplorer/Breadcrumb.tsx:160` vs `FileExplorer.tsx:192` | 面包屑下拉是 `absolute` + `z-[9999]`，但根容器设置了 `overflow-hidden` | 下拉树超出 Explorer 边界的部分**被裁剪**，z-index 也无法突破 | 用 Popover 的 Portal |
| M-17 | `Page/index.tsx:92`；`Page/resize.tsx:65, 75, 94` | Body 使用 `flex-col md:flex-row`；窗口宽度小于 768px 时禁用调宽 | 桌面 IDE 窗口一旦窄于 768px（分屏、小屏笔记本），整个布局就切换成移动端纵向堆叠 | 增加 `responsive={false}`，或通过容器查询让 IDE 场景固定横排 |
| M-18 | `FileExplorer/Breadcrumb.tsx:178-189` | 路径按 `/` 切分，并假设根为 `/` | Windows 下 `C:\a\b` 无法正确分段（Tauri 是跨平台应用） | 由 adapter 提供 `split/join` 或 `segments(path)` |
| M-19 | `FloatWindow/index.tsx:73-83`、`:108-132` | 拖动和缩放时每次 pointermove 都 `setPos/setSize` | 每帧重渲染整个 children（例如嵌入的编辑器或终端），拖动卡顿 | 拖动过程中直接写 `transform`/style，结束时再提交 state |
| M-20 | `Icon/index.tsx:52`、`:42`、`:49` | 内层规则 `[&>svg]:fill-(--icon-fill)` 的默认值是 `transparent`，会覆盖 svg 元素自身的 `fill` 属性；同时 `aria-hidden` 写死，却允许 `onClick` | 把 svg 根上带 `fill="currentColor"` 的实心图标（如 heroicons solid）传进来时会**变透明**；可点击的图标不可聚焦、没有名称 | 默认值改为 `inherit` 或不设置；可点击场景交给 IconButton，`Icon` 移除 `onClick` 或补全 role/label |
| M-21 | `ButtonMenu/index.tsx:7-13`、`:167-186` | 菜单项只有 `id/label/icon/disabled/onSelect`，并且只能挂在自带的 Button 上 | 无法表达 IDE 菜单（分隔符、子菜单、快捷键、checked），也不能当右键菜单用 | 抽出 `MenuList` 与定位逻辑，ButtonMenu 改成它的一个薄封装 |
| M-22 | `FloatWindow/index.tsx:159-163` | 没有 Portal、`role="dialog"`、`aria-labelledby`，也不处理 Esc | 放在有 transform 的祖先里时定位错乱；键盘用户关不掉 | 补全以上能力 |
| M-23 | 跨组件 | z-index 散落写死：Tree 1/2、PagePanel 10、Input 提示 10、Page.Float 30、Modal/Notification/FloatWindow/ArticleContextMenu 50、Sidebar tooltip 1000、ButtonMenu 1100、Breadcrumb 9999、Select 10000 | 层叠顺序取决于"谁的数字大"和 DOM 顺序：Select 下拉会盖过模态框里的二级弹层，Toast 会被 Modal 遮罩盖住 | 定义 z-index token（`--dishui-z-dropdown/popover/modal/toast/tooltip`），由层栈按打开顺序分配 |

### 2.3 低严重度

| # | 文件:行号 | 问题 | 建议 |
| --- | --- | --- | --- |
| L-1 | `Tree/Tree.tsx:258` + `:362-363` | 使用 `renderNode` 时返回的元素丢失 `key`，React 会给出警告，复用也可能错乱 | 在外层套一个带 key 的 Fragment |
| L-2 | `Tree/Tree.tsx:406`、`pro/FileExplorer/CreateDialog.tsx:61`、`ConfirmDialog/index.tsx:95` | daisyUI 4 的 `input-bordered` 在 v5 中是空操作 | 删除 |
| L-3 | `Notification/index.tsx:24` | `alert-neutral` 在 daisyUI 5 中不存在 | 删除，改用 token |
| L-4 | `Select/index.tsx:371`、`SidebarToggleButton/index.tsx:109` | Tailwind v3 的 `ring-opacity-50`、`bg-opacity-*` 在 v4 中无效（产物里没有对应规则） | 改为 `ring-primary/50`、`bg-primary/30` |
| L-5 | `Select/index.tsx:452-453` | 高亮 `bg-base-300` 和选中 `bg-base-200` 两个类同时生效，最终效果取决于 CSS 顺序 | 用 `cn` 只保留一个 |
| L-6 | `Tree/Tree.tsx:123`、`:387` | 默认 `maxHeight='600px'`，外加卡片样式（border/rounded/p-2） | IDE 需要 `height:100%` 并去掉外框；提供 `bare` |
| L-7 | `Resizable/useResize.ts:37` | pointerdown 时 `el.focus()` | 拖动分隔条会把焦点从编辑器移走（IDEA 不会）；提供 `focusOnDrag` 开关 |
| L-8 | `ButtonMenu/index.tsx:113` | effect 依赖 `items`，内联数组每次父组件渲染都会重建 ResizeObserver 和所有祖先的 MutationObserver | 依赖改为 `items.length`，或用 ref 保存 |
| L-9 | `Modal/index.tsx:73-74` | 在 render 阶段写 ref（`trigger.current`、`wasOpen.current`） | 在并发渲染下，被丢弃的 render 也会改写 ref（推断，风险低）；改到 `useLayoutEffect` 前用 `useState` 惰性快照 |
| L-10 | `FloatWindow/index.tsx:56` | `width` 传字符串（如 `"50%"`）时被忽略，退回 360 | 支持 CSS 长度 |
| L-11 | `FloatWindow/index.tsx:66-71` | 只有 `[data-float-close]` 被排除在拖拽之外，标题栏里的其他控件也会触发拖拽并捕获指针 | 排除所有可交互元素（`button,input,select,a,[data-no-drag]`） |
| L-12 | `Button/index.tsx:140` | `states` 模式写死中文调试 title：`当前状态: … (点击次数: …)` | 删除 |
| L-13 | `pro/FileExplorer/FileExplorer.tsx:121-135` | 单击和双击文件都会调用 `onFileSelect`，双击时打开两次；单击文件夹后立刻导航，双击的第二下会落到新目录里 | 区分 select 与 activate |
| L-14 | `pro/FileExplorer/Breadcrumb.tsx:23`、`:29` | 使用调色板颜色 `text-blue-500`、`text-gray-500`，违反 token 规则，暗色主题下对比度不佳 | 改用语义 token |
| L-15 | `pro/Resizable/Resizable.tsx`（整个文件） | **没有被任何入口导出**，与 `components/Resizable` 同名但 API 不同；只在挂载时测量一次（`:98-104`，没有 ResizeObserver），窗口变化后尺寸不再更新；`:131-135` 双侧都被夹取时总宽度不守恒；`:155` 尺寸为 0 时当作未设置；没有键盘和 ARIA | 删除，或合并到 `components/Resizable` |
| L-16 | `src/lite.ts:45` vs `LayoutSuite/DashboardSuite.tsx:69` | `dishui/lite` 导出的 `LayoutSuite` 只有 `{DashboardSuite}`，而主入口的 `LayoutSuite` 包含全部 6 个套件 | 同名不同形状，切换入口时会编译失败；建议 lite 入口不导出 `LayoutSuite` |
| L-17 | `Input/index.tsx:115` | `isValid` 为 `null`（尚未输入）时 `!isValid` 为真，鼠标悬停就弹出校验提示 | 改为 `isValid === false` |
| L-18 | `Tab/index.tsx:76-84` | `useMemo([children])` 依赖每次都会变化的 children，等于没有缓存 | 去掉 memo |

### 2.4 横切问题汇总

| 主题 | 现状 | 涉及位置 |
| --- | --- | --- |
| 虚拟化 | 全库没有任何虚拟列表实现 | Tree、List、Select、FileExplorer、CommandSearch、DataTable |
| 受控/非受控一致性 | Tree 展开状态只有非受控（且粘性），选中只有受控；Tabs 只有受控；Select 的 `open` 不可受控；FloatWindow 的位置不可受控；Input 只有 `value`、没有 `defaultValue`；Resizable、ButtonMenu、CommandSearch、Checkbox 的两种模式都完整 | 建议统一用 `hooks/useControllableState.ts`（已有，但这些组件没有使用） |
| 事件监听泄漏 | 未发现真正的泄漏（ButtonMenu、Select、ArticleContextMenu、useResize 都会清理） | 只有重复订阅的性能问题（L-8、`FileExplorer/Breadcrumb.tsx:140` 传给 `useClickOutside` 的是内联回调） |
| StrictMode | OpenIDEA 的 `main.tsx:44` 开启了 StrictMode。`Modal` 的焦点作用域在开发模式下会经历"挂载→卸载→挂载"，焦点先回到 trigger 再回到面板（有闪动，但不会出错）；`FileExplorer` 会重复请求，叠加 M-14 的竞态；`ConfirmDialog` 的 `mounted` ref 处理正确 | — |
| Portal 与溢出 | 有 Portal：Modal、ButtonMenu、Select。没有 Portal：Tooltip、ArticleContextMenu、FloatWindow、Breadcrumb 下拉、Input 校验提示 | 见 H-10、H-12、M-16、M-22 |
| 焦点管理 | Modal、ButtonMenu 做得好；Tree、List、FileExplorer、ArticleContextMenu、FloatWindow 都没有焦点管理 | — |
| 暗色主题 | 已确认问题：Tree hover 和连接线失效（M-1）、激活态依赖主题名单（M-6）、Breadcrumb 使用调色板颜色（L-14）。`ButtonMenu` 会把 `data-theme` 复制到 Portal 上，处理正确 | — |
| i18n 硬编码 | 没有 i18n Provider。只有部分组件提供 labels/props；以下文案写死：`Modal:132 "Close"`、`Select:65/481 "Select..."/"No options available"`、`Input:147/207 "Show/Hide password"`、`Tree:288/333 "Collapse/Expand"`、`Resizable/index.tsx:66 "Resize panels"`、`Page/resize.tsx:102`、`ConfirmDialog:80 "Object:"`、`FileExplorer:287 "Filtered from"`、`ListView:172 "Folder"`、`Breadcrumb:55/111/112`、`ArticleContextMenu:192 "暂无可用操作"`（中英混杂）、`ai/CommandSearch:198/203/252/255`、`Button:140`（中文） | 建议提供 `DishUIProvider locale` 加组件级 `labels`，与 OpenIDEA 的 `tx()` 对接 |
| 浏览器兼容 | `Input/Input.css` 使用 `@scope`（WebKit 17.4+ / Chromium 118+）。Linux 上 Tauri 使用的 WebKitGTK 版本较旧时规则会失效（推断，需在目标发行版上实测） | — |

---

## 3. 为支持 IDE 需要在 DishUI 新增/改造的组件

### 3.1 依赖关系（自底向上）

```mermaid
flowchart TD
  Z[层栈 LayerStack 与 z-index token] --> P[Popover 锚定浮层]
  P --> MN[Menu 与 ContextMenuHost]
  P --> TT[TooltipHost]
  P --> SL[Select v2]
  P --> CP[CommandPalette]
  P --> TS[TaskStatus 弹层]
  KB[Kbd 与快捷键格式化] --> MN
  KB --> TT
  KB --> CP
  FZ[fuzzyMatch 与 HighlightedText] --> VT
  FZ --> CP
  VL[VirtualList] --> VT[VirtualTree]
  VL --> SL
  VL --> CP
  VL --> NC[NotificationCenter]
  VL --> CV[ConsoleView]
  AN[AnsiText] --> CV
  DD[PointerDrag 管理器] --> ET[EditorTabs]
  DD --> TW[ToolWindowLayout]
  SP[SplitPane v2] --> TW
  SP --> ED[EditorSplits]
  ET --> ED
  IB[IconButton 与 BarButton] --> SB[StatusBar]
  IB --> TB[TitleBar]
  IB --> TW
  PB[ProgressBar 与 Spinner] --> TS
  TS --> SB
  ED --> DF[DiffEditor 与 MergeEditor]
  TW --> TM[TerminalPane]
```

### 3.2 组件清单与 API 草案

> 优先级定义：**P0** = 不做就无法搭出 IDE 外壳；**P1** = 核心功能（搜索、通知、终端、Diff）需要；**P2** = 打磨或可以暂时由应用层自建。
> "扩展基础"指 DishUI 中可以直接改造或复用的现有代码。

#### P0-1 `LayerStack` / `OverlayProvider` + z-index token

- 扩展基础：`Modal/focusScope.ts`（栈结构、inert 隔离、焦点恢复已经有了）。
- 要点：所有浮层统一注册；Escape 只由最上层处理；"在本层或其上层内部点击"不算外部点击；提供窗口失活回调（Tauri 窗口 blur）；发布 `isPopupOpen()` 供全局快捷键让路；隔离时自动放行比模态框晚打开的层（修复 H-5）。

```ts
export function openLayer(el: () => HTMLElement | null, opts?: { modal?: boolean }): LayerHandle;
export interface LayerHandle { isTop(): boolean; containsFromHere(t: Node): boolean; release(): void; zIndex: number }
export function acquireKeyboard(): () => void;              // 速搜等没有 DOM 的占用者
export function onWindowDeactivate(fn: () => void): () => void;
export function useIsPopupOpen(): boolean;
// CSS: --dishui-z-dropdown / --dishui-z-popover / --dishui-z-modal / --dishui-z-toast / --dishui-z-tooltip
```

#### P0-2 `Popover`（锚定浮层）

- 扩展基础：`ButtonMenu` 的定位函数（viewport 夹取、RTL、继承 data-theme）。建议直接引入 `@floating-ui/react-dom`。
- 用途：Menu、Select、补全/文档弹层（锚定 caret 矩形）、TaskStatus、面包屑下拉、Search Everywhere。

```ts
type PopoverAnchor = Element | React.RefObject<Element | null> | { getBoundingClientRect(): DOMRect } | { x: number; y: number } | null;
interface PopoverProps {
  open: boolean;
  onClose: (reason: 'escape' | 'outside' | 'deactivate' | 'action') => void;
  anchor: PopoverAnchor;
  placement?: Placement;            // 'bottom-start' 默认
  offset?: number;
  matchWidth?: boolean;
  maxHeight?: 'available' | number;
  trapFocus?: boolean;
  autoFocus?: boolean | 'first' | 'none';   // 支持 [data-autofocus]
  restoreFocus?: boolean;
  closeOnOutsideClick?: boolean;
  closeOnDeactivate?: boolean;      // Tauri 窗口失焦时关闭（IDEA 行为）
  role?: 'dialog' | 'menu' | 'listbox' | 'presentation';
  unstyled?: boolean;
  className?: string; children: React.ReactNode;
}
```

#### P0-3 `Menu` / `MenuList` / `ContextMenuHost` / `showContextMenu`

- 扩展基础：`ButtonMenu` 的键盘与焦点逻辑；`ButtonMenu` 之后改为 `Menu` 的薄封装。替代 `ArticleContextMenu`。

```ts
type MenuItem =
  | { kind: 'separator' }
  | { kind: 'header'; label: string }
  | { kind?: 'item'; id: string; label: string; icon?: React.ReactNode | string;
      shortcut?: string;            // 已格式化，或交给 <Kbd binding>
      checked?: boolean; danger?: boolean; disabled?: boolean | string;   // string = 禁用原因（tooltip）
      submenu?: MenuItem[] | (() => Promise<MenuItem[]>);
      onSelect?: () => void };
interface MenuProps { open: boolean; onClose(): void; anchor: PopoverAnchor; items: MenuItem[]; placement?: Placement; 'aria-label'?: string }
export function showContextMenu(at: MouseEvent | { x: number; y: number }, items: MenuItem[]): void;
export function hideContextMenu(): void;
export function ContextMenuHost(): JSX.Element | null;   // 应用根部只挂一次
```

- 要求：悬停 120ms 打开子菜单，→/← 进出子菜单，首字母跳转，连续分隔符自动合并，`menuitemcheckbox` 语义，在视口边缘翻转。

#### P0-4 `VirtualList`

- 扩展基础：无（现有 `List` 保留为展示组件）。建议依赖 `@tanstack/react-virtual`。

```ts
interface VirtualListProps<T> {
  items: readonly T[];
  getKey(item: T, i: number): string;
  renderItem(item: T, s: { active: boolean; selected: boolean; index: number }): React.ReactNode;
  rowHeight?: number | ((item: T) => number);   // 默认 24
  isSection?(item: T): boolean; renderSection?(item: T): React.ReactNode;
  activeIndex?: number; defaultActiveIndex?: number; onActiveChange?(i: number): void;
  selection?: ReadonlySet<string>; onSelectionChange?(s: Set<string>): void; multiSelect?: boolean;
  onActivate?(item: T, i: number, e: React.KeyboardEvent | React.MouseEvent): void;
  onContextMenu?(item: T, i: number, e: React.MouseEvent): void;
  focusable?: boolean;            // false 时由外部输入框通过 listNavigate 驱动
  hoverSelects?: boolean; overscan?: number; empty?: React.ReactNode;
  handleRef?: React.Ref<{ scrollToIndex(i: number): void; focus(): void }>;
  'aria-label'?: string;
}
export function listNavigate(key: string, o: { count: number; active: number; isSection?(i: number): boolean; pageSize?: number; wrap?: boolean }): number | null;
```

#### P0-5 `VirtualTree`

- 扩展基础：`Tree` 的视觉 token 和 props 命名（`renderLabel`、`indent`、`togglePosition`）；内核按 OpenIDEA 的"扁平化 + VirtualList"重写。现有 `Tree` 先做 H-3、H-7、M-1 的修复，作为小型导航树继续保留。

```ts
interface VirtualTreeProps<T> {
  roots: readonly T[];
  getKey(n: T): string; getLabel(n: T): string;
  getChildren(n: T): readonly T[] | undefined;  // undefined 表示未加载
  isExpandable(n: T): boolean;
  loadChildren?(n: T): void | Promise<void>;
  expanded?: ReadonlySet<string>; defaultExpanded?: Iterable<string>;
  onExpandedChange?(s: Set<string>, node: T, open: boolean): void;
  selected?: ReadonlySet<string>; defaultSelected?: Iterable<string>;
  onSelectionChange?(s: Set<string>, lead: T | null): void; multiSelect?: boolean;
  onActivate?(n: T, e: React.KeyboardEvent | React.MouseEvent): void;   // Enter / F4 / 双击
  onContextMenu?(n: T | null, sel: Set<string>, e: React.MouseEvent): void;
  renderNode?(n: T, s: { depth: number; expanded: boolean; selected: boolean; lead: boolean; matches: number[] | null }): React.ReactNode;
  getIcon?(n: T, expanded: boolean): React.ReactNode; getDetail?(n: T): string | undefined; getColor?(n: T): string | undefined;
  speedSearch?: boolean | { mode: 'highlight' | 'filter'; match?: typeof fuzzyMatch };
  rowHeight?: number; indent?: number; empty?: React.ReactNode;
  handleRef?: React.Ref<{ focus(): void; reveal(key: string): void; leadKey(): string | null; moveSelection(d: 1 | -1): void }>;
  dnd?: { type: string; payload(keys: string[]): string; onDrop(payload: string, target: T, pos: 'before' | 'inside' | 'after'): void };
}
```

#### P0-6 `EditorTabs`

- 扩展基础：`Tabs` 的 roving focus 与 `tabNavigation.ts`。依赖 P0-3（溢出菜单、右键菜单）和 P1 `PointerDrag`。

```ts
interface EditorTabItem { id: string; label: React.ReactNode; text?: string; icon?: React.ReactNode;
  closable?: boolean; modified?: boolean; pinned?: boolean; preview?: boolean /* 斜体 */;
  color?: string; tint?: string; tooltip?: string; trailing?: React.ReactNode }
interface EditorTabsProps {
  items: EditorTabItem[]; activeId: string | null; onSelect(id: string): void;
  onClose?(id: string): void; onCloseOthers?(id: string): void;     // Alt+点击关闭按钮
  onDoubleClick?(id: string): void; onContextMenu?(id: string, e: React.MouseEvent): void;
  variant?: 'editor' | 'compact'; orientation?: 'horizontal' | 'vertical';
  layout?: 'scroll' | 'squeeze' | 'wrap'; closePosition?: 'right' | 'left';
  overflowMenu?: boolean;                  // 溢出时显示 ▾，列出全部标签
  dnd?: { type: string; payload(id: string): string; onDrop(payload: string, index: number): void };
  trailing?: React.ReactNode; panelIdPrefix?: string; 'aria-label'?: string;
}
```

- 行为：中键、Delete/Backspace 关闭；滚轮横向滚动；激活标签自动滚入可见区域；`TabStripRegistry` 支持容器内 ⌘W。

#### P0-7 `SplitPane` v2（改造 `Resizable`）

- 扩展基础：`components/Resizable` 与 `useResize`（指针捕获、键盘、ARIA 已经做得不错）。

```ts
interface ResizablePanelProps { id: string; order?: number;
  minSize?: number | `${number}px`; maxSize?: number | `${number}px`;   // 支持 px
  defaultSize?: number | `${number}px`;
  collapsible?: boolean; collapsedSize?: number; collapsed?: boolean; onCollapsedChange?(c: boolean): void }
interface ResizableProps { orientation?: 'horizontal' | 'vertical';
  autoSaveId?: string; storage?: Pick<Storage, 'getItem' | 'setItem'>;
  onLayout?(sizes: Record<string, number>): void; handleRef?: React.Ref<{ resize(id: string, size: number): void; collapse(id: string): void; expand(id: string): void }> }
interface ResizableHandleProps { hairline?: boolean; hitSize?: number; focusOnDrag?: boolean }
```

- 必须修复：H-4（不能 throw，按 id 记忆尺寸）；拖过最小尺寸一半时自动折叠（IDEA 行为）；拖动期间只写 CSS 变量，松手时再提交（参考 OpenIDEA 的 GapHandle）。

#### P0-8 `ToolWindowLayout` + `ToolWindowStripe` + `ToolWindowHeader`

- 扩展基础：`PagePanel`（`open=false` 时保持挂载并 inert，正好对应"隐藏但保留状态"）、`Page/resize.tsx`、`useResize`。DishUI 应只提供**视图层**，状态（slot、placement、持久化）由应用自己的 store 管理。

```ts
type Slot = 'left' | 'left-split' | 'right' | 'right-split' | 'bottom' | 'bottom-split';
interface ToolWindowLayoutProps {
  editor: React.ReactNode;
  windows: Array<{ id: string; title: string; icon: React.ReactNode; slot: Slot; render(): React.ReactNode;
                   badge?: number | string | null; headerActions?: React.ReactNode; headerContent?: React.ReactNode }>;
  visible: Partial<Record<Slot, string>>;             // 每个 slot 当前显示的窗口
  sizes: { left: number; right: number; bottom: number }; splits?: Partial<Record<'left' | 'right' | 'bottom', number>>;
  maximized?: string | null; widescreen?: boolean;
  onToggle(id: string): void; onSizeCommit(side: 'left' | 'right' | 'bottom', px: number): void;
  onSplitCommit?(side: 'left' | 'right' | 'bottom', ratio: number): void;
  onMove?(id: string, slot: Slot, before?: string): void;     // stripe 之间拖动
  stripes?: { showNames?: boolean; width?: number };
  keepMounted?: boolean;                                      // 默认 true
}
```

#### P0-9 `TooltipHost`（属性驱动）

- 扩展基础：无（现有 `Tooltip` 保留为装饰用途）。

```ts
export function TooltipHost(props?: { delay?: number /*600*/; warmMs?: number /*400*/; placement?: Placement }): JSX.Element | null;
export function tooltipAttrs(text?: string, shortcut?: string): Record<string, string>;  // data-tooltip / data-tooltip-shortcut
```

- 要求：单例 Portal，在 pointerdown、keydown、scroll、wheel、blur 时隐藏；输出 `role=tooltip`，并给锚点加 `aria-describedby`。

#### P0-10 `IconButton` + `BarButton`

- 扩展基础：`Button`。

```ts
interface IconButtonProps extends Omit<ButtonHTMLAttributes<HTMLButtonElement>, 'title'> {
  icon: React.ReactNode | string; label: string;      // 必填：既是 aria-label 也是 tooltip
  shortcut?: string; pressed?: boolean; tone?: 'default' | 'danger' | 'accent';
  size?: 'small' | 'normal' | 'large'; ref?: React.Ref<HTMLButtonElement>;
}
interface BarButtonProps extends ButtonHTMLAttributes<HTMLButtonElement> {
  variant?: 'status' | 'title'; tooltip?: string; shortcut?: string; mono?: boolean; emphasis?: boolean;
}
```

#### P0-11 `Input` v2 + `SearchField`

- 扩展基础：`Input`（先修复 H-1、H-2）。

```ts
interface InputProps extends Omit<InputHTMLAttributes<HTMLInputElement>, 'size'> {
  variant?: 'framed' | 'bare' | /* 现有 */ 'primary' | 'ghost' | ...; size?: 'xs' | 'sm' | 'md';
  invalid?: boolean; mono?: boolean; leftSection?: React.ReactNode; rightSection?: React.ReactNode;
  ref?: React.Ref<HTMLInputElement>;
}
interface SearchFieldProps extends Omit<InputProps, 'value' | 'onChange'> {
  value: string; onChange(v: string): void;
  toggles?: Array<{ id: string; icon: React.ReactNode; title: string; shortcut?: string; pressed: boolean; onToggle(p: boolean): void }>;
  trailing?: React.ReactNode;     // 例如 "3/17"
  clearable?: boolean; multiline?: boolean; onHistory?(): void; size?: 'normal' | 'large';
}
```

#### P0-12 `Kbd`

```ts
interface KbdProps { binding?: string /* 'Meta+Shift+O' */; platform?: 'mac' | 'other'; children?: React.ReactNode; className?: string }
export function formatBinding(binding: string, platform?: 'mac' | 'other'): string;  // mac: ⇧⌘O；其他: Ctrl+Shift+O
```

#### P0-13 `StatusBar`

- 扩展基础：`Page.Footer` 的三段布局。

```ts
interface StatusBarItem { id: string; align: 'left' | 'right'; priority: number; title?: string; render(): React.ReactNode }
interface StatusBarProps { items: StatusBarItem[]; hidden?: ReadonlySet<string>; onContextMenu?(e: React.MouseEvent): void; height?: number /* 22–24 */ }
```

#### P0-14 `Dialog` v2（改造 `Modal`）

- 扩展基础：`Modal` + `focusScope`（先修复 H-5、H-6）。

```ts
interface DialogButton { label: string; role?: 'default' | 'cancel' | 'extra'; onClick?(): void; disabled?: boolean; autoFocus?: boolean; title?: string }
interface DialogProps extends ModalProps {
  buttons?: readonly DialogButton[]; platform?: 'mac' | 'other';   // 按平台排序
  footerStart?: React.ReactNode; onHelp?(): void;
  position?: 'center' | 'top'; draggable?: boolean; dismissOnBackdrop?: boolean; closeOnDeactivate?: boolean;
  enterSubmits?: boolean;   // 排除 IME / textarea / listbox / tree
  labels?: { close?: string };
}
export function ask(opts: { title: string; body?: React.ReactNode; buttons: DialogButton[]; checkbox?: string; signal?: AbortSignal }): Promise<{ button: string; checked: boolean }>;
export function promptInput(opts: { title: string; label?: string; initial?: string; validate?(v: string): string | null }): Promise<string | null>;
export function DialogHost(): JSX.Element;
```

#### P1-1 `CommandPalette` / `SearchEverywhere`

- 扩展基础：`ai/CommandSearch`（combobox、分组、kbd、空状态都已具备），替换为 `VirtualList` + `fuzzyMatch`，再放进 `Dialog position="top"`。

```ts
interface CommandPaletteProps<T> {
  open: boolean; onClose(): void;
  tabs?: Array<{ id: string; label: string }>; activeTab?: string; onTabChange?(id: string): void;  // All / Classes / Files / Symbols / Actions
  query: string; onQueryChange(q: string): void;
  sections: Array<{ id: string; title: string; items: readonly T[]; loading?: boolean; more?: () => void }>;   // 支持流式追加
  getKey(item: T): string; renderItem(item: T, s: { active: boolean; matches?: number[] }): React.ReactNode;
  onSelect(item: T, e: { shift: boolean; alt: boolean }): void;
  placeholder?: string; footer?: React.ReactNode; filterToggle?: React.ReactNode;
}
```

#### P1-2 `ToastHost` / `NotificationCenter`

- 扩展基础：`Notification`（改为单条展示组件）。

```ts
export function notify(n: { level: 'info' | 'warning' | 'error' | 'success'; title: string; body?: React.ReactNode;
  actions?: Array<{ label: string; run(): void }>; sticky?: boolean; key?: string; group?: string; timeout?: number }): string;
export function dismiss(id: string): void;
export function ToastHost(props: { max?: number /*3*/; placement?: 'bottom-end' | 'top-end'; pauseOnHover?: boolean }): JSX.Element;
export function NotificationList(props: { items: NotificationRecord[]; onClear?(): void; onMarkRead?(): void }): JSX.Element;  // 基于 VirtualList
```

#### P1-3 `ProgressBar` / `Spinner`

```ts
interface ProgressBarProps { value?: number | null /* 0–1；null 表示不确定 */; size?: 'hairline' | 'sm'; 'aria-label'?: string; className?: string }
interface SpinnerProps { size?: number; label?: string; className?: string }
```

#### P1-4 `fuzzyMatch` + `HighlightedText`

```ts
export function fuzzyMatch(pattern: string, text: string): { score: number; indices: number[] } | null;
interface HighlightedTextProps { text: string; indices?: readonly number[]; tone?: 'strong' | 'mark'; className?: string }
```

#### P1-5 `PointerDrag`（拖放管理器）

- 背景：Tauri 开启原生文件拖入后，WebView 收不到内部 HTML5 的 dragover/drop，因此 Tabs、Stripe、Tree 的拖拽都要用指针事件实现。

```ts
export function startPointerDrag(e: React.PointerEvent, data: { type: string; payload: string }, opts?: { threshold?: number; ghost?: () => HTMLElement; requireAlt?: boolean }): void;
export function registerDropTarget(el: Element, t: { accepts(type: string): boolean; over(d, x, y): void; leave(): void; drop(d, x, y): void }): () => void;
```

#### P1-6 `TitleBar` + `WindowControls` + `Menubar`

- 扩展基础：`Headbar` 的三段布局。

```ts
interface TitleBarProps { platform: 'mac' | 'windows' | 'linux'; variant?: 'full' | 'minimal' | 'dialog' | 'bare';
  left?: React.ReactNode; center?: React.ReactNode; right?: React.ReactNode;
  macTrafficLightInset?: number /* 默认 78px */; dragRegion?: boolean /* 输出 data-tauri-drag-region */;
  onContextMenu?(e: React.MouseEvent): void }
interface WindowControlsProps { onMinimize?(): void; onToggleMaximize?(): void; onClose(): void; maximized?: boolean; closeOnly?: boolean }
interface MenubarProps { menus: Array<{ id: string; label: string /* 支持 &File 助记 */; items: MenuItem[] }> }
```

#### P1-7 `TaskStatus`

```ts
interface TaskStatusProps { tasks: Array<{ id: string; title: string; detail?: string; progress?: number | null; cancellable?: boolean | string /* string = 不可取消的原因 */ }>;
  onCancel?(id: string): void }   // 状态栏显示进度条，点击弹出 Popover 任务列表
```

#### P1-8 `Breadcrumbs`（编辑器/导航栏）

- 扩展基础：`pro/FileExplorer/Breadcrumb`（解决 M-16、M-18 后可抽出）。

```ts
interface BreadcrumbsProps { items: Array<{ id: string; label: string; icon?: React.ReactNode }>;
  onSelect(id: string): void; loadSiblings?(id: string): Promise<MenuItem[]>; /* 每段点击后弹出同级列表 */ overflow?: 'collapse-start' | 'scroll' }
```

#### P1-9 `Icon` 注册表

- 扩展基础：`Icon`（先修复 M-20）。

```ts
export function registerIcons(map: Record<string, { light: string; dark?: string; '20'?: string }>): void;
interface IconProps { name?: string; children?: React.ReactNode; size?: number; color?: string; theme?: 'auto' | 'light' | 'dark'; title?: string /* 有 title 则不 aria-hidden */ }
```

- 要求：渲染内联 SVG 时把 `fill/stroke="#6C707E"` 一类颜色改写为 `currentColor`；为每个实例生成唯一的 SVG id（OpenIDEA 记录的 WebKit 问题）；`size >= 18` 时选用 `@20x20` 变体。

#### P2

| 组件 | 说明 | 扩展基础 |
| --- | --- | --- |
| `AnsiText` / `ConsoleView` | 跨 chunk 的 SGR 解析，颜色走 `--ansi-*`；虚拟化日志视图、自动滚动、可点击链接 | `VirtualList` |
| `SourcePreview` | 行号 + 高亮范围 + 定位行，用于 TODO/Problems/Find in Files 预览 | `ai/CodeView` |
| `VirtualDataGrid` | 数据库结果集：行列双向虚拟化、单元格编辑、复制 | `pro/DataTable`（加行虚拟化） |
| `ErrorBoundary` / `Slot` | 贡献点崩溃隔离 | 新增 |
| `SortableList` | MainToolbar 自定义、设置项排序 | `PointerDrag` + `VirtualList` |
| `SelectableText` + 复制菜单 | chrome 不可选、内容区可选 | `ContextMenuHost` |
| `DishUIProvider`（locale / labels / platform） | 统一 i18n 硬编码问题，并向下传递平台信息 | 新增 |

### 3.3 IDE 编辑器周边（CodeEditor 本体之外）还缺什么

| 能力 | 建议组件 | 优先级 | 说明 |
| --- | --- | --- | --- |
| 双栏/统一 Diff | `DiffEditor` | P1 | 基于 `@codemirror/merge`（DishUI 已依赖 `@codemirror/*`，只需加 merge）。props 草案：`{ original: string; modified: string; language; mode: 'side-by-side' \| 'unified'; ignoreWhitespace?; collapseUnchanged?; onAcceptChunk?(i); onRevertChunk?(i); readOnly?: 'original' \| 'both' \| 'none'; toolbar?: ReactNode; onNavigate?(dir) }` |
| 三方合并 | `MergeEditor` | P1 | 左 / 结果 / 右三栏，按冲突块接受左侧/右侧/全部，冲突计数；需要同步滚动与连接线 |
| 终端容器 | `TerminalPane` | P1 | 只做容器：`{ session: { attach(host: HTMLElement): void; detach(): void; fit(): void; focus(): void }; onResize?(cols, rows) }`。xterm 实例必须挂在组件外部的 host 元素上（隐藏或重挂载时不丢会话），resize 节流 100ms，稳定 150ms 后再通知 PTY。xterm 作为可选 peer 依赖，放在子入口 `dishui/terminal` 中按需加载 |
| 终端分屏与标签 | `EditorTabs` + `SplitPane` v2 | P0（复用） | — |
| 编辑器分屏 | `EditorSplits` | P1 | 嵌套 SplitPane，每格一个 EditorTabs，支持拖动标签到边缘自动分屏（依赖 PointerDrag） |
| 查找/替换栏 | `SearchField` + `FindBar` | P0（复用） | 大小写/全词/正则切换、计数、历史、⇧⌘↵ 换行 |
| 光标处浮层 | `Popover` 支持 VirtualElement 锚点 | P0（复用） | 快速文档、参数提示、意图灯泡菜单、补全详情，锚定 caret 矩形 |
| 编辑器面包屑 | `Breadcrumbs` | P1 | — |
| 空编辑器提示 | `EmptyState` + `Kbd` | P0（复用） | — |
| 运行/构建控制台 | `ConsoleView` + `AnsiText` | P2 | — |

### 3.4 落地建议（顺序）

1. **先修 DishUI 现有缺陷**（成本低、收益大）：H-1、H-2、H-3、H-4、H-5、H-6、M-1、M-2、M-8、M-12、L-2 到 L-4，以及第 2.4 节的 z-index token。
2. **建立 `dishui/ide` 子入口**，引入 `@floating-ui/react-dom` 与 `@tanstack/react-virtual` 两个小依赖；先做 P0-1 到 P0-5（层栈、Popover、Menu、VirtualList、VirtualTree），其余组件都依赖它们。
3. 接着做 P0-6 到 P0-14，这样就能用 DishUI 搭出 OpenIDEA 外壳（TitleBar、ToolWindows、EditorTabs、StatusBar、Dialog）。
4. 最后做 P1：CommandPalette、Toast、TerminalPane、DiffEditor/MergeEditor。

> 按项目约定：上述 DishUI 修改需要在 `references_can_update/dishui` 中完成，由你手动发布后，再调整 `src/` 下的使用方。本次评审**没有修改任何 DishUI 文件**。
