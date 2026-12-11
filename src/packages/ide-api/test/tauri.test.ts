import assert from "node:assert/strict";
import { afterEach, test } from "node:test";
import { Channel, call, commands, ideEventsReady, isTauri, onIdeEvent, resetTransport, setTransport, tauriTransport, type IdeEvent } from "../src/index.ts";

afterEach(() => resetTransport());

class FakeTauriChannel<T> {
  static last: FakeTauriChannel<unknown> | null = null;
  id = 99;
  onmessage: (v: T) => void;
  constructor(onmessage: (v: T) => void = () => {}) {
    this.onmessage = onmessage;
    FakeTauriChannel.last = this as FakeTauriChannel<unknown>;
  }
  toJSON() {
    return `__CHANNEL__:${this.id}`;
  }
}

test("tauriTransport: invoke passes args through, bridges our Channel to Tauri's, keeps plain rejections", async () => {
  const invoked: Array<{ cmd: string; args: unknown }> = [];
  const listeners: Array<{ event: string; cb: (e: { payload: IdeEvent }) => void }> = [];
  const core = {
    invoke: async (cmd: string, args?: unknown) => {
      invoked.push({ cmd, args });
      if (cmd === "fs_read_text") throw { kind: "notFound", message: "x" };
      if (cmd === "search_start") {
        (args as { onEvent: FakeTauriChannel<unknown> }).onEvent.onmessage({ type: "done" });
      }
      return null;
    },
    Channel: FakeTauriChannel,
  };
  const webviewWindow = {
    getCurrentWebviewWindow: () => ({
      listen: async (event: string, cb: (e: { payload: IdeEvent }) => void) => {
        listeners.push({ event, cb });
        return () => {};
      },
    }),
  };
  setTransport(tauriTransport({ core: core as never, webviewWindow: webviewWindow as never }));

  assert.deepEqual(await commands.fsReadText("/a"), { status: "error", error: { kind: "notFound", message: "x" } });
  assert.deepEqual(invoked[0], { cmd: "fs_read_text", args: { path: "/a" } });

  const got: unknown[] = [];
  const ours = new Channel<unknown>((v) => got.push(v));
  await call(commands.searchStart(5, {} as never, ours));
  const sent = invoked[1]!.args as { onEvent: unknown; request: number };
  assert.equal(sent.request, 5);
  assert.ok(sent.onEvent instanceof FakeTauriChannel, "a real Tauri channel crosses the IPC");
  assert.deepEqual(got, [{ type: "done" }]);

  const seen: string[] = [];
  const off = onIdeEvent("vcsChanged", (e) => seen.push(e.root));
  await ideEventsReady();
  assert.equal(listeners[0]!.event, "ide://event");
  listeners[0]!.cb({ payload: { type: "vcsChanged", root: "/r" } });
  off();
  assert.deepEqual(seen, ["/r"]);
});

test("isTauri looks for __TAURI_INTERNALS__ on window", () => {
  assert.equal(isTauri(), false);
  const g = globalThis as { window?: unknown };
  g.window = { __TAURI_INTERNALS__: {} };
  try {
    assert.equal(isTauri(), true);
  } finally {
    delete g.window;
  }
});
