import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  PersistentStateCache,
  PersistentStateRouter,
  persistentScope,
  persistentScopeKey,
  type StateTransport,
  type UiStateChanged,
  type UiStateEntry,
  type UiStateSnapshot,
} from "./persistentState";

function deferred<T>() {
  // The app's ES2023 library target does not expose Promise.withResolvers.
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}
const entry = (key: string, value: string | null): UiStateEntry => ({ scope: persistentScope(key), key, value });
const snapshot = (entries: UiStateEntry[] = [], revision = 0): UiStateSnapshot => ({ storeId: "test-db", entries, revision, persistent: true, imported: true });
function backend(initial: UiStateEntry[] = []) {
  const saved = new Map(initial.map((value) => [value.key, value]));
  let revision = 0;
  let listener: (event: UiStateChanged) => void = () => {};
  const transport: StateTransport = {
    read: vi.fn(async () => snapshot([...saved.values()], revision)),
    write: vi.fn(async (entries) => {
      for (const value of entries) {
        if (value.value === null) saved.delete(value.key);
        else saved.set(value.key, value);
      }
      return snapshot(entries, ++revision);
    }),
    import: vi.fn(async (entries) => {
      for (const value of entries) if (!saved.has(value.key)) saved.set(value.key, value);
      return snapshot([...saved.values()], ++revision);
    }),
    subscribe: vi.fn(async (next) => {
      listener = next;
      return () => { listener = () => {}; };
    }),
  };
  return { transport, emit: (entries: UiStateEntry[], at: number, storeId = "test-db") => listener({ storeId, entries, revision: at, origin: "other-window" }) };
}

beforeEach(() => { vi.useFakeTimers(); localStorage.clear(); });
afterEach(() => { vi.useRealTimers(); localStorage.clear(); });

