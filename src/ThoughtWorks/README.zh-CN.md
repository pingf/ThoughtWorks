<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="src-tauri/icons/source/thoughtworks-wordmark-dark.svg">
    <img src="src-tauri/icons/source/thoughtworks-wordmark.svg" alt="ThoughtWorks" height="56">
  </picture>
</p>

<p align="center">你熟悉的 IDE，用 Rust 重新打造。</p>
<p align="center"><a href="README.md">English</a> · 简体中文</p>

ThoughtWorks 基于 [OpenIDEA](https://github.com/l0ng-ai/openidea)，保留 IntelliJ IDEA 风格的快捷键、工具窗口和随处搜索。前端使用 React 与 DishUI，服务由 Rust 实现，桌面应用使用 Tauri 2。

编辑器、代码洞察、调试器、Git、终端、数据库客户端和 HTTP 客户端支持 60 多种语言。应用面向 macOS、Windows 和 Linux。

## 构建

本轮整合的上游版本为 `0590a255`，开发宿主插件 API 为 1.10。DishUI 当前链接到 `../../references_can_update/dishui`，需要保留工作区目录结构并先构建该库；由维护者手动发布 DishUI 后，再切换为注册表版本。

```sh
pnpm install
pnpm tauri dev
```

需要 Rust 1.96、Node 22、pnpm 和 [Tauri 系统依赖](https://v2.tauri.app/start/prerequisites/)。版本、插件兼容性快照与构建要求见[发布准备](docs/release-preparation.md)。

## 文档与插件

- [中文文档](docs/zh/index.mdx)与[英文文档](docs/en/index.mdx)。
- [整合记录](../../plans/progress/README.md)。
- [编写插件](docs/zh/plugins/quickstart.mdx)与[官方插件](plugins/official)：插件使用沙箱化 WebAssembly，主题、图标和语言可通过数据定义。
- [参与贡献](CONTRIBUTING.md)。

## 性能对比

英文 README 中的性能数据来自上游 OpenIDEA，并非此 DishUI 分支的测量结果。可用 [`perf/compare`](perf/compare) 在自己的机器和项目上进行测量。

## 许可证

[Apache 2.0](LICENSE)。第三方资源列在 [`THIRD_PARTY_LICENSES.md`](THIRD_PARTY_LICENSES.md) 中。

与 JetBrains 无关联。IntelliJ IDEA 是 JetBrains s.r.o. 的商标。
