# ThoughtWorks Shared Memory

## qa_antigravity_acp_billing_1x (qa, antigravity, acp, quota, agents, reverie)
_Project: ThoughtWorks · Source: auto · thought-reverie_

Q: Does ThoughtWorks' built-in Antigravity (agy acp) provider trigger Google's 4x quota billing?

A: No. The 4.00x quota charge applies when invoking `agy acp --agent <custom-agent>`. ThoughtWorks runs default `agy acp` without `--agent` (placing custom instructions in systemPrompt, AGENTS.md, or GEMINI.md), which stays on the 1x quota path.

## qa_memory_explorer_tag_filtering (qa, memory, ui, agents, reverie)
_Project: ThoughtWorks · Source: auto · thought-reverie_

Q: How does ThoughtMemoryExplorer handle large numbers of tags without crowding the list and reading area?

A: ThoughtMemoryExplorer retains all tags in the right-hand detail panel and lets users click any #tag there to quickly switch the active filter, avoiding tag pileup in the list view (tested in src/features/agents/ThoughtMemoryExplorer.test.tsx).

## qa_reverie_layered_consolidation (qa, reverie, dishui, ui, architecture)
_Project: ThoughtWorks · Source: auto · thought-reverie_

Q: What layers and UI components were added to ThoughtReverie, and what is InferenceChain's publish status?

A: ThoughtReverie gained L1/L2/L3 consolidation with source_refs, DB/DuckDuckGo verification checks, anti-overfitting decay, and per-layer ChatReasoningOptions, paired with Explorer/Reverie UIs. The DishUI InferenceChain component lives in references_can_update/dishui, is local-linked, and still needs to be published.

## qa_shared_memory_duckdb_migration (qa, memory, duckdb, ide-store, ide-agent, reverie)
_Project: ThoughtWorks · Source: auto · thought-reverie_

Q: Where is ThoughtWorks Shared Memory stored now, and how does agent recall rank memories?

A: Shared Memory migrated to <data>/memory.duckdb in ide-store/src/memory.rs, dropping the .thoughtworks/memory.md rewrite. Agent recall now uses weighted recall implemented in ide-agent/src/memory.rs.

## qa_agent_context_missing_sessions (qa, agent-context, duckdb, search, cjk, reverie)
_Project: ThoughtWorks · Source: auto · thought-reverie_

Q: Why did Agent Context search miss recent sessions (such as toytown) or CJK matches, and what fixed it?

A: Three issues caused missed sessions: (1) a 2k chunk cap was filled by tool/thought entries; (2) enforce_provider_quota_tx protected writing sessions so old sessions evicted newer ones; and (3) attach_context_store in manager.rs backfilled unsorted. Fixes compacted tool/thought entries in context_store.rs and raised the cap to 16MiB/8k, capped >50% sessions and evicted by updated_ms ASC in agent_context.rs, sorted backfill DESC, and added CJK bigram snippets.

## qa_thoughtworks_plugin_api_compatibility (qa, plugins, openidea, compatibility, reverie)
_Project: ThoughtWorks · Source: auto · thought-reverie_

Q: What plugin API version and brand compatibility does ThoughtWorks support after the OpenIDEA 93368d43 merge?

A: ThoughtWorks keeps `openidea:plugin@1.18.0`, Plugin API 1.16–1.18, and `PROTOCOL_VERSION=4` (`docs/upstream-93368d43.md`, `sdk/rust/thoughtworks-plugin`). `PluginEcosystem` in `crates/ide-extension/src/manifest.rs` distinguishes `engines.openidea` vs `engines.thoughtworks`, frontend supports both `window.thoughtworks` and `window.openidea`, and `PluginRepo::clear` cleans DuckDB `plugin_kv` entries on plugin uninstall.

## qa_duckdb_index_thread_pool (qa, duckdb, concurrency, threads, performance, reverie)
_Project: ThoughtWorks · Source: auto · thought-reverie_

Q: How does ThoughtWorks keep background DuckDB scanning and snapshot hydration from starving the global thread pool?

A: Background indexing, scanning, and snapshot hydration run on a dedicated Rayon thread pool `INDEX_POOL` (threads named `thoughtworks-index-*`) rather than sharing the global thread pool with interactive queries.

## qa_dishui_dialog_destructive_button (qa, dishui, typescript, ui, gotcha, reverie)
_Project: ThoughtWorks · Source: auto · thought-reverie_

