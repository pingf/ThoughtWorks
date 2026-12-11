/**
 * A minimal JS stand-in for the salvo backend the HTTP transport talks to:
 * `POST /invoke/{cmd}` and a `GET /events` WebSocket (RFC 6455 server side,
 * text frames only, written by hand on `node:http` `upgrade`).
 */
import { createHash } from "node:crypto";
import { createServer, type IncomingMessage, type Server } from "node:http";
import type { AddressInfo, Socket } from "node:net";

export interface InvokeRequest {
  cmd: string;
  args: Record<string, unknown>;
  headers: IncomingMessage["headers"];
}

export interface Sender {
  /** Sends a `channel` frame to the page that made the call. */
  channel(name: string, data: unknown): void;
  event(event: unknown): void;
}

export type Reply = { status: number; body: unknown; headers?: Record<string, string> };
export type Route = (req: InvokeRequest, send: Sender) => Reply | Promise<Reply>;

export interface TestServer {
  url: string;
  requests: InvokeRequest[];
  sockets: Array<{ socket: Socket; window: string | null; client: string | null; token: string | null }>;
  /** Sends an event frame to every socket (optionally of one window). */
  broadcast(event: unknown, window?: string): void;
  /** Drops every WebSocket connection (simulates a backend restart). */
  dropSockets(): void;
  waitForSockets(n: number): Promise<void>;
  close(): Promise<void>;
}

const GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

function frame(text: string): Buffer {
  const payload = Buffer.from(text, "utf8");
  const len = payload.length;
  let header: Buffer;
  if (len < 126) {
    header = Buffer.from([0x81, len]);
  } else if (len < 65536) {
    header = Buffer.alloc(4);
    header[0] = 0x81;
    header[1] = 126;
    header.writeUInt16BE(len, 2);
  } else {
    header = Buffer.alloc(10);
    header[0] = 0x81;
    header[1] = 127;
    header.writeBigUInt64BE(BigInt(len), 2);
  }
  return Buffer.concat([header, payload]);
}

export async function startServer(route: Route): Promise<TestServer> {
  const requests: InvokeRequest[] = [];
  const sockets: TestServer["sockets"] = [];
  let socketWaiters: Array<() => void> = [];

  const sendTo = (client: string | null, text: string) => {
    for (const s of sockets) if (s.client === client && !s.socket.destroyed) s.socket.write(frame(text));
  };

  const server: Server = createServer((req, res) => {
    const match = /^\/ide\/invoke\/([^/?]+)/.exec(req.url ?? "");
    if (req.method !== "POST" || !match) {
      res.writeHead(404).end();
      return;
    }
    const chunks: Buffer[] = [];
    req.on("data", (c: Buffer) => chunks.push(c));
    req.on("end", async () => {
      const args = JSON.parse(Buffer.concat(chunks).toString("utf8") || "{}") as Record<string, unknown>;
      const call: InvokeRequest = { cmd: decodeURIComponent(match[1]!), args, headers: req.headers };
      requests.push(call);
      const client = (req.headers["x-ide-client"] as string | undefined) ?? null;
      const counts = new Map<number, number>();
      const send: Sender = {
        channel(name, data) {
          const id = (args[name] as { $channel: number }).$channel;
          counts.set(id, (counts.get(id) ?? 0) + 1);
          sendTo(client, JSON.stringify({ kind: "channel", id, data }));
        },
        event(event) {
          sendTo(client, JSON.stringify({ kind: "event", event }));
        },
      };
      try {
        const reply = await route(call, send);
        const headers: Record<string, string> = { "content-type": "application/json", ...reply.headers };
        if (counts.size) headers["x-ide-channel-frames"] = [...counts].map(([id, n]) => `${id}=${n}`).join(",");
        res.writeHead(reply.status, headers).end(typeof reply.body === "string" ? reply.body : JSON.stringify(reply.body));
      } catch (e) {
        res.writeHead(500).end(String(e));
      }
    });
  });

  server.on("upgrade", (req: IncomingMessage, socket: Socket) => {
    const url = new URL(req.url ?? "/", "http://x");
    if (url.pathname !== "/ide/events") {
      socket.destroy();
      return;
    }
    const accept = createHash("sha1")
      .update(`${req.headers["sec-websocket-key"] as string}${GUID}`)
      .digest("base64");
    socket.write(
      "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n" +
        `Sec-WebSocket-Accept: ${accept}\r\n\r\n`,
    );
    // Client frames (close, pong) are ignored; a close frame from the client just ends the socket.
    socket.on("data", (b: Buffer) => {
      if ((b[0]! & 0x0f) === 0x8) socket.end(Buffer.from([0x88, 0]));
    });
    socket.on("error", () => {});
    sockets.push({
      socket,
      window: url.searchParams.get("window"),
      client: url.searchParams.get("client"),
      token: url.searchParams.get("token"),
    });
    const waiters = socketWaiters;
    socketWaiters = [];
    waiters.forEach((w) => w());
  });

  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address() as AddressInfo;

  return {
    url: `http://127.0.0.1:${port}/ide`,
    requests,
    sockets,
    broadcast(event, window) {
      for (const s of sockets) {
        if (!s.socket.destroyed && (window === undefined || s.window === window)) {
          s.socket.write(frame(JSON.stringify({ kind: "event", event })));
        }
      }
    },
    dropSockets() {
      for (const s of sockets) s.socket.destroy();
    },
    async waitForSockets(n) {
      while (sockets.length < n) await new Promise<void>((r) => socketWaiters.push(r));
    },
    async close() {
      for (const s of sockets) s.socket.destroy();
      server.closeAllConnections();
      await new Promise<void>((r) => server.close(() => r()));
    },
  };
}
