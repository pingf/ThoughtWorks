/**
 * Drop-in for the two names tauri-specta bindings import from
 * `@tauri-apps/api/core`: `invoke` (over this package's route hook and
 * transport) and `Channel`.
 *
 * After generating `bindings.ts`, alias `@tauri-apps/api/core` to this module
 * for the bindings only (or rewrite their import line), so generated
 * `commands` work over every transport — the same trick as OpenIDEA's
 * `platform/tauriCore.ts`.
 */
export { invoke, setInvokeRoute } from "./runtime/invoke.ts";
export { Channel } from "./runtime/channel.ts";
export type { InvokeArgs, InvokeOptions, InvokeRoute } from "./transport/types.ts";