Q: Why does passing `variant` inside DishUI `<Dialog buttons={[...]}>` fail TypeScript build, and how should destructive dialog actions be rendered?

A: `DialogButton` in DishUI does not have a `variant` property, causing `tsc --noEmit` (and `pnpm build` / Tauri `beforeBuildCommand`) to fail with `TS2353`. Instead of `buttons[]`, pass a custom `footer` prop containing `<Button variant="destructive" ...>` (matching `GatewayCommon.tsx` and `src/features/database/store-inspector/StoreInspectorDialog.tsx`).

## qa_reverie_session_compression (qa, reverie, ide-host, compression, tokens)
_Project: ThoughtWorks · Source: auto · thought-reverie_

Q: How does ThoughtReverie compress large agent sessions and JSON payloads without losing critical information via blind truncation?

A: ThoughtReverie removed the 3200-char SQL head/tail hard truncation in `crates/ide-store/src/sessions.rs` (keeping only a 256K OOM circuit-breaker) and uses a two-layer pipeline in `crates/ide-host/src/reverie.rs`: (1) Local extractive distillation (0 extra tokens) via `summarize_json_value` (retains `error`/`message`/`status`/`code`/`path`/`id`/`title` including 1-level nested objects plus key/array/size counts) and `compress_fenced_block` (keeps short blocks intact, preserves diff headers/hunks, and extracts errors, warnings, signatures, and head/tail conclusions from long logs/code); (2) On-demand Map-Reduce LLM pre-summarization for ultra-long sessions. Verify with `cargo test -p ide-host --lib reverie` and `cargo test -p ide-store sessions`.

## qa_duckdb_memory_limit_oom (qa, duckdb, ide-store, oom, reverie)
_Project: ThoughtWorks · Source: auto · thought-reverie_

Q: Why did ThoughtReverie and session loading hit DuckDB Out of Memory (488.2 MiB), and how is memory_limit configured?

A: Two causes: (1) `SessionsRepo::load_task` and `SessionsRepo::list` in `crates/ide-store/src/sessions.rs` projected large `CAST(payload AS VARCHAR)` values inside SQL `ORDER BY session_ord, seq` sort buffers; (2) the singleton DuckDB `memory_limit` in `crates/ide-store/src/engine.rs` was hardcoded to `512MB` (~488.2 MiB). Both were fixed by optimizing session scan/load queries (with Rust-side sorting for metadata and a 256K payload circuit-breaker) and raising/dynamically scaling `memory_limit` in `engine.rs`, overridable via `THOUGHTWORKS_DUCKDB_MEMORY_LIMIT` (e.g. `2GB`; startup logs print the effective limit).

## qa_ide_store_verify_duckdb (qa, build, testing, duckdb, ide-store, reverie)
_Project: ThoughtWorks · Source: auto · thought-reverie_

Q: How do I verify changes to the ide-store DuckDB engine?

A: From src/ThoughtWorks run `cargo test -p ide-store` (83 tests now; it was 79 before the concurrency and snapshot-table work), the `extension_smoke` gate with real signed FTS and VSS extensions, and the full `ide-store` suite again with those extensions enabled. Then run the downstream crates `ide-index`, `ide-host` and `thoughtworks`. For persistence or settings changes also run the `ide-agent` persistence tests (5) and `ide-workspace` settings tests (35). The first build compiles the bundled DuckDB C++ source (`libduckdb-sys` 1.20001.0) and takes a long time, but later runs reuse it.

## qa_agent_streaming_persist_coalescing (qa, ide-agent, duckdb, performance, sessions, reverie)
_Project: ThoughtWorks · Source: auto · thought-reverie_

Q: How does ThoughtWorks persist streaming agent output without blocking the event thread?

A: (1) ide-agent/src/task.rs `flush_persist_async()` uses `persist_in_flight` to coalesce write requests per task. The triggers `PERSIST_MESSAGES` (64 updates) and `PERSIST_DELAY` (500ms) now write in a background `spawn_blocking` instead of synchronously. Before this, `schedule_persist()` at 64 messages saved synchronously and built the vector index synchronously. (2) ide-agent/src/shared.rs has `CONTEXT_SYNC_DELAY` (5s) and the per-task queue `enqueue_context_sync()`. During streaming, agent-context.duckdb indexing is queued at most every 5s, and immediately when a turn ends. It runs outside the `self.deleted` lock scope. (3) Migration 11 adds the `agent_task_snapshot` table (ide-store/src/sessions.rs), which stores the static `before` and `turns` with blake3 hashes, so `sessions::save` no longer rewrites them inside `agent_task.metadata` on every save. The inspector.rs table classification and archive cleanup were updated for it.

