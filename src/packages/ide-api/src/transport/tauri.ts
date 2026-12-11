/**
 * Tauri 2 IPC: `@tauri-apps/api/core` `invoke` / `Channel`, and the
 * window-scoped `ide://event` listener (a global `listen` would also receive
 * events emitted to other windows).
 *
 * `@tauri-apps/api` is an optional peer dependency, loaded with dynamic
 * `import()` on first use, so non-Tauri builds never evaluate it.
 */
import { Channel, type ChannelLike } from "../runtime/channel.ts";
import { IDE_EVENT } from "../runtime/constants.ts";
import type { IdeEvent } from "../types/events.ts";
import type { EventHandler, InvokeArgs, InvokeOptions, Transport, Unlisten } from "./types.ts";

type CoreModule = typeof import("@tauri-apps/api/core");
type WebviewWindowModule = typeof import("@tauri-apps/api/webviewWindow");

export interface TauriTransportOptions {
  /** Inject the modules (tests, or an app that already imported them). */
  core?: Pick<CoreModule, "invoke" | "Channel">;
  webviewWindow?: Pick<WebviewWindowModule, "getCurrentWebviewWindow">;
}

export function tauriTransport(options: TauriTransportOptions = {}): Transport {
  let core: Promise<Pick<CoreModule, "invoke" | "Channel">> | null = options.core ? Promise.resolve(options.core) : null;
  let windows: Promise<Pick<WebviewWindowModule, "getCurrentWebviewWindow">> | null = options.webviewWindow
    ? Promise.resolve(options.webviewWindow)
    : null;
  const loadCore = () => (core ??= import("@tauri-apps/api/core"));
  const loadWindows = () => (windows ??= import("@tauri-apps/api/webviewWindow"));

  /** Our channels become Tauri channels forwarding to them; Tauri's own pass through. */
  function bridge(m: Pick<CoreModule, "Channel">, args: InvokeArgs | undefined): InvokeArgs | undefined {
    if (!args) return args;
    let out: InvokeArgs | undefined;
    for (const [k, v] of Object.entries(args)) {
      if (!(v instanceof Channel)) continue;
      const ours: ChannelLike = v;
      out ??= { ...args };
      out[k] = new m.Channel<unknown>((value) => ours.onmessage(value));
    }
    return out ?? args;
  }

  return {
    name: "tauri",
    async invoke<T>(cmd: string, args?: InvokeArgs, invokeOptions?: InvokeOptions): Promise<T> {
      const m = await loadCore();
      // Rejections are the command's `IdeError` (a plain value) and stay as they are.
      return m.invoke<T>(cmd, bridge(m, args), invokeOptions as Parameters<CoreModule["invoke"]>[2]);
    },
    async listen(handler: EventHandler): Promise<Unlisten> {
      const m = await loadWindows();
      const unlisten = await m.getCurrentWebviewWindow().listen<IdeEvent>(IDE_EVENT, ({ payload }) => handler(payload));
      return unlisten;
    },
  };
}