describe("durable UI state cache", () => {
  it("hydrates synchronous reads before activation and batches all changes after 100 ms", async () => {
    const server = backend([entry("thoughtworks.theme", "dark")]);
    const cache = new PersistentStateCache();
    await cache.bootstrap({ transport: server.transport });
    expect(cache.getItem("thoughtworks.theme")).toBe("dark");
    cache.setItem("thoughtworks.one", "1");
    cache.setItem("thoughtworks.one", "2");
    cache.setItem("thoughtworks.two", "3");
    await vi.advanceTimersByTimeAsync(99);
    expect(server.transport.write).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(1);
    expect(server.transport.write).toHaveBeenCalledTimes(1);
    expect(vi.mocked(server.transport.write).mock.calls[0]![0]).toEqual([entry("thoughtworks.one", "2"), entry("thoughtworks.two", "3")]);
    const restarted = new PersistentStateCache();
    await restarted.bootstrap({ transport: server.transport });
    expect(restarted.getItem("thoughtworks.one")).toBe("2");
  });

  it("removes legacy keys only after durable import acknowledgement and keeps only boot mirrors", async () => {
    localStorage.setItem("thoughtworks.theme", "dark");
    localStorage.setItem("thoughtworks.pluginTheme", "plugin");
    localStorage.setItem("thoughtworks.bookmarks.v1:/p", "[]");
    localStorage.setItem("other-app", "keep");
    const ack = deferred<UiStateSnapshot>();
    const server = backend();
    vi.mocked(server.transport.read).mockResolvedValue({ ...snapshot(), imported: false });
    vi.mocked(server.transport.import).mockImplementation(() => ack.promise);
    const cache = new PersistentStateCache();
    const boot = cache.bootstrap({ transport: server.transport, legacy: localStorage });
    await vi.waitFor(() => expect(server.transport.import).toHaveBeenCalledTimes(1));
    expect(localStorage.getItem("thoughtworks.bookmarks.v1:/p")).toBe("[]");
    ack.resolve(snapshot(vi.mocked(server.transport.import).mock.calls[0]![0], 1));
    await boot;
    expect(localStorage.getItem("thoughtworks.bookmarks.v1:/p")).toBeNull();
    expect(localStorage.getItem("thoughtworks.theme")).toBe("dark");
    expect(localStorage.getItem("thoughtworks.pluginTheme")).toBe("plugin");
    expect(localStorage.getItem("other-app")).toBe("keep");
    cache.setItem("thoughtworks.window", "new");
    cache.setItem("thoughtworks.theme", "light");
    expect(localStorage.getItem("thoughtworks.window")).toBeNull();
    expect(localStorage.getItem("thoughtworks.theme")).toBe("light");
    await cache.flush();
  });

  it("retains changed legacy values and never imports twice", async () => {
    const key = "thoughtworks.preferences";
    localStorage.setItem(key, "before");
    const ack = deferred<UiStateSnapshot>();
    const server = backend();
    vi.mocked(server.transport.read).mockResolvedValue({ ...snapshot(), imported: false });
    vi.mocked(server.transport.import).mockImplementation(() => ack.promise);
    const cache = new PersistentStateCache();
    const boot = cache.bootstrap({ transport: server.transport, legacy: localStorage });
    await vi.waitFor(() => expect(server.transport.import).toHaveBeenCalled());
    localStorage.setItem(key, "changed elsewhere");
    ack.resolve(snapshot([entry(key, "before")], 1));
    await boot;
    expect(localStorage.getItem(key)).toBe("changed elsewhere");
    vi.mocked(server.transport.read).mockResolvedValue(snapshot([entry(key, "before")], 1));
    await new PersistentStateCache().bootstrap({ transport: server.transport, legacy: localStorage });
    expect(server.transport.import).toHaveBeenCalledTimes(1);
    expect(localStorage.getItem(key)).toBe("changed elsewhere");
  });

  it("retains source and reports rejected imports without disabling synchronous reads", async () => {
    localStorage.setItem("thoughtworks.saved", "original");
    const server = backend();
    vi.mocked(server.transport.read).mockResolvedValue({ ...snapshot(), imported: false });
    vi.mocked(server.transport.import).mockRejectedValue(new Error("disk full"));
    const notify = vi.fn();
    const cache = new PersistentStateCache();
    await cache.bootstrap({ transport: server.transport, legacy: localStorage, notify });
    expect(localStorage.getItem("thoughtworks.saved")).toBe("original");
    expect(cache.getItem("thoughtworks.saved")).toBe("original");
    expect(cache.mode).toBe("failed");
    expect(notify).toHaveBeenCalledWith(expect.objectContaining({ level: "error", title: "UI state could not be loaded" }));
  });

  it("replays events received while the snapshot is loading and rejects stale events per key", async () => {
    const read = deferred<UiStateSnapshot>();
    const server = backend();
    vi.mocked(server.transport.read).mockImplementation(() => read.promise);
    const cache = new PersistentStateCache();
    const changes = vi.fn();
    cache.subscribe(changes);
    const boot = cache.bootstrap({ transport: server.transport });
    await vi.waitFor(() => expect(server.transport.read).toHaveBeenCalled());
    server.emit([entry("thoughtworks.a", "new")], 3);
    read.resolve(snapshot([entry("thoughtworks.a", "old")], 1));
    await boot;
    server.emit([entry("thoughtworks.a", "stale"), entry("thoughtworks.b", "independent")], 2);
    expect(cache.getItem("thoughtworks.a")).toBe("new");
    expect(cache.getItem("thoughtworks.b")).toBe("independent");
    expect(changes).toHaveBeenCalledWith({ key: "thoughtworks.a", oldValue: "old", newValue: "new" });
  });

  it("flush waits for edits made during an in-flight write and never applies an older echo", async () => {
    const server = backend();
    const first = deferred<UiStateSnapshot>();
    vi.mocked(server.transport.write).mockImplementationOnce(() => first.promise);
    const cache = new PersistentStateCache();
    await cache.bootstrap({ transport: server.transport });
    cache.setItem("thoughtworks.a", "first");
    const flush = cache.flush();
    await vi.waitFor(() => expect(server.transport.write).toHaveBeenCalledTimes(1));
    cache.setItem("thoughtworks.a", "second");
    server.emit([entry("thoughtworks.a", "remote older")], 1);
    first.resolve(snapshot([entry("thoughtworks.a", "first")], 2));
    await flush;
    expect(cache.getItem("thoughtworks.a")).toBe("second");
    expect(server.transport.write).toHaveBeenCalledTimes(2);
    expect(vi.mocked(server.transport.write).mock.calls[1]![0]).toEqual([entry("thoughtworks.a", "second")]);
  });

  it("retains a failed batch for retry and applies a newer remote write after acknowledgement", async () => {
    const server = backend();
    const ack = deferred<UiStateSnapshot>();
    vi.mocked(server.transport.write).mockRejectedValueOnce(new Error("disk full")).mockImplementationOnce(() => ack.promise);
    const notify = vi.fn();
    const cache = new PersistentStateCache();
    await cache.bootstrap({ transport: server.transport, notify });
    cache.setItem("thoughtworks.a", "local");
    await expect(cache.flush()).rejects.toThrow("disk full");
    expect(cache.getItem("thoughtworks.a")).toBe("local");
    expect(notify).toHaveBeenCalledWith(expect.objectContaining({ level: "error", title: "UI state could not be saved" }));
    const retry = cache.flush();
    await vi.waitFor(() => expect(server.transport.write).toHaveBeenCalledTimes(2));
    server.emit([entry("thoughtworks.a", "newer remote")], 3);
    ack.resolve(snapshot([entry("thoughtworks.a", "local")], 2));
    await retry;
    expect(cache.getItem("thoughtworks.a")).toBe("newer remote");
  });

  it("uses explicit memory-only mode for unsupported remote servers without importing local preferences", async () => {
    localStorage.setItem("thoughtworks.private", "desktop");
    const server = backend();
    vi.mocked(server.transport.read).mockRejectedValue({ kind: "unavailable" });
    const notify = vi.fn();
    const cache = new PersistentStateCache();
    await cache.bootstrap({ transport: server.transport, remote: true, legacy: localStorage, notify });
    expect(cache.mode).toBe("memory");
    expect(cache.getItem("thoughtworks.private")).toBeNull();
    cache.setItem("thoughtworks.remote", "temporary");
    await cache.flush();
    expect(cache.getItem("thoughtworks.remote")).toBe("temporary");
    expect(server.transport.write).not.toHaveBeenCalled();
    expect(server.transport.import).not.toHaveBeenCalled();
    expect(localStorage.getItem("thoughtworks.private")).toBe("desktop");
    expect(notify).toHaveBeenCalledWith(expect.objectContaining({ level: "warning", title: "Remote UI state is temporary" }));
  });

  it("does not delete a legacy source when the backend is in memory", async () => {
    localStorage.setItem("thoughtworks.saved", "original");
    const server = backend();
    vi.mocked(server.transport.read).mockResolvedValue({ ...snapshot(), imported: false, persistent: false });
    const cache = new PersistentStateCache();
    await cache.bootstrap({ transport: server.transport, legacy: localStorage });
    expect(localStorage.getItem("thoughtworks.saved")).toBe("original");
    expect(server.transport.import).not.toHaveBeenCalled();
    expect(cache.mode).toBe("memory");
  });
});

