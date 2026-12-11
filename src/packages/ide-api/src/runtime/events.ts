/**
 * The backend event bus as OpenIDEA's `platform/ipc.ts` exposes it: one
 * subscription to the transport (Tauri: window-scoped `ide://event`), fanned
 * out by `type`, with `"*"` receiving everything.
 */
import type { EventOf, IdeEvent, IdeEventType } from "../types/events.ts";
import type { Transport, Unlisten } from "../transport/types.ts";
import { getTransport, onTransportChange } from "./invoke.ts";

type Handler = (event: IdeEvent) => void;

const handlers = new Map<string, Set<Handler>>();
let subscription: { transport: Transport; unlisten: Promise<Unlisten> } | null = null;

function run(set: Set<Handler> | undefined, event: IdeEvent) {
  if (!set) return;
  for (const h of [...set]) {
    try {
      h(event);
    } catch (e) {
      console.error(`ide-api: ${event.type} handler failed`, e);
    }
  }
}

function dispatch(event: IdeEvent) {
  run(handlers.get(event.type), event);
  run(handlers.get("*"), event);
}

function subscribe(transport: Transport) {
  const unlisten = transport.listen(dispatch).catch((e: unknown) => {
    console.warn(`ide-api: ${transport.name} transport cannot deliver events`, e);
    return () => {};
  });
  subscription = { transport, unlisten };
}

function ensureListening() {
  if (!subscription) subscribe(getTransport());
}

// Handlers stay registered when the transport is swapped; only the subscription moves.
onTransportChange((next) => {
  const old = subscription;
  if (!old || old.transport === next) return;
  void old.unlisten.then((u) => u());
  subscribe(next);
});

/** Resolves once backend events reach this window's handlers. */
export async function ideEventsReady(): Promise<void> {
  ensureListening();
  await subscription!.unlisten;
}

/** Subscribes to one backend event type (or `"*"`); returns an unsubscribe function. */
export function onIdeEvent<K extends IdeEventType>(type: K | "*", handler: (event: EventOf<K>) => void): () => void {
  ensureListening();
  let set = handlers.get(type);
  if (!set) handlers.set(type, (set = new Set()));
  const h = handler as Handler;
  set.add(h);
  return () => {
    set.delete(h);
  };
}

/** Test helper: dispatch an event as if it came from the backend. */
export function emitLocalIdeEvent(event: IdeEvent): void {
  dispatch(event);
}
