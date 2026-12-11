/**
 * HTTP + WebSocket transport, for a standalone (salvo) backend or browser
 * development without Tauri.
 *
 * - `POST {baseUrl}/invoke/{cmd}` with the camelCase argument object as JSON
 *   body (channels as `{ "$channel": id }`); the body of the reply is the
 *   command's `{ status: "ok", data } | { status: "error", error }`. The HTTP
 *   status is advisory: the body wins.
 * - `GET {baseUrl}/events?window=<label>&client=<id>` (WebSocket) carries
 *   `{ kind: "event", event }` and `{ kind: "channel", id, data }` frames
 *   (`data` is a JSON value; `end: true` closes the channel).
 * - Every request names its window (`x-ide-window`) and page (`x-ide-client`).
 */
import { encodeArgs, type ChannelLike } from "../runtime/channel.ts";
import { RECONNECTED_EVENT, WINDOW_HEADER, WINDOW_QUERY } from "../runtime/constants.ts";
import { ideError, isIdeError } from "../runtime/errors.ts";
import type { ErrorKind, IdeError } from "../types/core.ts";
import type { IdeEvent } from "../types/events.ts";
import type { EventHandler, InvokeArgs, InvokeOptions, Transport, Unlisten } from "./types.ts";

/** Page (connection) id header: channel frames go to the page that passed the channel. */
export const CLIENT_HEADER = "x-ide-client";
/** Reply header: frames the backend sent per channel during the call (`12=57,13=0`). */
export const CHANNEL_FRAMES_HEADER = "x-ide-channel-frames";

export type WsFrame =
  | { kind: "event"; event: IdeEvent }
  | { kind: "channel"; id: number; data?: unknown; end?: boolean };

/** The minimal WebSocket surface used (browser `WebSocket`, Node 22+ global `WebSocket`). */
export interface WebSocketLike {
  readonly readyState: number;
  onopen: ((ev: unknown) => void) | null;
  onmessage: ((ev: { data: unknown }) => void) | null;
  onclose: ((ev: unknown) => void) | null;
  onerror: ((ev: unknown) => void) | null;
  close(code?: number, reason?: string): void;
}
export type WebSocketCtor = new (url: string) => WebSocketLike;

export interface HttpTransportOptions {
  /** e.g. `http://127.0.0.1:7777/ide` (no trailing slash needed). */
  baseUrl: string;
  /** Window label (Tauri: the webview window label). Default `main`. */
  window?: string;
  fetch?: typeof fetch;
  WebSocket?: WebSocketCtor;
  /** Extra headers on every invoke (e.g. `authorization`). */
  headers?: Record<string, string>;
  /** Local access token: `authorization: Bearer <token>` and WebSocket `?token=`. */
  token?: string;
  /** WebSocket URL override (default: `baseUrl` with `ws(s):` + `/events`). */
  eventsUrl?: string;
  /** Reconnect backoff: first delay and cap (ms). Default 250 / 10 000. */
  reconnectBaseMs?: number;
  reconnectMaxMs?: number;
  /** How long a reply waits for channel frames still in flight on the socket (ms). Default 5 000. */
  channelDrainMs?: number;
  /** Page id; default random. */
  clientId?: string;
}

export interface HttpTransport extends Transport {
  readonly window: string;
  readonly clientId: string;
  /** Whether the event socket is open. */
  readonly connected: boolean;
  /** Opens the event socket now (otherwise on first `listen` / channel argument). */
  connect(): Promise<void>;
  /** Closes the socket and stops reconnecting. */
  close(): void;
}

const OPEN = 1;

const STATUS_KIND: Record<number, ErrorKind> = {
  400: "invalidInput",
  401: "permissionDenied",
  403: "permissionDenied",
  404: "notFound",
  409: "alreadyExists",
  499: "cancelled",
  501: "unavailable",
  502: "unavailable",
  503: "unavailable",
};

function trimSlash(s: string) {
  return s.endsWith("/") ? s.slice(0, -1) : s;
}

