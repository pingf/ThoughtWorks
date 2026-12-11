# Upstream Merge: `7138becb3a` → `93368d4379` (OpenIDEA Plugin API 1.18 + ThoughtWorks Engine)

Date: 2026-11-28  
Plan: `plans/merge.md`  
Upstream base: `7138becb3a` → target: `93368d4379a0de27530c42dc45485cd026f8e519` (284 commits; `references/openidea` kept strictly read-only)  
Backup: `plans/progress/upstream-93368d43/`

## Summary

Merged upstream OpenIDEA changes into `src/ThoughtWorks` while preserving full **OpenIDEA Plugin API 1.18** compatibility alongside the **ThoughtWorks plugin engine**, ThoughtWorks branding (`0.1.0`, `com.thoughtworks.ide`, `.thoughtworks`, `thoughtworks://`, `thoughtworks-server`, `thoughtworks-plugin`), DuckDB/Salvo backend services, and DishUI frontend architecture.

## Plugin Engine & API 1.18 Compatibility

- **OpenIDEA API 1.16–1.18 parity**:
  - Kept Wasm wire namespace `openidea:plugin@1.18.0`, `ENGINE_VERSION = "1.18.0"`, `API_VERSION = "1.18"`.
  - Restored API 1.16 `completion-list-provider` (`ide-plugin` WIT host/runtime, `ide-host` `EditorCompletion` / `CompletionSession`), API 1.16 web `frames` CSP (`ui_points.rs`, `web.rs`, `src-tauri/src/plugin_web.rs`), API 1.17 styled decorations, API 1.18 run output mode / `agents` / `services` menus, and marketplace mirror `downloads`.
  - `crates/ide-extension/src/manifest.rs` accepts both `engines.thoughtworks` and `engines.openidea` (`#[serde(alias = "openidea")]`).
  - `src/features/plugins/views/frame-bridge.js` exposes both `window.thoughtworks` and `window.openidea = window.thoughtworks`, mirrors `--thoughtworks-*` / `--openidea-*` CSS variables, and accepts both `?thoughtworks=` and `?openidea=` frame modes (`editor-panel`, `overlay`, `dialog`).
- **ThoughtWorks Plugin Engine & SDK**:
  - Synced `sdk/rust/thoughtworks-plugin/{src,tests,wit}` with `wit/` (31 WIT files byte-for-byte identical), updated `SDK_REVISION` in `thoughtworks-plugin` CLI to `93368d4379a0de27530c42dc45485cd026f8e519`, removed stray `sdk/rust/openidea-plugin/`.
  - Preserved `[[contributes.agents]]`, `KeychainSecretStore`, `fuel: 50_000_000_000`, `HostApi` default impls, `noteAiBridge`, DuckDB `PluginRepo` storage, and bundled/official plugins (`flow`, `note`, `cursor-provider`, `kiro-provider`, `envision/nova-http-server`).
  - Fixed a real DuckDB cleanup bug caught during verification: added `PluginRepo::clear` (`crates/ide-store/src/plugin.rs`) and wired `Shared::clear_storage` into `PluginHost::uninstall` so uninstalling a plugin clears its DuckDB key-value rows as well as `.data/<plugin>`.
  - Rebuilt and verified all 18 official plugins and 37 test fixtures (`bash plugins/build.sh && bash plugins/build.sh --check`).

## Core & Feature Highlights Merged

- Persistent remote backend (`PROTOCOL_VERSION = 4`, `RemoteIdlePolicy`, `taken_over`, `remote_stop_backend`, `RemoteDevelopmentSettings`, `PeerHandle` for `RemotePlugins::start`, preserving ThoughtWorks `ServerCapabilities`).
- Database large-cell truncation & on-demand full reads (`db_result_row`, `db_release_result`, `cell_limit`, `TruncatedCell`, `src/features/database/cutCells.ts`).
- Python tooling & editor upgrades: Smart Type completion (`smartCompletion.ts`), Python Black formatter & Ruff integration (`ide-tools`, `ide-host/src/formatter.rs`), Python `.pyi` stub navigation (`pythonStubs.ts`), Java semantic tokens (`declarations.ts`, `escapes.ts`, `reassigned.ts`), `DockerConnection.disconnected`, agent replay adoption (`adopt_user_chunk`), and `CombinedDiff` (`@tanstack/react-virtual`).
- Plugin hover Markdown sanitization & link opening (`src/features/plugins/decorations.ts`).

## DishUI Updates (`references_can_update/dishui`)

Added missing host props/exports in the linked DishUI repo and rebuilt (`pnpm --dir references_can_update/dishui run build`):

- `src/components/Menu/host.tsx`: `verbatim?: boolean`, `icon?: IconName | (string & {}) | null` on action items.
- `src/components/EditorTabs/host.tsx`: `verbatim?: boolean` on `TabItem`.
- `src/components/Modal/host.tsx`: `popup?: boolean` on `DialogProps`.
- `src/components/VirtualTree/{index,host}.tsx`: `getTooltip` prop and optional 3rd `reason` argument on `onSelectionChange`.
- `src/components/Select/host.tsx`: `verbatimDetail?: boolean` on `SelectOption`.
- `src/components/Popover/{layerStack,host}.ts(x)`: exported `isPopupOpen()`.
- `src/utils/contentPalette.ts`: guarded canvas `clearRect` / `getImageData` for jsdom test environments.

> Note: Maintainer should manually publish the updated DishUI package before switching `src/ThoughtWorks/package.json` from `link:../../references_can_update/dishui` to the published version.

## Verification

- `cargo check --workspace --all-targets`: **passed** (0 errors)
- `cargo test --manifest-path sdk/rust/thoughtworks-plugin/Cargo.toml`: **passed** (70+ tests incl. API 1.16–1.18 & `wit_coverage`)
- `bash plugins/build.sh --check`: **passed** (18 official plugins + 37 fixtures)
- `cargo test -p ide-extension -p ide-plugin`: **passed** (91 `ide-extension` + all `ide-plugin` `api_compat` / WIT tests)
- `cargo test -p ide-host --test plugins --test plugin_data_tools --test distribution`: **passed** (194 + 6 + 18 = 218 tests)
- `cargo test -p ide-host --lib plugins::`: **passed** (187 tests)
- `cargo test -p thoughtworks --test export_bindings --test blocking_commands`: **passed** (2 + 1 tests; `src/bindings.ts` & `commands.snap` up to date)
- `cargo test -p thoughtworks --lib plugin_web`, `remote_dev::tests`, `commands::tests`: **passed** (3 + 14 + 2 tests)
- `pnpm typecheck` (all 7 tsconfigs): **passed** (0 errors)
- `pnpm lint` (`oxlint`): **passed** (0 errors, 5 pre-existing hook warnings)
- `pnpm vitest run src/features/plugins/`: **passed** (45/45 files, 572/572 tests)
- `pnpm build` (`tsc --noEmit && vite build && node scripts/check-webkit.ts`): **passed** (Safari 15.4 check passed)
- `git -C references/openidea status --porcelain`: **clean** (0 modified files)