describe("durable UI scopes", () => {
  it("keeps global, project, repository and file owners distinct", () => {
    expect(persistentScope("thoughtworks.theme")).toBe("global");
    expect(persistentScope("thoughtworks.editorSession.v1:<lightEdit>")).toBe("global");
    expect(persistentScope("thoughtworks.editorSession.v1:/p")).toBe(`project:${persistentScopeKey("/p")}`);
    expect(persistentScope("thoughtworks.vcs.logBranches:/p/repo")).toBe(`repo:${persistentScopeKey("/p/repo")}`);
    expect(persistentScope("thoughtworks.notebook.python:/p/file.ipynb")).toBe(`file:${persistentScopeKey("/p/file.ipynb")}`);
    expect(persistentScope("thoughtworks.vcs.logRecent.v1:/p:author")).toBe(`project:${persistentScopeKey("/p")}`);
    expect(persistentScope("thoughtworks.editorSession.v1:C:\\p")).toBe(persistentScope("thoughtworks.editorSession.v1:C:/p"));
    expect(persistentScopeKey("hello")).toBe("a430d84680aabd0b");
  });
});

describe("client globals and remote context isolation", () => {
  it("keeps client globals local while hiding local project state from unsupported remote hosts", async () => {
    const key = "thoughtworks.editorSession.v1:/same-root";
    const local = backend([entry("thoughtworks.remote.recent", "client recents"), entry(key, "local session")]);
    const remote = backend();
    vi.mocked(remote.transport.read).mockRejectedValue({ kind: "unavailable" });
    const state = new PersistentStateRouter();
    await state.local.bootstrap({ transport: local.transport });
    const selected = state.select("host-A", true);
    await selected.bootstrap({ transport: remote.transport, remote: true });
    expect(state.getItem("thoughtworks.remote.recent")).toBe("client recents");
    expect(state.getItem(key)).toBeNull();
    state.setItem("thoughtworks.remote.recent", "updated recents");
    state.setItem(key, "remote temporary session");
    await state.flush();
    expect(vi.mocked(local.transport.write).mock.calls[0]![0]).toEqual([entry("thoughtworks.remote.recent", "updated recents")]);
    expect(remote.transport.write).not.toHaveBeenCalled();
    state.select("local", false);
    expect(state.getItem(key)).toBe("local session");
  });

  it("retains writes arriving during a connection switch and saves them only after reconnecting to their host", async () => {
    const key = "thoughtworks.editorSession.v1:/same-root";
    const first = backend();
    const second = backend();
    const state = new PersistentStateRouter();
    await state.local.bootstrap({ transport: backend().transport });
    const old = state.select("host-A", true);
    await old.bootstrap({ transport: first.transport, remote: true });
    state.setItem(key, "before switch");
    await state.prepareTransition();
    state.setItem(key, "late old-host write");
    const next = state.select("host-B", true);
    await next.bootstrap({ transport: second.transport, remote: true });
    expect(state.getItem(key)).toBeNull();
    await expect(state.flush()).rejects.toThrow("previous remote connection");
    expect(second.transport.write).not.toHaveBeenCalled();
    const restored = state.select("host-A", true);
    await restored.bootstrap({ transport: first.transport, remote: true });
    expect(state.getItem(key)).toBe("late old-host write");
    await state.flush();
    expect(vi.mocked(first.transport.write).mock.calls.at(-1)?.[0]).toEqual([entry(key, "late old-host write")]);
  });

  it("ignores events from another database even when keys and revisions overlap", async () => {
    const key = "thoughtworks.editorSession.v1:/p";
    const server = backend([entry(key, "ours")]);
    const cache = new PersistentStateCache();
    await cache.bootstrap({ transport: server.transport });
    server.emit([entry(key, "another host")], 100, "other-database");
    expect(cache.getItem(key)).toBe("ours");
    server.emit([entry(key, "our new value")], 1);
    expect(cache.getItem(key)).toBe("our new value");
  });
});

it("uses a fresh revision baseline after reconnecting to a host", async () => {
  const key = "thoughtworks.editorSession.v1:/p";
  const server = backend();
  const cache = new PersistentStateCache();
  await cache.bootstrap({ transport: server.transport });
  cache.setItem(key, "our first edit");
  await cache.flush();
  cache.suspend();
  vi.mocked(server.transport.read).mockResolvedValue(snapshot([entry(key, "newer server snapshot")], 10));
  await cache.bootstrap({ transport: server.transport, remote: true });
  server.emit([entry(key, "delayed old event")], 3);
  expect(cache.getItem(key)).toBe("newer server snapshot");
});
