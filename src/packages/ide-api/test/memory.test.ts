import assert from "node:assert/strict";
import { afterEach, test } from "node:test";
import {
  Channel,
  call,
  commands,
  emitLocalIdeEvent,
  ideEventsReady,
  IpcError,
  isCancelled,
  memoryTransport,
  nextRequestId,
  onIdeEvent,
  resetTransport,
  setInvokeRoute,
  setTransport,
  getTransport,
  type IdeEvent,
  type SearchEvent,
  type SearchQuery,
} from "../src/index.ts";

afterEach(() => {
  setInvokeRoute(null);
  resetTransport();
});

const query: SearchQuery = {
  pattern: "todo",
  isRegex: false,
  caseSensitive: false,
  wholeWord: false,
  include: [],
  exclude: [],
  scope: { kind: "project" },
  maxMatches: 0,
};

test("fallible commands resolve with Result; call unwraps it", async () => {
  const t = memoryTransport({
    fs_read_text: ({ path }) => (path === "/a.txt" ? "hello" : Promise.reject({ kind: "notFound", message: path })),
  });
  setTransport(t);
  assert.deepEqual(await commands.fsReadText("/a.txt"), { status: "ok", data: "hello" });
  assert.deepEqual(await commands.fsReadText("/b"), { status: "error", error: { kind: "notFound", message: "/b" } });
  await assert.rejects(call(commands.fsReadText("/b")), (e: unknown) => e instanceof IpcError && e.kind === "notFound");
});

test("positional arguments become the camelCase argument object", async () => {
  const t = memoryTransport({ doc_edit: () => 8, vcs_log: () => [], db_test: () => "PostgreSQL 17" });
  setTransport(t);
  assert.equal(await call(commands.docEdit(3, 7, { changes: [{ from: 0, to: 1, insert: "x" }] })), 8);
  await call(commands.vcsLog(null, { branch: null, path: null, author: null, text: null, skip: 0, limit: 10 }));
  await call(commands.dbTest({ driver: "postgres" }, null, "pw"));
  assert.deepEqual(t.calls[0], {
    cmd: "doc_edit",
    args: { doc: 3, baseVersion: 7, changes: { changes: [{ from: 0, to: 1, insert: "x" }] } },
  });
  assert.deepEqual(t.calls[1]!.args, {
    repo: null,
    query: { branch: null, path: null, author: null, text: null, skip: 0, limit: 10 },
  });
  assert.deepEqual(t.calls[2]!.args, { source: { driver: "postgres" }, password: null, sshSecret: "pw" });
});

test("thrown Errors and IdeError objects become error results", async () => {
  setTransport(
    memoryTransport({
      fs_delete: () => {
        throw { kind: "permissionDenied", message: "read-only" };
      },
      fs_create_dir: () => {
        throw new Error("boom");
      },
    }),
  );
  assert.deepEqual(await commands.fsDelete("/x"), { status: "error", error: { kind: "permissionDenied", message: "read-only" } });
  assert.deepEqual(await commands.fsCreateDir("/x"), { status: "error", error: { kind: "internal", message: "boom" } });
});

test("unknown commands fail unavailable", async () => {
  setTransport(memoryTransport({}));
  const r = await commands.vcsRoots();
  assert.equal(r.status, "error");
  assert.equal(r.status === "error" && r.error.kind, "unavailable");
});

test("infallible commands resolve with the value; void is null", async () => {
  setTransport(
    memoryTransport({
      app_info: () => ({ version: "0.1.0", platform: "macos", configDir: "/cfg" }),
      cancel_task: ({ id }) => id === 1,
      close_project: () => undefined,
      project_current: () => null,
    }),
  );
  assert.deepEqual(await commands.appInfo(), { version: "0.1.0", platform: "macos", configDir: "/cfg" });
  assert.equal(await commands.cancelTask(1), true);
  assert.equal(await commands.closeProject(), null);
  assert.equal(await commands.projectCurrent(), null);
});

test("an infallible command whose transport fails rejects with IpcError", async () => {
  setTransport(memoryTransport({}));
  await assert.rejects(commands.appInfo(), (e: unknown) => e instanceof IpcError && e.kind === "unavailable");
});

