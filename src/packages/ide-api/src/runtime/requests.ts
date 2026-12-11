/**
 * Cancellable requests: the UI allocates ids, `cancel_request` cancels.
 */
import type { RequestId } from "../types/core.ts";

// Ids are shared by every window of the backend and outlive a reload there (a cancel that
// arrives before its request began is remembered), so each page starts at a random point.
let nextId = 1 + Math.floor(Math.random() * 0x7000_0000);

/** Allocates an id for a cancellable request (see `commands.cancelRequest`). */
export function nextRequestId(): RequestId {
  return nextId++ as RequestId;
}

export interface RequestRegistryOptions {
  /** How long a cancel for a request that has not begun is remembered (default 120 s). */
  earlyCancelTtlMs?: number;
  /** At most this many early cancels are remembered (default 1024). */
  earlyCancelMax?: number;
  /** Clock (tests). */
  now?: () => number;
}

/**
 * The backend side of cancellation (OpenIDEA `ide-host/src/requests.rs`), for
 * in-process backends (`memoryTransport`) and JS mock servers.
 *
 * A cancel can arrive before the command that owns the id has begun; such a
 * cancel is remembered for a while so the request starts out cancelled.
 */
export class RequestRegistry {
  readonly #running = new Map<RequestId, AbortController>();
  /** Cancelled before they began, oldest first. */
  readonly #early: Array<{ id: RequestId; at: number }> = [];
  readonly #ttl: number;
  readonly #max: number;
  readonly #now: () => number;

  constructor(options: RequestRegistryOptions = {}) {
    this.#ttl = options.earlyCancelTtlMs ?? 120_000;
    this.#max = options.earlyCancelMax ?? 1024;
    this.#now = options.now ?? Date.now;
  }

  #prune(now: number) {
    while (this.#early.length > 0 && (now - this.#early[0]!.at > this.#ttl || this.#early.length > this.#max)) {
      this.#early.shift();
    }
  }

  /** Starts request `id`; its signal is already aborted when a cancel came first. */
  begin(id: RequestId): AbortSignal {
    const controller = new AbortController();
    this.#prune(this.#now());
    const i = this.#early.findIndex((e) => e.id === id);
    if (i >= 0) {
      this.#early.splice(i, 1);
      controller.abort(cancelledReason());
      return controller.signal;
    }
    const old = this.#running.get(id);
    this.#running.set(id, controller);
    old?.abort(cancelledReason());
    return controller.signal;
  }

  end(id: RequestId) {
    this.#running.delete(id);
  }

  /** Cancels request `id`, also when it has not begun yet (it then starts out cancelled). */
  cancel(id: RequestId) {
    const running = this.#running.get(id);
    if (running) {
      this.#running.delete(id);
      running.abort(cancelledReason());
      return;
    }
    const now = this.#now();
    this.#early.push({ id, at: now });
    this.#prune(now);
  }

  /** Remembered early cancels (diagnostics / tests). */
  get earlyCount(): number {
    return this.#early.length;
  }
}

function cancelledReason(): Error {
  const e = new Error("cancelled");
  e.name = "AbortError";
  return e;
}
