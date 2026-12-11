# Browser Pro 教程

Browser Pro 在 ThoughtWorks 的主工作区（默认 **Center Top** 子标签页）提供浏览器实时画面。Agent 调用浏览器工具时会自动切换到 Browser Pro 标签页，你可以实时查看并在需要时接管浏览器。ThoughtWorks 插件安装使用 `.thoughtplugin`（同时也兼容分发包 `.zip`），激活使用 `.twlic`。

| 角色                      | 从这里开始                       | 交付物                                              |
| ------------------------- | -------------------------------- | --------------------------------------------------- |
| [使用者](#使用者)         | 安装插件，导入授权               | 需要设备绑定时，将设备指纹交给签发方                |
| [授权签发方](#授权签发方) | 配置授权公钥，签发并校验授权     | 将 `license.pub` 交给发行方，将 `.twlic` 交给使用者 |
| [插件发行方](#插件发行方) | 构建、签名并检查插件包           | 将对应目标的 `.thoughtplugin` 交给使用者            |
| [插件开发者](#插件开发者) | 构建并链接到当前工作区的调试 IDE | 本机调试插件                                        |

同一人承担签发与发行时，首次发行按「配置授权公钥 → 签发授权 → 签包 → 安装激活」执行。后续为新用户签发时，沿用发行包对应的授权密钥。

## 使用者

### 安装和激活

1. 准备支持 ThoughtWorks Plugin API 2.0 的 ThoughtWorks、适配运行平台的 `.thoughtplugin`（或 `-dist.zip`）和分配给你的 `.twlic` 文件。
2. 在 ThoughtWorks 打开 **设置 → 插件 → 齿轮菜单 → 从插件包文件安装…**，选择 `.thoughtplugin`（或 `-dist.zip`）。安装面板会展示完整的安装日志（包含包格式识别、平台架构校验、签名状态等）。核对包来源以及安装提示中的 `sidecar:agent` 权限，再确认安装。
3. 打开 **Center Top** 区域的 **Browser Pro** 标签页（或在侧边栏点击地球图标），点击 **导入授权** 并选择 `.twlic`，或粘贴文件内容，再点击 **激活**。
4. 首次使用默认会准备 Chrome。已有 Chrome 时，可在 Browser Pro 插件设置的 **Browser source** 中选择 `system`，也可以填写 Chrome 可执行文件的绝对路径。
5. 激活后，Browser Pro 会自动注册到 ThoughtWorks 内置 MCP 服务（可在 **设置 → Agents → IDE MCP Server / MCP Connections** 中查看），所有 Agent 均可挂载使用，并在涉及浏览器自动化任务时优先在内置面板中操控。

从源码本地打包后，请在文件选择器里进入 `src/ThoughtWorks/plugins/pro/browser-pro/dist/`，选择 `thoughtworks.browser-pro-<版本>-<目标三元组>.thoughtplugin`。源码目录里的 `plugin.toml` 引用了只在打包产物中组装的 sidecar 文件。

### 信任自建发行方

遇到 `unknown publisher "thoughtworks"` 时，向发行方获取可信的插件仓库索引。自己打包时，可按[生成本地发行索引](#生成本地发行索引)配置签包公钥。

在 **设置 → 插件 → 齿轮菜单 → 插件仓库…** 中填写索引的绝对路径，保存后重试安装。安装时仍需确认 `sidecar:agent` 权限。使用本地索引期间，市场会读取该本地文件。清空仓库地址可恢复默认索引。

### 提供设备指纹

签发方要求绑定设备时，在**实际运行 Browser Pro 的机器**上运行已交付或已安装的 `tw-browser-agent`。远程使用 ThoughtWorks 时，在运行 sidecar 的远程主机上获取指纹。在 macOS 或 Linux 上，可从可执行文件所在目录获取指纹。

```sh
./tw-browser-agent --device-fingerprint
```

Windows 上运行 `.\tw-browser-agent.exe --device-fingerprint`。把输出的 64 位小写十六进制指纹发给签发方。

## 授权签发方

本节命令在 `src/ThoughtWorks` 下执行，需要 Node 22.22.2 或更新的兼容版本及 pnpm。授权私钥保存在签发机器的 `~/.thoughtworks/pro/license-signing.key`，macOS 和 Linux 下权限为 `0600`。

### 首次配置公钥

从仓库根目录执行以下命令。首次运行会创建授权私钥，后续运行会输出同一把私钥对应的公钥。为既有发行包签发时，工作区里的 `license.pub` 应与该包使用的公钥一致。

```sh
cd src/ThoughtWorks

pub=$(pnpm --silent license:keygen) &&
  printf '%s\n' "$pub" > plugins/pro/browser-pro/license.pub
```

`license.pub` 应只有一行 43 字符的 base64url 公钥。把这个公钥文件交给发行方，授权私钥留在签发机器。

### 签发并校验

```sh
pnpm license:issue -- --licensee "Example Studio" --days 30 --out studio-30d.twlic
pnpm license:verify -- studio-30d.twlic
```

- `--licensee` 填客户或团队名称。
- `--days` 和 `--until` 二选一。`--until 2027-12-31` 的失效时间是 2028 年 1 月 1 日 00:00 UTC。
- 每张授权使用新的输出文件名。签发命令会保留已有文件。

绑定设备时，通过 `--device` 传入使用者提供的指纹。

```sh
pnpm license:issue -- --licensee "Example Studio" --until 2027-12-31 \
  --device "<使用者的 64 位指纹>" --out studio-device.twlic
pnpm license:verify -- studio-device.twlic
```

`license:verify` 检查签名、产品和有效期。使用者也可在目标机器上运行 `tw-browser-agent --check-license <授权文件>`，同时检查该机器上的设备绑定。校验通过后，将 `.twlic` 交给对应的使用者。

## 插件发行方

发行工作区应包含授权签发方提供的 `plugins/pro/browser-pro/license.pub`。打包会把同一公钥编译进 WASM 和 sidecar。发行方持有独立的包签名密钥，用于签名 `.oiplugin`。

### 准备构建环境

下列命令从仓库根目录开始，采用 macOS 或 Linux shell。构建需要 Node 22.22.2 或更新的兼容版本、pnpm、Rust，以及当前源码中的 `thoughtworks-plugin` CLI。

```sh
cd src/ThoughtWorks
pnpm install --frozen-lockfile
rustup target add wasm32-wasip2

cargo build --locked -p ide-host --bin thoughtworks-plugin
export THOUGHTWORKS_PLUGIN_CLI="$PWD/target/debug/thoughtworks-plugin"
```

如果设置了 `CARGO_TARGET_DIR`，将 `THOUGHTWORKS_PLUGIN_CLI` 指向实际 CLI 产物。Windows 上使用对应的 `thoughtworks-plugin.exe`。省略该变量时，打包脚本会通过 Cargo 构建并运行 CLI。

### 首次生成包签名密钥

```sh
mkdir -p ~/.thoughtworks/pro
(umask 077; "$THOUGHTWORKS_PLUGIN_CLI" keygen ~/.thoughtworks/pro/package-signing.key)
```

后续版本沿用同一把发行密钥。若已有密钥位于其他位置，将 `TW_PLUGIN_PUBLISHER_KEY` 设为该文件的路径。

`TW_PLUGIN_PUBLISHER_KEY` 指向 `thoughtworks-plugin keygen` 写到磁盘的私钥文件。命令打印的是公开的发行公钥。`license-signing.key` 和 `license.pub` 用于授权签发与激活。使用默认的包签名密钥时，可在当前终端清除旧路径。

```sh
unset TW_PLUGIN_PUBLISHER_KEY
```

### 签包并检查

```sh
pnpm plugin:pack browser-pro
```

该命令构建本机目标，并输出 `plugins/pro/browser-pro/dist/thoughtworks.browser-pro-<版本>-<目标三元组>.oiplugin`。以下命令检查 0.1.0 的 Apple Silicon 包。

```sh
"$THOUGHTWORKS_PLUGIN_CLI" check \
  plugins/pro/browser-pro/dist/thoughtworks.browser-pro-0.1.0-aarch64-apple-darwin.oiplugin
```

如需生成可直接发给使用者的**最小可用体积分发压缩包**（启用 Rust 体积优化 `opt-level="z"` + `lto=true` + `panic="abort"`，仅打包 `.oiplugin`、最小独立版 `marketplace-index.json` 以及可选的 `.twlic`，自动排除 `dist/cargo/`、`dist/dev/` 等无关目录）：

```sh
# 输出 plugins/pro/browser-pro/dist/thoughtworks.browser-pro-<版本>-<目标三元组>-dist.zip
pnpm plugin:pack:dist

# 同时附带签发好的授权文件（支持 --no-index / --out / --target / --all-targets）
pnpm plugin:pack:dist -- --license ./studio-30d.twlic
```

将通过检查的包交给对应平台的使用者。授权文件由签发方按使用者分别交付。

| 目标平台          | Rust 目标三元组            |
| ----------------- | -------------------------- |
| Apple Silicon Mac | `aarch64-apple-darwin`     |
| Intel Mac         | `x86_64-apple-darwin`      |
| Linux x64         | `x86_64-unknown-linux-gnu` |
| Windows x64       | `x86_64-pc-windows-msvc`   |

可用 `pnpm plugin:pack browser-pro --target <三元组>` 指定单个目标。当前 CLI 在签包预检时要求包内包含 CLI 的运行目标，所以单平台发行应在对应的原生机器或 CI runner 上执行。`pnpm plugin:pack browser-pro --all-targets` 构建 [manifest](plugin.toml) 声明的所有目标，需要相应的 Rust targets、链接器和系统 SDK。

### 生成本地发行索引

下列 macOS 示例把本机已缓存的市场索引复制到打包目录，再登记当前包的发行公钥。索引会保留缓存中的市场条目和撤销记录。请确保打包目录里每个插件版本只有一个待索引的包。

```sh
market_dir="$PWD/plugins/pro/browser-pro/dist"
market_index="$market_dir/marketplace-index.json"
if [ ! -e "$market_index" ]; then
  cp "$HOME/Library/Application Support/com.thoughtworks.ide/plugins/market-index.json" "$market_index"
fi
"$THOUGHTWORKS_PLUGIN_CLI" index "$market_dir" --publisher thoughtworks --name ThoughtWorks \
  --key "${TW_PLUGIN_PUBLISHER_KEY:-$HOME/.thoughtworks/pro/package-signing.key}" --out "$market_index"
```

把 `marketplace-index.json` 的绝对路径填入 IDE 的插件仓库设置。索引包含发行公钥。签包私钥保留在发行机器。缓存市场条目是生成索引时的快照，需要刷新时重新合并上游索引。若 IDE 构建固定了官方签名公钥，仍需使用该版本认可的签名。

## 插件开发者

完成发行方的构建环境准备即可开始本机调试。需要测试激活时，使用签发方交付的公钥及与它匹配的测试授权。在 `src/ThoughtWorks` 构建并链接插件。

```sh
pnpm plugin:pack:dev browser-pro
```

该命令构建本机目标，以未签名的形式链接到当前工作区的调试 IDE。重新打开调试 IDE 的 **设置 → 插件** 以加载改动。要链接到指定 IDE 实例，可将 `THOUGHTWORKS_PLUGINS_DIR` 设为该实例的绝对插件目录。

面板可以单独构建和测试。

```sh
pnpm --dir plugins/pro/browser-pro/web-src run build
pnpm --dir plugins/pro/browser-pro/web-src test
```

## 常见问题

| 提示                                                                                   | 处理方式                                                                                                                                                                           |
| -------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `Expected a 32-byte Ed25519 license public key` 或 `license.pub is missing or invalid` | 检查 `license.pub`。如果是 `UNCONFIGURED` 占位值，使用签发方的真实公钥替换。同一签发机器可通过 `pnpm --silent license:keygen` 重新打印对应公钥。                                   |
| `The license signing key does not match Browser Pro license.pub`                       | 恢复该发行版本对应的签发私钥和公钥。可先比较 `pnpm --silent license:keygen` 输出与工作区中的公钥。                                                                                 |
| `The license has expired` 或设备校验失败                                               | 由签发方签发新授权。需要设备绑定时，先确认指纹来自实际运行 sidecar 的机器。                                                                                                        |
| `Set TW_PLUGIN_PUBLISHER_KEY`                                                          | 首次发行先生成包签名密钥，已有密钥时设置 `TW_PLUGIN_PUBLISHER_KEY` 指向该文件。                                                                                                    |
| `Invalid package signing key` 或 `key file: Invalid symbol 45`                         | 打包读到的密钥格式有误。检查 `TW_PLUGIN_PUBLISHER_KEY` 是否指向 `thoughtworks-plugin keygen` 写入的包签名私钥文件。使用默认密钥时，先运行 `unset TW_PLUGIN_PUBLISHER_KEY` 再重试。 |
| `unknown publisher "thoughtworks"`                                                     | 将签包公钥注册到可信的插件仓库索引，并在 IDE 中使用该索引。具体步骤见[信任自建发行方](#信任自建发行方)。                                                                           |
| `bin/<目标三元组>/tw-browser-agent: no such file in the plugin`                        | 通过 **从插件包文件安装…** 选择 `dist/` 中生成的 `.oiplugin`。若选择包文件后仍报错，用发行方章节中的 `thoughtworks-plugin check` 检查该包。                                        |
| `no program for <目标三元组>`                                                          | 选择包含本机目标的包。若在签包时遇到此提示，在发行目标的原生机器上重新打包。                                                                                                       |