test("events: by type, '*' wildcard, unsubscribe", async () => {
  const t = memoryTransport({
    doc_save: ({ doc }, ctx) => {
      ctx.emit({ type: "docDirty", doc, dirty: false, version: 1 });
      return null;
    },
  });
  setTransport(t);
  const dirty: IdeEvent[] = [];
  const all: IdeEvent[] = [];
  const offDirty = onIdeEvent("docDirty", (e) => dirty.push(e));
  const offAll = onIdeEvent("*", (e) => all.push(e));
  await ideEventsReady();

  await call(commands.docSave(4));
  t.emit({ type: "vcsChanged", root: "/repo" });
  assert.deepEqual(dirty, [{ type: "docDirty", doc: 4, dirty: false, version: 1 }]);
  assert.deepEqual(
    all.map((e) => e.type),
    ["docDirty", "vcsChanged"],
  );

  offDirty();
  t.emit({ type: "docDirty", doc: 4, dirty: true, version: 2 });
  assert.equal(dirty.length, 1);
  assert.equal(all.length, 3);

  offAll();
  emitLocalIdeEvent({ type: "fsChanged", created: [], modified: ["/a"], removed: [] });
  assert.equal(all.length, 3);
});

test("emitLocalIdeEvent dispatches without a backend", () => {
  setTransport(memoryTransport());
  const seen: string[] = [];
  const off = onIdeEvent("diagnostics", (e) => seen.push(`${e.path}:${e.items.length}`));
  emitLocalIdeEvent({ type: "diagnostics", path: "/a.rs", source: "rust-analyzer", items: [] });
  off();
  assert.deepEqual(seen, ["/a.rs:0"]);
});

test("handlers move to a new transport", async () => {
  const a = memoryTransport();
  setTransport(a);
  const seen: string[] = [];
  const off = onIdeEvent("vcsChanged", (e) => seen.push(e.root));
  await ideEventsReady();
  const b = memoryTransport();
  setTransport(b);
  await ideEventsReady();
  a.emit({ type: "vcsChanged", root: "/old" });
  b.emit({ type: "vcsChanged", root: "/new" });
  off();
  assert.deepEqual(seen, ["/new"]);
});

test("search streams through a Channel and ends with done", async () => {
  setTransport(
    memoryTransport({
      search_start: async ({ request, query: q }, ctx) => {
        assert.equal(typeof request, "number");
        assert.deepEqual(ctx.request, request);
        const out = ctx.channel<SearchEvent>("onEvent");
        out.send({ type: "file", file: { path: "/a.ts", relPath: "a.ts", matches: [{ line: 0, text: q.pattern, ranges: [[0, 4]], textOffset: 0 }] } });
        out.send({ type: "file", file: { path: "/b.ts", relPath: "b.ts", matches: [] } });
        out.send({ type: "done", summary: { files: 2, matches: 1, limitHit: false, cancelled: false, elapsedMs: 1 } });
        return null;
      },
    }),
  );
  const events: SearchEvent[] = [];
  const onEvent = new Channel<SearchEvent>((e) => events.push(e));
  await call(commands.searchStart(nextRequestId(), query, onEvent));
  assert.deepEqual(
    events.map((e) => (e.type === "file" ? e.file.relPath : "done")),
    ["a.ts", "b.ts", "done"],
  );
});

test("cancel_request aborts a running request's signal", async () => {
  let started!: () => void;
  const running = new Promise<void>((r) => (started = r));
  setTransport(
    memoryTransport({
      search_start: (_args, ctx) =>
        new Promise((_resolve, reject) => {
          started();
          ctx.signal.addEventListener("abort", () => reject({ kind: "cancelled", message: "cancelled" }));
        }),
    }),
  );
  const id = nextRequestId();
  const search = call(commands.searchStart(id, query, new Channel()));
  await running;
  await commands.cancelRequest(id);
  await assert.rejects(search, (e: unknown) => isCancelled(e));
});

test("a cancel that arrives before the request starts it cancelled", async () => {
  const t = memoryTransport({
    search_start: (_args, ctx) => {
      ctx.signal.throwIfAborted();
      return null;
    },
  });
  setTransport(t);
  const id = nextRequestId();
  await commands.cancelRequest(id);
  assert.equal(t.requests.earlyCount, 1);
  const r = await commands.searchStart(id, query, new Channel());
  assert.deepEqual(r, { status: "error", error: { kind: "cancelled", message: "cancelled" } });
  // Only once.
  assert.deepEqual(await commands.searchStart(id, query, new Channel()), { status: "ok", data: null });
});

test("the invoke route takes commands it returns a promise for", async () => {
  const t = memoryTransport({ vcs_tags: () => ["local"] });
  setTransport(t);
  setInvokeRoute((cmd) => (cmd === "vcs_tags" ? Promise.resolve(["routed"]) : null));
  assert.deepEqual(await call(commands.vcsTags(null)), ["routed"]);
  setInvokeRoute(null);
  assert.deepEqual(await call(commands.vcsTags(null)), ["local"]);
  assert.equal(getTransport(), t);
});

test("without a transport, commands fail unavailable outside Tauri", async () => {
  resetTransport();
  const r = await commands.dbSources();
  assert.equal(r.status === "error" && r.error.kind, "unavailable");
  assert.equal(getTransport().name, "none");
});