function randomId(): string {
  const c = (globalThis as { crypto?: { randomUUID?: () => string } }).crypto;
  return c?.randomUUID ? c.randomUUID() : `${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`;
}

function parseFrameCounts(header: string | null): Map<number, number> {
  const out = new Map<number, number>();
  if (!header) return out;
  for (const part of header.split(",")) {
    const [id, n] = part.split("=").map((s) => Number(s.trim()));
    if (Number.isFinite(id) && Number.isFinite(n)) out.set(id!, n!);
  }
  return out;
}

function headersRecord(h: InvokeOptions["headers"]): Record<string, string> {
  if (!h) return {};
  if (Array.isArray(h)) return Object.fromEntries(h);
  if (typeof Headers !== "undefined" && h instanceof Headers) {
    const out: Record<string, string> = {};
    h.forEach((v, k) => (out[k] = v));
    return out;
  }
  return { ...(h as Record<string, string>) };
}

interface ChannelEntry {
  channel: ChannelLike;
  received: number;
  waiters: Array<() => void>;
}

export function httpTransport(options: HttpTransportOptions): HttpTransport {
  const base = trimSlash(options.baseUrl);
  const window = options.window ?? "main";
  const clientId = options.clientId ?? randomId();
  const doFetch = options.fetch ?? globalThis.fetch?.bind(globalThis);
  const WS = options.WebSocket ?? (globalThis as { WebSocket?: WebSocketCtor }).WebSocket;
  const baseDelay = options.reconnectBaseMs ?? 250;
  const maxDelay = options.reconnectMaxMs ?? 10_000;
  const drainMs = options.channelDrainMs ?? 5_000;

  const listeners = new Set<EventHandler>();
  const channels = new Map<number, ChannelEntry>();
  let socket: WebSocketLike | null = null;
  let opened: Promise<void> | null = null;
  let everOpened = false;
  let attempt = 0;
  let reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  let closed = false;
  let nextWireId = 1;

  const eventsUrl = (() => {
    const raw = options.eventsUrl ?? `${base.replace(/^http/, "ws")}/events`;
    const u = new URL(raw);
    u.searchParams.set(WINDOW_QUERY, window);
    u.searchParams.set("client", clientId);
    if (options.token) u.searchParams.set("token", options.token);
    return u.toString();
  })();

  const deliver = (event: IdeEvent) => {
    for (const l of [...listeners]) l(event);
  };

  function onFrame(raw: unknown) {
    let frame: WsFrame;
    try {
      frame = JSON.parse(typeof raw === "string" ? raw : String(raw)) as WsFrame;
    } catch {
      return;
    }
    if (frame.kind === "event") {
      deliver(frame.event);
    } else if (frame.kind === "channel") {
      const entry = channels.get(frame.id);
      if (!entry) return;
      if (frame.end) {
        channels.delete(frame.id);
      } else {
        entry.received++;
        entry.channel.onmessage(frame.data);
      }
      entry.waiters.splice(0).forEach((w) => w());
    }
  }

  function scheduleReconnect() {
    if (closed || reconnectTimer) return;
    const delay = Math.min(maxDelay, baseDelay * 2 ** attempt) * (0.75 + Math.random() * 0.5);
    attempt++;
    reconnectTimer = setTimeout(() => {
      reconnectTimer = null;
      void open().catch(() => {});
    }, delay);
  }

  function open(): Promise<void> {
    if (closed) return Promise.reject(new Error("ide-api: http transport closed"));
    // Connecting or open: share it (a second socket would deliver every frame twice).
    if (socket && opened) return opened;
    if (!WS) return Promise.reject(new Error("ide-api: no WebSocket implementation (pass options.WebSocket)"));
    const ws = new WS(eventsUrl);
    socket = ws;
    opened = new Promise<void>((resolve, reject) => {
      let settled = false;
      ws.onopen = () => {
        settled = true;
        const reconnected = everOpened;
        everOpened = true;
        const attempts = attempt;
        attempt = 0;
        resolve();
        if (reconnected) deliver({ type: RECONNECTED_EVENT, attempt: attempts });
      };
      ws.onmessage = (ev) => onFrame(ev.data);
      ws.onerror = () => {
        if (!settled) {
          settled = true;
          reject(new Error(`ide-api: cannot open ${eventsUrl}`));
        }
      };
      ws.onclose = () => {
        if (!settled) {
          settled = true;
          reject(new Error(`ide-api: ${eventsUrl} closed`));
        }
        if (socket === ws) {
          socket = null;
          opened = null;
          scheduleReconnect();
        }
      };
    });
    return opened;
  }

  /** Waits until every channel received the frames the backend says it sent (bounded). */
  async function drain(expected: Map<number, number>) {
    const deadline = Date.now() + drainMs;
    for (const [id, n] of expected) {
      const entry = channels.get(id);
      while (entry && entry.received < n && Date.now() < deadline) {
        await new Promise<void>((resolve) => {
          const t = setTimeout(resolve, Math.max(0, deadline - Date.now()));
          entry.waiters.push(() => {
            clearTimeout(t);
            resolve();
          });
        });
        if (!channels.has(id)) break;
      }
    }
  }

  async function invoke<T>(cmd: string, args?: InvokeArgs, invokeOptions?: InvokeOptions): Promise<T> {
    if (!doFetch) throw new Error("ide-api: no fetch implementation (pass options.fetch)");
    const encoded = encodeArgs(args, () => nextWireId++);
    if (encoded.channels.size > 0) {
      for (const [id, channel] of encoded.channels) channels.set(id, { channel, received: 0, waiters: [] });
      // Values of a streaming argument arrive on the socket: it must be open first.
      await open().catch(() => {});
    }
    const headers: Record<string, string> = {
      "content-type": "application/json",
      accept: "application/json",
      [WINDOW_HEADER]: window,
      [CLIENT_HEADER]: clientId,
      ...(options.token ? { authorization: `Bearer ${options.token}` } : {}),
      ...options.headers,
      ...headersRecord(invokeOptions?.headers),
    };
    let response: Response;
    try {
      response = await doFetch(`${base}/invoke/${encodeURIComponent(cmd)}`, {
        method: "POST",
        headers,
        body: JSON.stringify(encoded.args ?? {}),
      });
    } catch (e) {
      for (const id of encoded.channels.keys()) channels.delete(id);
      throw ideError("unavailable", `backend unreachable: ${e instanceof Error ? e.message : String(e)}`);
    }
    const text = await response.text();
    let body: unknown;
    try {
      body = text ? JSON.parse(text) : undefined;
    } catch {
      body = undefined;
    }
    await drain(parseFrameCounts(response.headers.get(CHANNEL_FRAMES_HEADER)));
    // The command's reply ends its streams (later frames for these ids are dropped).
    for (const id of encoded.channels.keys()) channels.delete(id);
    const result = body as { status?: unknown; data?: unknown; error?: unknown } | undefined;
    if (result?.status === "ok") return (result.data ?? null) as T;
    if (result?.status === "error" && isIdeError(result.error)) throw result.error;
    if (isIdeError(body)) throw body;
    const kind: ErrorKind = STATUS_KIND[response.status] ?? (response.ok ? "protocol" : response.status >= 500 ? "internal" : "protocol");
    throw { kind, message: `${cmd}: HTTP ${response.status}${text ? `: ${text.slice(0, 200)}` : ""}` } satisfies IdeError;
  }

  return {
    name: "http",
    window,
    clientId,
    get connected() {
      return socket?.readyState === OPEN;
    },
    connect: () => open(),
    invoke,
    async listen(handler: EventHandler): Promise<Unlisten> {
      listeners.add(handler);
      try {
        await open();
      } catch {
        scheduleReconnect();
      }
      return () => {
        listeners.delete(handler);
      };
    },
    close() {
      closed = true;
      if (reconnectTimer) clearTimeout(reconnectTimer);
      reconnectTimer = null;
      const ws = socket;
      socket = null;
      opened = null;
      ws?.close(1000, "closed");
      listeners.clear();
      channels.clear();
    },
  };
}