## qa_duckdb_write_concurrency_setting (qa, duckdb, ide-store, concurrency, settings, reverie)
_Project: ThoughtWorks · Source: auto · thought-reverie_

Q: Does the singleton DuckDB block when many agents run at once, and how is concurrency configured?

A: Writes are serialized. All projects and windows share one `thoughtworks.duckdb`, and every write goes through the single write lock `Writer::serial` (crates/ide-store/src/engine/execution.rs). When the WAL reaches 16MB an automatic CHECKPOINT runs and all queued writers stall. 2-3 agents are fine. 5-10+ agents streaming at once, plus memory, agent-context and wiki writes, cause queueing. It does not deadlock. The database concurrency level is now a System Settings option: default 4, minimum 2, maximum 32. The live read-connection pool resizes dynamically, the value is persisted at startup bootstrap, and the UI shows an impact notice. A higher value means more connections and memory.

## qa_duckdb_temp_directory_writable (qa, duckdb, ide-store, macos, gotcha, sessions, reverie)
_Project: ThoughtWorks · Source: auto · thought-reverie_

Q: Why did agent session history not show after a restart in ThoughtWorks, and how is DuckDB's temp_directory configured now?

A: The packaged macOS .app could not write DuckDB spill files (.tmp) under the read-only root `/`. The fix is in crates/ide-store/src/engine.rs: `set_temp_dir` / `temp_dir` (override with env `THOUGHTWORKS_DUCKDB_TEMP_DIR`) and `set_default_temp_dir_if_unset`. `singleton_config()` calls `resolve_temp_dir()` and `prepare_writable_dir()`, which checks the directory exists and is really writable, then sets DuckDB `temp_directory`. If it is not writable, it falls back to a per-PID directory under the system temp dir. The desktop app sets `<local_data_dir>/duckdb-tmp` (src-tauri/src/state.rs), `thoughtworks-server` sets `<data_dir>/duckdb-tmp` (crates/ide-host/src/bin/server.rs), and `register_app_dirs` sets `<data_dir>/duckdb-tmp` as a fallback. `sessions::list_metadata` (startup session metadata query) was also rewritten to avoid a large sort that spills to disk.

## qa_duckdb_detach_unique_file_handle_retry (qa, duckdb, ide-store, gotcha, concurrency, reverie)
_Project: ThoughtWorks · Source: auto · thought-reverie_

Q: Why can re-attaching a DuckDB file fail with 'Unique file handle conflict', and how is it handled?

A: In DuckDB 2.0.1 multi-catalog mode, if another thread has an active transaction on a system catalog query (e.g. `duckdb_tables()`), `DETACH` does not release the `DatabaseFilePathManager` entry until the transaction commits (`SweepCommittedTransactions`). A concurrent re-open of the same file then fails with `Unique file handle conflict`. `SingletonEngine::attach_file` in crates/ide-store/src/engine.rs retries after a short backoff and runs a `duckdb_databases()` query to trigger the sweep. A regression test covers concurrent re-open of the same file (the 79th `ide-store` test).

## qa_duckdb_locked_config_extension_install (qa, duckdb, security, gotcha, ide-store, reverie)
_Project: ThoughtWorks · Source: auto · thought-reverie_

Q: How do we stop `INSTALL <ext>` from bypassing the offline lock in the DuckDB engine config?

A: Setting `allowed_directories = ['/']` permits DuckDB's default `~/.duckdb/extensions` directory, so `INSTALL fts` could still work after `enable_external_access = false`. The test `opens_duckdb_2_with_a_locked_offline_configuration` caught this. Before `lock_configuration = true`, set `custom_extension_repository` to an unreachable offline address and point `extension_directory` at an uncreatable device path (`/dev/null/...` on Unix, `NUL/...` on Windows). Only signed FTS/VSS extensions loaded at startup are used. Validate with `cargo test -p ide-store` and the `extension_smoke` gate.

## qa_duckdb_async_threads_singleton_engine (qa, duckdb, ide-store, threads, memory, reverie)
_Project: ThoughtWorks · Source: auto · thought-reverie_

