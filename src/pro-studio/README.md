# ThoughtWorks Pro Studio

独立的 Tauri 2 + React + DishUI 桌面应用，用于：

- **ThoughtWorks 主应用打包发布**：复用 `scripts/release.ts` 与 `scripts/release-prepare.ts`，支持快速发布（`--fast` / ThinLTO）与完整发布、macOS `host / arm64 / x64 / universal` 架构、`.dmg / .app / all` 格式、版本号自动升级（`patch / minor / major / 自定义`）、构建后安全加固审计、自动更新产物（`.tar.gz + .sig`）、Apple 公证与装订、Git 提交打标、以及全量发行产物与 `.sha256` 汇总浏览。
- **构建与打包 ThoughtWorks Pro 插件**：支持编译 WASM + 原生 sidecar、签发 `.thoughtplugin` 与最小分发 `-dist.zip`、附带客户 `.twlic` 证书、实时构建日志流与任务取消。
- **签发与校验离线 Ed25519 证书（`.twlic`）**：与 `src/ThoughtWorks/scripts/license.ts` 及 `plugins/pro/browser-pro` 运行时 100% 字节级兼容，内置本地签发台账（`~/.thoughtworks/pro/issued-ledger.json`）与本机设备指纹读取。
- **双密钥安全库管理**：严格分离证书私钥（`~/.thoughtworks/pro/license-signing.key`，PKCS#8 PEM）与插件包发布私钥（`~/.thoughtworks/pro/package-signing.key`，32 字节原始种子 Base64），并提供 `license.pub` 一键同步与安全覆盖保护。

## 启动方式

在仓库根目录执行：

```bash
# 首次安装前端依赖（如尚未安装）
pnpm --dir src/pro-studio install

# 启动独立桌面应用（开发模式，端口 1425，可与 ThoughtWorks 主程序并行运行）
pnpm pro-studio:dev

# 打包独立的跨平台桌面安装包（.app / .dmg / 平台安装程序）
pnpm pro-studio:build
```

也可以在 `src/pro-studio/` 目录内直接独立启动：

```bash
cd src/pro-studio
pnpm tauri dev
pnpm tauri build
```
