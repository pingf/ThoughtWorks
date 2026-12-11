# src — ThoughtWorks 真实代码目录

| 路径 | 状态 | 说明 |
| --- | --- | --- |
| `packages/ide-api/` | ✅ 已就绪 | 框架无关的 TypeScript API 层：`commands.*`（与 OpenIDEA tauri-specta `bindings.ts` 同名同形）、`call` / `IpcError` / `onIdeEvent` / `nextRequestId` / `Channel`，可插拔传输（Tauri IPC、HTTP+WebSocket、内存）。后端契约见 `../docs/archs/ide-api-backend-adapter.md`。 |
| `ThoughtWorks/src/` | 已实现 | React + DishUI 应用，使用本应用生成的 `bindings.ts` 与 IPC 适配；保留命名主题、CodeEditor、Markdown 与 Model Gateway。 |
| `ThoughtWorks/src-tauri/` | 已实现 | Tauri 2 壳与 tauri-specta 命令绑定。 |
| `ThoughtWorks/crates/` | 已实现 | Rust workspace：`ide-core`、`ide-host`、CLI、MCP、Gateway 等。Gateway 使用 Salvo；远程 `thoughtworks-server` 使用 stdio JSON-RPC。架构文档中的通用 HTTP/WS 服务仍是规划，不等同于已实现 Gateway。 |

主应用开发/验证命令见 [`ThoughtWorks/README.md`](ThoughtWorks/README.md)，最近一次上游整合记录见 [`ThoughtWorks/docs/upstream-276a9197.md`](ThoughtWorks/docs/upstream-276a9197.md)。

## ide-api 常用命令

```sh
cd src/packages/ide-api
npm install
npm run typecheck    # tsc --noEmit
npm test             # node --test --experimental-strip-types
npm run commands:json  # 导出 COMMANDS 元数据，供后端契约测试
```