Q: Why did ThoughtWorks have about 285 DuckDB threads, and how is it fixed?

A: DuckDB 2.0.1 runs a second async I/O pool (`TaskSchedulerType::ASYNC`) controlled by `async_threads`, which `threads = 2` does not limit. The default is `min(4 * ncpu, 256)`, so on a 14-core Mac each instance started 56 async threads plus 1 regular thread, or 57. Five instances (thoughtworks, agent-context, wiki, wiki-index, in-memory FTS snapshot) gave 285 threads, and each extra project window added 57 more. `base_config()` in crates/ide-store/src/engine.rs (about lines 472-481) disables external access but had left `async_threads` unset. The user required a monolithic DuckDB (option A). Fix: a process-level `SingletonEngine::get()` is the only place that opens a DuckDB instance (`Connection::open_in_memory_with_flags`), and each database file is attached as a catalog. Settings: `threads = 2`, `async_threads = 1`, `allocator_background_threads = false`, one shared 512 MB memory limit, and FTS/VSS loaded once. Write threads use one shared `SHARED_STORE_POOL` (2 threads), and `INDEX_POOL` is clamped to 2..6 threads. Do not add code that opens another DuckDB instance.

## qa_thoughtworks_pnpm_build_steps (qa, build, tauri, vite, webkit, reverie)
_Project: ThoughtWorks · Source: auto · thought-reverie_

Q: What does `pnpm build` check in ThoughtWorks, and what happens when it fails during a Tauri build?

A: Run from src/ThoughtWorks. `pnpm build` runs `tsc --noEmit`, then `vite build`, then `scripts/check-webkit.ts`, which checks Safari 15.4 syntax compatibility. Tauri's `beforeBuildCommand` runs `pnpm build`, so any TypeScript error aborts packaging with 'beforeBuildCommand `pnpm build` failed with exit code 2'. Run `pnpm build` after UI changes before asking for a Tauri package build.

## qa_thoughtworks_memory_footprint_diagnosis (qa, memory, duckdb, profiling, macos, reverie)
_Project: ThoughtWorks · Source: auto · thought-reverie_

Q: Where does ThoughtWorks' very high memory usage come from: the frontend, DuckDB or something else?

A: In a live sample of the main process (PID 55626, macOS, 14 cores, 48 GB) via `vmmap`/`footprint`/`heap`/`lsof`/`sample`, the JS heap was not the cause (`WebKit Malloc` 4.8 MB). The footprint reached 4.10 GB, peak 5.40 GB, and settled at about 1.30 GB. Main contributors: DuckDB multi-instance memory and threads (285 of 406 threads were DuckDB, 58 Tokio, 14 indexing; about 284 x 256 KB DuckDB blocks; 12,273 `duckdb::BlockMemory` objects). MALLOC_LARGE held 734 MB dirty, of which 537.7 MB were freed pages not yet returned to the OS. MALLOC_SMALL held 512 MB dirty. WebKit IOSurface used 569.6 MB virtual (311 MB reclaimable) across 273 surfaces. Stacks were 842 MB virtual but only 14 MB physical. Related: the DuckDB memory limit is 768 MB (was 512 MB) and startup compaction was fixed (see `qa_duckdb_compaction_catalog_name`).

## qa_conversation_find_highlight_webkit (qa, find, webkit, agents, gotcha, reverie)
_Project: ThoughtWorks · Source: auto · thought-reverie_

Q: Why did Find in Conversation miss some strict-match highlights or jump the scroll back to the bottom, and what fixed it?

A: Three causes. (1) FindBar.tsx relied on reusing one `CSS.highlights` `Highlight`. On macOS WKWebView, the `.stream > *` compositing layers (`will-change: transform`) and inline `<code>` backgrounds stopped some highlights from repainting or made them low contrast. (2) `findRanges` in features/agents/conversation.ts matched only within a single text node, so words split across `<span>`/`<code>`/syntax-highlight nodes were missed. (3) Clicking prev/next did not release Stream.tsx's bottom auto-follow (`stick`). Clicking a DishUI collapsible (`[aria-controls]`) also measured a still-collapsed 0x0 rect right away. Fixes: `findRanges` now matches across inline nodes in one block container and ignores overlays and vector badges. FindBar rebuilds the `Highlight` on every refresh and draws an extra overlay layer that does not touch the body DOM, selection or copy. It re-syncs on scroll, resize and `hidden`/`open` attribute changes. Before jumping it releases `stick`, and for collapsibles it scrolls on the next frame after expansion. Tests: conversation.test.ts and conversationSearchAndOutline.test.tsx.

