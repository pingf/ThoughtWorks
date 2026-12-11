/**
 * Picks a transport for the environment without bundler features
 * (no `import.meta.env`): Tauri inside a Tauri webview, else HTTP when a base
 * URL is given, else a transport whose every call fails `unavailable`.
 */
import { isTauri } from "../runtime/env.ts";
import { httpTransport, type HttpTransportOptions } from "./http.ts";
import { tauriTransport } from "./tauri.ts";
import type { Transport } from "./types.ts";

export interface AutoTransportOptions extends Partial<Omit<HttpTransportOptions, "baseUrl">> {
  /** Standalone backend to use outside Tauri, e.g. `http://127.0.0.1:7777/ide`. */
  httpBaseUrl?: string;
}

export function autoTransport(options: AutoTransportOptions = {}): Transport {
  if (isTauri()) return tauriTransport();
  const { httpBaseUrl, ...http } = options;
  if (httpBaseUrl) return httpTransport({ ...http, baseUrl: httpBaseUrl });
  return unavailableTransport();
}

/** No backend: commands fail with `unavailable`, events never arrive. */
export function unavailableTransport(reason = "no backend: not running in Tauri and no httpBaseUrl configured"): Transport {
  return {
    name: "none",
    invoke: (cmd) => Promise.reject({ kind: "unavailable", message: `${cmd}: ${reason}` }),
    listen: async () => () => {},
  };
}
