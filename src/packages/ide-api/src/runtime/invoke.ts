/**
 * The current transport, the invoke route hook and `invoke` itself: what the
 * command functions call (and what `@thoughtworks/ide-api/tauri-core` exports
 * as `invoke` for generated bindings).
 */
import type { InvokeArgs, InvokeOptions, InvokeRoute, Transport } from "../transport/types.ts";
import { autoTransport } from "../transport/auto.ts";

let current: Transport | null = null;
let fallback: () => Transport = () => autoTransport();
const changeListeners = new Set<(next: Transport, previous: Transport | null) => void>();

/** Installs `transport`; event subscriptions move over to it. */
export function setTransport(transport: Transport): void {
  const previous = current;
  if (previous === transport) return;
  current = transport;
  changeListeners.forEach((l) => l(transport, previous));
}

/** The installed transport, or the automatic default (`autoTransport()`) on first use. */
export function getTransport(): Transport {
  if (!current) setTransport(fallback());
  return current!;
}

/** Whether a transport was installed (explicitly or by first use). */
export function hasTransport(): boolean {
  return current !== null;
}

/**
 * What `getTransport()` installs when nothing was installed (default:
 * `autoTransport()`, i.e. Tauri inside Tauri, else no backend).
 */
export function setDefaultTransportFactory(factory: () => Transport): void {
  fallback = factory;
}

/** @internal */
export function onTransportChange(listener: (next: Transport, previous: Transport | null) => void): () => void {
  changeListeners.add(listener);
  return () => changeListeners.delete(listener);
}

/** @internal Tests: forget the installed transport (the next use falls back to the default again). */
export function resetTransport(): void {
  const previous = current;
  current = null;
  previous?.close?.();
}

let route: InvokeRoute | null = null;

/** Routes commands elsewhere (remote development); `null` restores the transport for all. */
export function setInvokeRoute(next: InvokeRoute | null): void {
  route = next;
}

export function getInvokeRoute(): InvokeRoute | null {
  return route;
}

/** `@tauri-apps/api/core`'s `invoke`, over the route hook and the current transport. */
export function invoke<T>(cmd: string, args?: InvokeArgs, options?: InvokeOptions): Promise<T> {
  const routed = route?.(cmd, args, options);
  if (routed) return routed as Promise<T>;
  return getTransport().invoke<T>(cmd, args, options);
}