## qa_antigravity_agy_launch_quota (qa, antigravity, agy, acp, quota, reverie)
_Project: ThoughtWorks · Source: auto · thought-reverie_

Q: How does ThoughtWorks launch the Antigravity agent, and does it trigger the 4x quota charge for `agy acp --agent`?

A: The built-in `antigravity` provider (crates/ide-agent/src/provider.rs, `BUILTIN`, `Driver::Antigravity`) runs `agy acp --stdio` through the in-process `AntigravityShim` / `ChildBridge` (native/antigravity/mod.rs, `connect_with_env`). It picks the newest `agy` on PATH with `newest_install("agy")`, which compares `--version`. It does not pass `--agent`: `--agent` has 0 occurrences in crates/ide-agent, and `allows_additional_args` returns false for `Driver::Antigravity`. System prompts go through the ACP `systemPrompt` field with `mode: "append"`. Quota refresh runs `agy --print "/usage" --output-format json --print-timeout 15s` (native/antigravity/quota.rs). Google's 4.00x charge applies only to `agy acp --agent <custom-agent>`. The default agent costs the same on 1.5.16 and 1.5.17. So do not create a custom ThoughtWorks agent entry that adds `--agent <name>`, and do not bind a default custom agent in `~/.gemini/antigravity-cli/settings.json`. The non-ACP alternative `agy -p --input-format stream-json --output-format stream-json` exists but was judged unnecessary.

## qa_reverie_agent_proxy_mode (qa, reverie, agent-proxy, ide-host)
_Project: ThoughtWorks · Source: auto · thought-reverie_

Q: How can ThoughtReverie run meditation through an existing agent instead of a model endpoint, and what are the constraints?

A: Use the `agentProxy` mode. In crates/ide-host/src/reverie.rs, `ReverieModelMode::AgentProxy` serializes as `"agentProxy"`, and `ReverieConfig` has `proxy_agent_id` and `proxy_agent_model`. `sanitized()` blocks self-proxy (`thought-reverie`). `call_meditation_via_agent_proxy` uses `host.agent_dispatcher` to start the target agent in the current or a trusted open window with an ephemeral session (`ephemeral: true`). The prompt forbids tools and workspace edits. The run supports a cancel token and timeout cleanup, rejects interactive approvals, deletes the temp task afterwards and reads the final reply. `model_used` is recorded as `agent:<provider>/<model>`. `reverie_test_connection` (ops/reverie.rs) receives the window context, so Test Connection also tests the proxied agent. Verify with `cargo test -p ide-host --lib reverie::tests` (10 tests) and `ThoughtReverieView.test.tsx`.

## qa_thoughtworks_verify_commands (qa, build, testing, tauri, reverie)
_Project: ThoughtWorks · Source: auto · thought-reverie_

Q: What commands verify a ThoughtWorks change that touches Rust IPC and the React frontend?

A: Run from src/ThoughtWorks. Rust: `cargo test -p <crate>` (e.g. ide-store, `ide-host --lib reverie::tests`) and `cargo clippy --no-deps`. After adding or changing IPC commands or types, run `pnpm gen:bindings` (regenerates src/bindings.ts) before the frontend checks. Frontend: `pnpm typecheck`, `pnpm lint` (oxlint, must have 0 warnings), `vitest run <file>`, and the i18n catalog check (add every new string to both English and Chinese locales). Full build: `pnpm build` runs `tsc --noEmit`, `vite build` and `scripts/check-webkit.ts` (Safari 15.4 compatibility); Tauri's beforeBuildCommand runs it, so any TS error fails packaging.

## qa_dialog_destructive_button (qa, react, typescript, dialog, reverie)
_Project: ThoughtWorks · Source: auto · thought-reverie_

Q: How do I add a destructive (red) action button to a ThoughtWorks `<Dialog>`?

A: `DialogButton` has no `variant` property (`buttons[].variant` gives TS2353 and breaks `pnpm build`). Pass a `footer` and render `<Button variant="destructive">` inside it, as in GatewayCommon.tsx. Example fix: StoreInspectorDialog.tsx around lines 1874-1894.

## qa_store_inspector_entry (qa, duckdb, inspector, shortcut, reverie)
_Project: ThoughtWorks · Source: auto · thought-reverie_

