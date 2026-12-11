import { Channel, invoke } from "@tauri-apps/api/core";
import { callDesktop, type MediaSubscription, type SidecarMessage } from "@/platform/ipc";
import { isWebMode } from "@/platform/webBridge";

export interface MediaFrameMeta {
  seq: number;
  width: number;
  height: number;
}

export interface FrameMedia {
  subscribe(channel: string, cb: (bitmap: ImageBitmap, meta: MediaFrameMeta) => void): () => void;
}

type MediaPost = (message: object, transfer?: Transferable[]) => void;

function command<T>(name: string, args: Record<string, unknown>) {
  return isWebMode() ? invoke<T>(name, args) : callDesktop<T>(name, args);
}

export function postSidecarMessage(pluginId: string, view: string, data: SidecarMessage): Promise<void> {
  return command("plugin_sidecar_view_message", { pluginId, view, data });
}

export function parseMediaFrame(bytes: ArrayBuffer) {
  if (bytes.byteLength <= 9) throw new Error("Invalid media frame");
  const view = new DataView(bytes);
  const meta: MediaFrameMeta = {
    seq: view.getUint32(1),
    width: view.getUint16(5),
    height: view.getUint16(7),
  };
  if (view.getUint8(0) !== 0 || !meta.width || !meta.height) throw new Error("Invalid media frame header");
  return { meta, jpeg: new Uint8Array(bytes, 9) };
}

function deferred<T>() {
  let resolve!: (value: T | PromiseLike<T>) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

async function nextDesktop(id: string, signal: AbortSignal): Promise<ArrayBuffer> {
  const frame = deferred<ArrayBuffer>();
  const onFrame = new Channel<ArrayBuffer | number[]>((bytes) => {
    frame.resolve(bytes instanceof ArrayBuffer ? bytes : Uint8Array.from(bytes).buffer);
  });
  const abort = () => frame.reject(signal.reason);
  signal.addEventListener("abort", abort, { once: true });
  try {
    const [bytes] = await Promise.all([frame.promise, callDesktop("plugin_media_next", { id, onFrame })]);
    return bytes;
  } finally {
    signal.removeEventListener("abort", abort);
  }
}

function webSource(id: string, signal: AbortSignal) {
  const url = new URL("api/media", window.location.href);
  url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
  url.searchParams.set("ticket", id);
  const ws = new WebSocket(url);
  ws.binaryType = "arraybuffer";
  const ready = deferred<void>();
  let pending: ReturnType<typeof deferred<ArrayBuffer>> | null = null;
  const close = () => ws.close();
  const failed = () => {
    const error = new Error("Media connection closed");
    ready.reject(error);
    pending?.reject(error);
  };
  signal.addEventListener("abort", close, { once: true });
  ws.onopen = () => ready.resolve();
  ws.onerror = failed;
  ws.onclose = failed;
  ws.onmessage = (e) => {
    if (e.data instanceof ArrayBuffer) pending?.resolve(e.data);
    else pending?.reject(new Error("Expected a binary media frame"));
    pending = null;
  };
  return {
    close: () => {
      signal.removeEventListener("abort", close);
      close();
    },
    async next() {
      await ready.promise;
      signal.throwIfAborted();
      if (ws.readyState !== WebSocket.OPEN) throw new Error("Media connection closed");
      pending = deferred<ArrayBuffer>();
      ws.send("next");
      return pending.promise;
    },
  };
}

interface Consumer {
  channel: string;
  controller?: AbortController;
  ack?: { delivery: number; finish: () => void };
}

/** Acknowledges each bitmap at the frame boundary before requesting another JPEG. */
export function frameMediaBridge(frame: HTMLIFrameElement, pluginId: string, view: string, post: MediaPost) {
  const consumers = new Map<number, Consumer>();
  let delivery = 0;
  let intersecting = frame.getClientRects().length > 0;

  const stop = (consumer: Consumer) => {
    consumer.controller?.abort();
    consumer.controller = undefined;
  };
  const start = (id: number, consumer: Consumer) => {
    if (consumer.controller) return;
    const controller = new AbortController();
    const signal = controller.signal;
    consumer.controller = controller;
    const run = async () => {
      const sub = await command<MediaSubscription>("plugin_media_subscribe", {
        pluginId,
        view,
        channel: consumer.channel,
      });
      let socket: ReturnType<typeof webSource> | undefined;
      try {
        signal.throwIfAborted();
        if (isWebMode()) socket = webSource(sub.id, signal);
        while (!signal.aborted) {
          const bytes = await (socket ? socket.next() : nextDesktop(sub.id, signal));
          signal.throwIfAborted();
          const { meta, jpeg } = parseMediaFrame(bytes);
          const bitmap = await createImageBitmap(new Blob([jpeg], { type: "image/jpeg" }));
          if (signal.aborted) {
            bitmap.close();
            break;
          }
          const ack = deferred<void>();
          const receipt = { delivery: ++delivery, finish: () => ack.resolve() };
          consumer.ack = receipt;
          signal.addEventListener("abort", receipt.finish, { once: true });
          try {
            post({ media: id, delivery: receipt.delivery, bitmap, meta }, [bitmap]);
            await ack.promise;
          } catch (error) {
            bitmap.close();
            throw error;
          } finally {
            signal.removeEventListener("abort", receipt.finish);
            if (consumer.ack === receipt) consumer.ack = undefined;
          }
        }
      } finally {
        socket?.close();
        await command("plugin_media_unsubscribe", { id: sub.id }).catch(() => {});
      }
    };
    void run()
      .catch((error: unknown) => {
        if (!signal.aborted) console.warn(`plugin ${pluginId} media: ${String(error)}`);
      })
      .finally(() => {
        if (consumer.controller === controller) consumer.controller = undefined;
      });
  };

  const document = frame.ownerDocument;
  const update = () => {
    const visible =
      intersecting &&
      document.visibilityState !== "hidden" &&
      document.defaultView?.getComputedStyle(frame).visibility !== "hidden";
    for (const [id, consumer] of consumers) {
      if (visible) start(id, consumer);
      else stop(consumer);
    }
  };
  const observer =
    typeof IntersectionObserver === "undefined"
      ? null
      : new IntersectionObserver(([entry]) => {
          intersecting = entry?.isIntersecting ?? false;
          update();
        });
  observer?.observe(frame);
  document.addEventListener("visibilitychange", update);

  return {
    subscribe(id: unknown, channel: unknown) {
      if (
        typeof id !== "number" ||
        !Number.isSafeInteger(id) ||
        typeof channel !== "string" ||
        !/^[a-zA-Z0-9_.-]{1,64}$/.test(channel) ||
        consumers.size >= 16 ||
        consumers.has(id)
      )
        throw new Error("Invalid media subscription");
      consumers.set(id, { channel });
      update();
    },
    acknowledge(id: unknown, delivery: unknown) {
      if (typeof id !== "number") return;
      const receipt = consumers.get(id)?.ack;
      if (receipt && receipt.delivery === delivery) receipt.finish();
    },
    unsubscribe(id: unknown) {
      if (typeof id !== "number") return;
      const consumer = consumers.get(id);
      if (consumer) stop(consumer);
      consumers.delete(id);
    },
    close() {
      observer?.disconnect();
      document.removeEventListener("visibilitychange", update);
      for (const consumer of consumers.values()) stop(consumer);
      consumers.clear();
    },
  };
}
