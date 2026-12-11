/**
 * The transport contract every backend connection implements.
 *
 * Semantics follow `@tauri-apps/api/core` `invoke`, which the tauri-specta
 * bindings build on:
 * - resolve with the command's (JSON) value — `()` is `null`;
 * - reject with a **plain** `IdeError`-shaped value when the command failed
 *   (the bindings' `typedError` turns that into `{ status: "error" }`);
 * - reject with an `Error` only for programming errors.
 */
import type { IdeEvent } from "../types/events.ts";

export type InvokeArgs = Record<string, unknown>;

export interface InvokeOptions {
  /** Extra request headers (Tauri: IPC headers; HTTP: HTTP headers). */
  headers?: Record<string, string> | Headers | [string, string][];
}

export type EventHandler = (event: IdeEvent) => void;
export type Unlisten = () => void;

export interface Transport {
  /** For diagnostics: `tauri`, `http`, `memory`, `none`. */
  readonly name: string;
  invoke<T>(cmd: string, args?: InvokeArgs, options?: InvokeOptions): Promise<T>;
  /**
   * Delivers this window's backend events to `handler`. Resolves (with the
   * unsubscribe function) once events reach it.
   */
  listen(handler: EventHandler): Promise<Unlisten>;
  /** Releases connections (WebSocket, timers). */
  close?(): void;
}

/** Handles `cmd` elsewhere, or returns null to use the current transport (OpenIDEA `tauriCore.ts`). */
export type InvokeRoute = (cmd: string, args?: InvokeArgs, options?: InvokeOptions) => Promise<unknown> | null;