Q: Where is the built-in DuckDB Inspector, how is it opened, and what does it reuse?

A: Open with Cmd+Shift+D (Ctrl+Shift+D on Windows/Linux) or the command palette entry 'Built-in DuckDB Inspector…'. Frontend: src/features/database/store-inspector/ (StoreInspectorDialog.tsx, StoreInspectorSqlEditor.tsx), registered in features/database/index.ts. It reuses the Database panel's DataView.tsx, CodeMirror 6 SQL highlighting and `sql/analyze` + `sql/complete`. Schema for completion comes from the `storeInspectorSchemaAll` command. Backend: crates/ide-store/src/inspector.rs (db_info, checkpoint_db, list_tables, describe_table, browse_table, insert_row, update_row, delete_rows, diagnose/compact/cleanup, `Store::reset_to_new`). Table and column names are validated against a whitelist and writes use parameterized `CAST(? AS <type>)`. 'Reset to New' restores the fresh-install state and requires a risk-confirmation dialog.

## qa_duckdb_compaction_catalog_name (qa, duckdb, ide-store, debugging, reverie)
_Project: ThoughtWorks · Source: auto · thought-reverie_

Q: Why was startup DuckDB compaction skipped and the same OOM migration warning shown on every launch?

A: (1) Compaction hardcoded catalog `main`, giving `Binder Error: Catalog "main" does not exist!` (logged as `ide_store::engine: DuckDB compaction skipped`). For a file database the catalog is the file name (`thoughtworks`, from `SELECT current_database()`); `main` is only the schema. Use the real catalog name in `COPY FROM DATABASE ... TO _tw_compact`. (2) An old OOM at the 512MB limit (`530.1 MiB / 488.2 MiB used`) had stored a `status: "failed"` record in `app_state (namespace='migration')`. settings.rs never cleared it, so `trackMigrationReport()` re-showed the warning on each start. The stale record is now cleared after a successful settings read. The memory limit is now 768MB. Logs are in ~/Library/Logs/com.thoughtworks.ide/thoughtworks.<date>.log.

## qa_memory_explorer_editor_layout (qa, css, flexbox, memory-explorer, reverie)
_Project: ThoughtWorks · Source: auto · thought-reverie_

Q: How is the ThoughtMemoryExplorer edit form laid out, and what flex pitfall caused Save/Cancel to overlap the Content textarea?

A: Files: features/agents/ThoughtMemoryExplorer.tsx and ThoughtMemoryExplorer.module.css. Pitfall: `.editorForm` and `.fieldGrow` both had `min-height: 0`. After the `Project Scope` field was added, `.fieldGrow` shrank to about 0px while the textarea (`min-height: 120px`) overflowed, so `.editorActions` drew on top of it. Current layout is a fixed header, a scrollable `.editorFields` (`flex: 1; min-height: 0; overflow-y: auto`), and a fixed `.editorActions` footer with a top divider. Inner rows (`.field`, `.metaRow`, `.detailHeader`) use `flex: none`. `.fieldGrow` and `.textarea` use `flex: 1 0 auto`. Dialog default height is 520px (was 460px). When adding fields to this form, put them inside `.editorFields`.

## qa_markdown_file_link_click (qa, markdown, agents, security, reverie)
_Project: ThoughtWorks · Source: auto · thought-reverie_

Q: Why would a file link in an agent reply render underlined but do nothing on click, and where is that handled?

A: `fileHref` in src/ThoughtWorks/src/features/agents/conversation.ts used to reject every link with a scheme, so `agentUrlTransform` blanked the href. It now accepts local `file://` URLs (POSIX, `file://localhost/...`, Windows `file:///E:/...`) with `#L450`, `#L450-L460`, `#L450:5` / `,5` / `C5` suffixes, and strips non-line anchors like `#overview`. Remote UNC shares (`file://evil/share/...`) and control characters are still blocked via `opensOtherShare`. In Markdown.tsx, absolute-path and `file://` clicks call `openPathLink` synchronously. Relative links resolve against the reply's directory plus the file index (`findFilesNamedCached` / `resolveInlineFile`, which must tolerate a `null` IPC result and decode `%20`). Tests are in conversation.test.ts and Markdown.test.tsx.

## dishui (dishui, daisyui, css, react)
_Project: ThoughtWorks · Source: manual · user_

a framework by dishui ai studio, based on daisy ui with paper scale theme for building a tale town game

