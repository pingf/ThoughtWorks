import assert from "node:assert/strict";
import { after, afterEach, before, test } from "node:test";
import {
  call,
  Channel,
  commands,
  httpTransport,
  ideEventsReady,
  IpcError,
  onIdeEvent,
  resetTransport,
  setTransport,
  type HttpTransport,
  type IdeEvent,
  type SearchEvent,
  type WebSocketCtor,
  type WebSocketLike,
} from "../src/index.ts";
import { startServer, type InvokeRequest, type TestServer } from "./helpers/server.ts";

let server: TestServer;
let transport: HttpTransport | null = null;

const ok = (data: unknown) => ({ status: 200, body: { status: "ok", data } });
const err = (status: number, kind: string, message: string) => ({ status, body: { status: "error", error: { kind, message } } });

before(async () => {
  server = await startServer(async (req: InvokeRequest, send) => {
    switch (req.cmd) {
      case "fs_read_text":
        return req.args.path === "/missing" ? err(404, "notFound", "no such file") : ok(`text of ${String(req.args.path)}`);
      case "vcs_branch_info":
        return ok({ head: "main", headCommit: "abc", upstream: null, ahead: 0, behind: 0, operation: null });
      case "close_project":
        return ok(null);
      case "doc_edit":
        return err(409, "outOfSync", "base 1, document at 2");
      case "doc_save":
        // HTTP status says 500 but the body is authoritative.
        return { status: 500, body: { status: "ok", data: null } };
      case "db_connect":
        return { status: 502, body: "<html>bad gateway</html>" };
      case "search_start": {
        send.event({ type: "task", id: 1, title: "Searching", message: null, fraction: null, done: false, cancellable: true });
        for (const rel of ["a.ts", "b.ts"]) {
          send.channel("onEvent", { type: "file", file: { path: `/p/${rel}`, relPath: rel, matches: [] } });
        }
        send.channel("onEvent", { type: "done", summary: { files: 2, matches: 0, limitHit: false, cancelled: false, elapsedMs: 3 } });
        return ok(null);
      }
      default:
        return err(501, "unavailable", `command ${req.cmd} is not available`);
    }
  });
});

after(async () => {
  await server.close();
});

afterEach(() => {
  transport?.close();
  transport = null;
  resetTransport();
});

function make(extra: Partial<Parameters<typeof httpTransport>[0]> = {}): HttpTransport {
  transport = httpTransport({ baseUrl: server.url, window: "project-2", reconnectBaseMs: 20, reconnectMaxMs: 50, ...extra });
  setTransport(transport);
  return transport;
}

const last = () => server.requests[server.requests.length - 1]!;

test("POST /invoke/{cmd} with the argument object, window and client headers", async () => {
  const t = make({ headers: { "x-extra": "1" }, token: "secret" });
  assert.equal(await call(commands.fsReadText("/a.txt")), "text of /a.txt");
  const req = last();
  assert.equal(req.cmd, "fs_read_text");
  assert.deepEqual(req.args, { path: "/a.txt" });
  assert.equal(req.headers["x-ide-window"], "project-2");
  assert.equal(req.headers["x-ide-client"], t.clientId);
  assert.equal(req.headers["content-type"], "application/json");
  assert.equal(req.headers["authorization"], "Bearer secret");
  assert.equal(req.headers["x-extra"], "1");
});

test("null arguments are sent, no-argument commands send {}", async () => {
  make();
  await call(commands.vcsBranchInfo(null));
  assert.deepEqual(last().args, { repo: null });
  assert.equal(await commands.closeProject(), null);
  assert.deepEqual(last().args, {});
});

test("error bodies map to error results; the body wins over the status", async () => {
  make();
  assert.deepEqual(await commands.fsReadText("/missing"), { status: "error", error: { kind: "notFound", message: "no such file" } });
  await assert.rejects(call(commands.docEdit(1, 1, { changes: [] })), (e: unknown) => e instanceof IpcError && e.kind === "outOfSync");
  assert.deepEqual(await commands.docSave(1), { status: "ok", data: null });
});

test("a non-JSON reply maps the status to a kind", async () => {
  make();
  const r = await commands.dbConnect("pg");
  assert.equal(r.status, "error");
  assert.equal(r.status === "error" && r.error.kind, "unavailable");
});

test("an unreachable backend is unavailable", async () => {
  transport = httpTransport({ baseUrl: "http://127.0.0.1:9/ide", fetch: () => Promise.reject(new TypeError("fetch failed")) });
  setTransport(transport);
  const r = await commands.vcsRoots();
  assert.equal(r.status === "error" && r.error.kind, "unavailable");
});

test("channels are sent as {$channel: id} and their frames arrive over the socket before the reply resolves", async () => {
  make();
  const events: SearchEvent[] = [];
  const bus: IdeEvent[] = [];
  const off = onIdeEvent("task", (e) => bus.push(e));
  const onEvent = new Channel<SearchEvent>((e) => events.push(e));
  await call(
    commands.searchStart(
      77,
      { pattern: "x", isRegex: false, caseSensitive: false, wholeWord: false, include: [], exclude: [], scope: { kind: "project" }, maxMatches: 0 },
      onEvent,
    ),
  );
  off();
  const args = last().args;
  assert.equal(args.request, 77);
  assert.deepEqual(Object.keys(args.onEvent as object), ["$channel"]);
  assert.equal(typeof (args.onEvent as { $channel: unknown }).$channel, "number");
  assert.deepEqual(
    events.map((e) => (e.type === "file" ? e.file.relPath : "done")),
    ["a.ts", "b.ts", "done"],
  );
  assert.equal(bus.length, 1);
  const sock = server.sockets[server.sockets.length - 1]!;
  assert.equal(sock.window, "project-2");
});

