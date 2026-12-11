# OpenIDEA → ThoughtWorks 整合：4779d845

## 基线与范围

- 任务：`plans/3.md`。
- 上一整合点：`dba85e87168d40ebf9a9cf1e6c1d3171c80219c2`。
- 本轮目标：本地 `references/openidea` HEAD `4779d845712e4d071ff14f28d66e66f2ffca2cf7`，共 13 个新提交。
- `references/openidea` 仅用于读取源码与历史；未修改参考树，未提交或重置现有工作区。
- 应用代码落在 `src/ThoughtWorks`；服务仍由 Rust 实现，Tauri 命令、Salvo Model Gateway 和 stdio 远程服务保持原有边界。

## 整合内容

| 上游 PR | 本地结果 |
| --- | --- |
| #2511 | Rust Agent 输出增加带 UTF-16 偏移的 `Append` 事件；前端接入增量追加、平滑显示、回合折叠、审批区、发送偏好与各 Agent 的新任务默认设置。 |
| #2458 | OMP 作为内置 ACP Agent，启动命令 `omp acp`；图标沿用本地 `src/ui/thoughtworks` 目录。 |
| #2534 | Agent 变更 diff 接入文件链，F7 可以继续到下一个变更文件。 |
| #2530、#2533 | MyBatis 注解 SQL 参数导航/补全，以及 `@ResultMap` 到 `@Results(id)` 或 XML result map 的导航与补全。插件升至 0.4.0，使用本地 SDK 重新生成 WASM 和源码指纹。 |
| #2540、#2466 | Maven jar 查找使用用户 `settings.xml` 中的本地仓库；Gradle jar 查找遵循设置中的 Gradle home。Lombok 共用 Maven 仓库解析。 |
| #2527 | Java 编译缓存识别长度和 mtime 均未变化的外部内容修改，在增量编译前更新时间戳，避免重启后继续使用旧产物。 |
| #2529 | 数据驱动标签接入翻译；按键合并七个文本目录，保留本地翻译和品牌适配，更新统一 Agents 设置入口提示。 |
| #2528、#2536、#2537、#2539 | 迁移 98 个英文页面、98 个中文页面与站点配置/图标，共 200 个新增文档路径；README 增加文档与贡献指南入口。 |

设置入口统一为 `Agents › Coding Agents / Chat / MCP Server / Model Gateway`。本地 Gateway 页面和功能保留。Agent 会话继续使用 DishUI 的 `Thinking`、`ToolChips`、`TaskRows`、`ApprovalCard` 和 `LoadingState`。

整合验证中修复了遗漏的 reasoning Markdown 导入、Model 选择器可访问名称及审批容器重复的 named region；审批只保留一个区域，原始 permission option id、键盘响应和焦点行为仍受测试覆盖。清除了旧设置路径的提示、obsolete BuiltinAgents 组件和失效的展示结构断言。

## DishUI 变更

`references_can_update/dishui/src/components/Markdown/mermaidHost.ts` 移植上游对重复 Mermaid pass 的修复：源码、主题、字体和交互选项不变时保留 SVG 与缩放/平移状态；新 pass 接管交互清理，旧 pass 取消不会卸载新 pass 的交互。库文档同步更新。

已构建本地 DishUI。**需要维护者手动发布新版，再将应用现有 `link:` 依赖切换到线上版本。** 本轮没有发布库，也没有修改依赖到尚未发布的版本；应用继续使用现有本地链接和原有 API。

## 文档适配边界

- 产品名称、构建目录、命令和源码链接改为本地 ThoughtWorks 约定；说明本地 DishUI 依赖造成的独立 checkout 发布限制。
- 前端文档采用 React + DishUI；Rust + Salvo Gateway 与 stdio 远程 IDE 服务分别说明。
- 保留 `openidea:plugin` ABI、SDK Cargo 包名和已签名上游插件身份；区分 host/development SDK API 1.5.0 与冻结的 1.4.0 快照。
- 上游性能数据、发布历史、路线图、插件市场及远程 OpenIDEA 0.1.39 下载回退明确归属于上游。
- 不宣称 ThoughtWorks 已有公共安装包、镜像、社区服务或已部署文档站。主题文档继续以 `docs/plugins/themes.md` 为准。

## 验证

| 检查 | 结果 |
| --- | --- |
| `pnpm gen:bindings` | 通过，重新生成 Append 与 Agent 设置类型，保留本地命令。 |
| Rust Agent 库测试 | 196 passed、5 ignored。 |
| Rust settings / fingerprint / Java cache | 分别 24 / 7 / 9 passed。 |
| Rust Maven linkage / Gradle home / Lombok | 分别 4 / 1 / 11 passed；Maven 默认仓库用例亦单独通过。 |
| `cargo test -p ide-host --test gateway` | 5 passed。 |
| MyBatis `cargo test --locked --manifest-path plugins/official/mybatis/Cargo.toml` | 14 passed。 |
| `plugins/build.sh official/mybatis` | 通过，生成本地 WASM（260,902 字节）和 `.sources` 指纹。 |
| 前端定向 Vitest | 71 个文件、846 个用例分批通过；首轮 831 passed / 15 failed，修复后重跑 4 个失败文件及最终 1 个失败文件，全部通过。 |
| Chrome E2E | 31 个场景分批通过：首轮实际运行 24 passed / 7 failed，修复后 7/7 通过。覆盖审批亮暗主题与 760/1400px、会话滚动/折叠、Markdown/Mermaid 和设置面板。 |
| `pnpm typecheck` / `pnpm lint` | 通过；最终修复后的 typecheck 与 Agent/E2E 定向 lint 再次通过。 |
| `pnpm build` | 通过，包括 Safari 16 启动 API 与产物语法检查。 |
| DishUI build / Markdown host 浏览器测试 | 通过 / 15 passed。 |
| 文档 | 196 个导航目标、605 条站内链接/片段检查通过；196 个 MDX 页面通过 `@mdx-js/mdx` 语法编译。 |
| 手动浏览器检查 | 实际打开统一 Agents 设置树与 Chat 页面并截图，检查 Coding Agents、Chat、MCP Server、Model Gateway 入口。 |

浏览器命令使用 `E2E_CHROME='/Applications/Google Chrome.app/Contents/MacOS/Google Chrome'`、2 workers、0 retries。首次未指定浏览器的执行因 Playwright 自带 Chromium 未安装而未能启动；改用系统 Chrome 后才计入上述结果。一次更早的前端检查遇到合并过程中的图标文件截断，文件已从原始内容恢复，最终验证通过。

未运行全量 Rust workspace 测试、全量 E2E 或原生 Tauri 多平台验收；未部署 Mintlify 站点。构建仍提示大 chunk，Rust debug 链接提示 unwind section 大于 16 MB，jsdom 提示未实现 canvas；这些提示未导致上述最终检查失败。
