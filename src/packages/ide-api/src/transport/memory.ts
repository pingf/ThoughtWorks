/**
 * An in-process backend for tests and frontend-only mocks.
 *
 * Arguments and results go through a JSON round trip, so a handler sees
 * exactly what a Rust command would deserialize (channels as
 * `{ "$channel": id }`, `undefined` dropped, `()` → `null`).
 *
 * `cancel_request` is built in: a command whose arguments carry
 * `request: RequestId` gets `ctx.signal`, aborted by `cancel_request(request)`;
 * a cancel that arrives first is remembered (OpenIDEA `requests.rs`).
 */
import { encodeArgs, isChannelRef, type ChannelLike } from "../runtime/channel.ts";
import { ideError, toIdeError } from "../runtime/errors.ts";
import { RequestRegistry, type RequestRegistryOptions } from "../runtime/requests.ts";
import type { RequestId } from "../types/core.ts";
import type { IdeEvent } from "../types/events.ts";
import type { EventHandler, InvokeArgs, Transport, Unlisten } from "./types.ts";

export interface MemoryChannel<T = unknown> {
  /** Sends one value to the frontend (`tauri::ipc::Channel::send`). */
  send(value: T): void;
}

export interface MemoryContext {
  readonly cmd: string;
  /** Window label the call is attributed to (`options.window`, default `main`). */
  readonly window: string;
  /** The `request` argument, when the command takes one. */
  readonly request: RequestId | null;
  /** Aborted by `cancel_request(request)`; never aborted for commands without `request`. */
  readonly signal: AbortSignal;
  /** Emits an `IdeEvent` to this window's listeners. */
  emit(event: IdeEvent): void;
  /** The streaming argument with wire id `id`, or the one passed as argument `name`. */
  channel<T = unknown>(idOrName: number | string): MemoryChannel<T>;
}

// Handlers receive what the wire carries: untyped JSON.
// eslint-disable-next-line @typescript-eslint/no-explicit-any
export type MemoryHandler = (args: any, ctx: MemoryContext) => unknown;
export type MemoryHandlers = { [cmd: string]: MemoryHandler };

export interface MemoryTransportOptions extends RequestRegistryOptions {
  window?: string;
  /** Delay before each reply (ms), to exercise races. */
  latencyMs?: number;
}

export interface MemoryTransport extends Transport {
  /** Closes listeners. */
  close(): void;
  /** Emits an event from "the backend" outside any command. */
  emit(event: IdeEvent): void;
  /** Adds or replaces handlers. */
  handle(handlers: MemoryHandlers): void;
  readonly requests: RequestRegistry;
  /** Every call so far (`cmd` and JSON arguments), oldest first. */
  readonly calls: ReadonlyArray<{ cmd: string; args: Record<string, unknown> }>;
}

const NEVER = new AbortController().signal;

const jsonClone = <T>(v: T): T => (v === undefined ? (null as T) : (JSON.parse(JSON.stringify(v)) as T));

export function memoryTransport(handlers: MemoryHandlers = {}, options: MemoryTransportOptions = {}): MemoryTransport {
  const table: MemoryHandlers = { ...handlers };
  const listeners = new Set<EventHandler>();
  const requests = new RequestRegistry(options);
  const calls: Array<{ cmd: string; args: Record<string, unknown> }> = [];
  const window = options.window ?? "main";

  const emit = (event: IdeEvent) => {
    const payload = jsonClone(event);
    for (const l of [...listeners]) l(payload);
  };

  async function invoke<T>(cmd: string, rawArgs?: InvokeArgs): Promise<T> {
    const { args: encoded, channels } = encodeArgs(rawArgs);
    const args = jsonClone(encoded ?? {}) as Record<string, unknown>;
    calls.push({ cmd, args });
    if (options.latencyMs) await new Promise((r) => setTimeout(r, options.latencyMs));
    else await Promise.resolve();

    if (cmd === "cancel_request" && typeof args.id === "number") requests.cancel(args.id);
    const handler = table[cmd];
    if (!handler) {
      if (cmd === "cancel_request") return null as T;
      throw ideError("unavailable", `command ${cmd} is not available`);
    }

    const request = typeof args.request === "number" ? (args.request as RequestId) : null;
    const signal = request === null ? NEVER : requests.begin(request);
    const channelOf = (idOrName: number | string): ChannelLike | undefined => {
      if (typeof idOrName === "number") return channels.get(idOrName);
      const ref = args[idOrName];
      return isChannelRef(ref) ? channels.get(ref.$channel) : undefined;
    };
    const ctx: MemoryContext = {
      cmd,
      window,
      request,
      signal,
      emit,
      channel<V>(idOrName: number | string): MemoryChannel<V> {
        const target = channelOf(idOrName);
        if (!target) throw ideError("invalidInput", `argument ${String(idOrName)}: expected a channel`);
        return { send: (value: V) => target.onmessage(jsonClone(value)) };
      },
    };
    try {
      return jsonClone((await handler(args, ctx)) as T);
    } catch (e) {
      // A plain `IdeError` value, as Tauri rejects with a command's `Err`.
      throw toIdeError(e);
    } finally {
      if (request !== null) requests.end(request);
    }
  }

  return {
    name: "memory",
    invoke,
    async listen(handler: EventHandler): Promise<Unlisten> {
      listeners.add(handler);
      return () => {
        listeners.delete(handler);
      };
    },
    emit,
    handle(more: MemoryHandlers) {
      Object.assign(table, more);
    },
    requests,
    calls,
    close() {
      listeners.clear();
    },
  };
}