test("WebSocket events reach onIdeEvent with ?window= and ?token=", async () => {
  make({ token: "tok" });
  const seen: string[] = [];
  const off = onIdeEvent("vcsChanged", (e) => seen.push(e.root));
  const before = server.sockets.length;
  await ideEventsReady();
  await server.waitForSockets(before + 1);
  const sock = server.sockets[server.sockets.length - 1]!;
  assert.equal(sock.window, "project-2");
  assert.equal(sock.token, "tok");
  server.broadcast({ type: "vcsChanged", root: "/repo" }, "project-2");
  await waitFor(() => seen.length === 1);
  off();
  assert.deepEqual(seen, ["/repo"]);
});

test("reconnects with backoff and emits ide-api:reconnected", async () => {
  const t = make();
  const reconnects: IdeEvent[] = [];
  const off = onIdeEvent("ide-api:reconnected", (e) => reconnects.push(e));
  await ideEventsReady();
  assert.equal(t.connected, true);
  const count = server.sockets.length;
  server.dropSockets();
  await server.waitForSockets(count + 1);
  await waitFor(() => reconnects.length === 1);
  off();
  assert.equal(t.connected, true);
  assert.equal(reconnects[0]!.type, "ide-api:reconnected");
});

test("injected WebSocket: event and channel frames, exponential backoff", async () => {
  const sockets: FakeSocket[] = [];
  const delays: number[] = [];
  class FakeSocket implements WebSocketLike {
    readyState = 0;
    onopen: ((ev: unknown) => void) | null = null;
    onmessage: ((ev: { data: unknown }) => void) | null = null;
    onclose: ((ev: unknown) => void) | null = null;
    onerror: ((ev: unknown) => void) | null = null;
    readonly url: string;
    constructor(url: string) {
      this.url = url;
      sockets.push(this);
    }
    open() {
      this.readyState = 1;
      this.onopen?.({});
    }
    fail() {
      this.readyState = 3;
      this.onerror?.({});
      this.onclose?.({});
    }
    close() {
      this.readyState = 3;
    }
  }
  const realSetTimeout = globalThis.setTimeout;
  // Record reconnect delays, run them immediately.
  const fakeSetTimeout = ((fn: () => void, ms?: number) => {
    delays.push(ms ?? 0);
    return realSetTimeout(fn, 0);
  }) as typeof setTimeout;
  globalThis.setTimeout = fakeSetTimeout;
  try {
    const t = httpTransport({
      baseUrl: "https://ide.example/api/",
      window: "main",
      WebSocket: FakeSocket as unknown as WebSocketCtor,
      fetch: () => Promise.reject(new Error("unused")),
      reconnectBaseMs: 100,
      reconnectMaxMs: 1000,
    });
    const got: IdeEvent[] = [];
    const ready = t.listen((e) => got.push(e));
    assert.equal(sockets.length, 1);
    const url = new URL(sockets[0]!.url);
    assert.equal(url.protocol, "wss:");
    assert.equal(url.pathname, "/api/events");
    assert.equal(url.searchParams.get("window"), "main");
    sockets[0]!.open();
    await ready;
    sockets[0]!.onmessage!({ data: JSON.stringify({ kind: "event", event: { type: "docDirty", doc: 1, dirty: true, version: 1 } }) });
    sockets[0]!.onmessage!({ data: "not json" });
    sockets[0]!.onmessage!({ data: JSON.stringify({ kind: "channel", id: 999, data: 1 }) });
    assert.deepEqual(got, [{ type: "docDirty", doc: 1, dirty: true, version: 1 }]);

    // Three failed reconnects, then success.
    sockets[0]!.fail();
    for (let i = 1; i <= 3; i++) {
      await waitFor(() => sockets.length === i + 1, realSetTimeout);
      sockets[i]!.fail();
    }
    await waitFor(() => sockets.length === 5, realSetTimeout);
    sockets[4]!.open();
    await waitFor(() => got.length === 2, realSetTimeout);
    assert.deepEqual(got[1], { type: "ide-api:reconnected", attempt: 4 });
    const backoff = delays.filter((d) => d > 0);
    assert.equal(backoff.length, 4);
    // 100, 200, 400, 800 (±25% jitter), capped at 1000.
    [100, 200, 400, 800].forEach((base, i) => {
      assert.ok(backoff[i]! >= base * 0.75 && backoff[i]! <= Math.min(1000, base) * 1.25, `delay ${i}: ${backoff[i]}`);
    });
    t.close();
  } finally {
    globalThis.setTimeout = realSetTimeout;
  }
});

async function waitFor(cond: () => boolean, timer: typeof setTimeout = setTimeout, ms = 2000) {
  const end = Date.now() + ms;
  while (!cond()) {
    if (Date.now() > end) throw new Error("timed out");
    await new Promise((r) => timer(r, 5));
  }
}
