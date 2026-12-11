/**
 * Streaming command arguments.
 *
 * `Channel<T>` mirrors the public surface of `@tauri-apps/api/core`'s `Channel`
 * (`new Channel(onmessage?)`, `id`, `onmessage`), so feature code is written
 * once for every transport. The Tauri transport bridges each one to a real
 * Tauri `Channel` at invoke time (and passes real Tauri channels through), so
 * under Tauri the backend receives a genuine `tauri::ipc::Channel<T>`.
 *
 * Off Tauri, channels travel as `{ "$channel": id }` (OpenIDEA `remote.ts`
 * `encodeArgs`): only top-level arguments are channels.
 */

let nextChannelId = 1;

export class Channel<T = unknown> {
  /** Unique per page; sent to non-Tauri backends as `{ "$channel": id }`. */
  readonly id: number;
  #onmessage: (response: T) => void;

  constructor(onmessage?: (response: T) => void) {
    this.id = nextChannelId++;
    this.#onmessage = onmessage ?? (() => {});
  }

  /** The handler for every value the backend sends. Set it before invoking the command. */
  set onmessage(handler: (response: T) => void) {
    this.#onmessage = handler;
  }

  get onmessage(): (response: T) => void {
    return this.#onmessage;
  }
}

/** The structural surface shared by our `Channel` and Tauri's. */
export interface ChannelLike<T = unknown> {
  readonly id: number;
  onmessage: (response: T) => void;
}

/** Our `Channel`, or a `@tauri-apps/api/core` `Channel` (whose `toJSON()` is `__CHANNEL__:<id>`). */
export function isChannel(v: unknown): v is ChannelLike {
  if (v instanceof Channel) return true;
  if (typeof v !== "object" || v === null) return false;
  const c = v as { id?: unknown; toJSON?: unknown };
  if (typeof c.id !== "number" || !("onmessage" in c) || typeof c.toJSON !== "function") return false;
  try {
    return String((c.toJSON as () => unknown).call(v)).startsWith("__CHANNEL__:");
  } catch {
    return false;
  }
}

/** Wire form of a streaming argument. */
export type ChannelRef = { $channel: number };

export function isChannelRef(v: unknown): v is ChannelRef {
  return typeof v === "object" && v !== null && typeof (v as ChannelRef).$channel === "number";
}

export type EncodedArgs = {
  /** The arguments with each channel replaced by `{ $channel: id }`. */
  args: Record<string, unknown> | undefined;
  /** The channels by wire id (values come back tagged with it). */
  channels: Map<number, ChannelLike>;
};

/**
 * Replaces each top-level channel argument by `{ $channel: id }`.
 * `allocate` picks the wire id (default: the channel's own id).
 */
export function encodeArgs(args: unknown, allocate: (c: ChannelLike) => number = (c) => c.id): EncodedArgs {
  const channels = new Map<number, ChannelLike>();
  if (!args || typeof args !== "object" || Array.isArray(args) || ArrayBuffer.isView(args) || args instanceof ArrayBuffer) {
    return { args: args as Record<string, unknown> | undefined, channels };
  }
  const plain: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(args as Record<string, unknown>)) {
    if (isChannel(v)) {
      const id = allocate(v);
      channels.set(id, v);
      plain[k] = { $channel: id } satisfies ChannelRef;
    } else {
      plain[k] = v;
    }
  }
  return { args: plain, channels };
}
