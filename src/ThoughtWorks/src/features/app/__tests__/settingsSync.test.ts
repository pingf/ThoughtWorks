import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const listeners = new Map<string, () => void>();
const settingsSyncNow = vi.fn();
const settingsSyncHasLocalChanges = vi.fn();
const pluginMarket = vi.fn();
const pickItems = vi.fn();

vi.mock("@/platform/ipc", async (orig) => {
  const actual = await orig<typeof import("@/platform/ipc")>();
  return {
    ...actual,
    isTauri: () => true,
    onIdeEvent: (type: string, handler: () => void) => {
      listeners.set(type, handler);
      return () => listeners.delete(type);
    },
    commands: {
      ...actual.commands,
      settingsSyncNow,
      settingsSyncHasLocalChanges,
      pluginMarket,
      pluginList: () => Promise.resolve({ status: "ok", data: { plugins: [] } }),
    },
  };
});

vi.mock("@/workbench/inputDialogs", () => ({ pickItems }));

const {
  claimAutoSync,
  installAutoSync,
  markPluginsHandled,
  offerPlugins,
  pendingPlugins,
  syncedStorage,
  writeSyncedStorage,
} = await import("../settingsSync");
const { provideNotificationService } = await import("@/workbench/contributions");
const { persistentState } = await import("@/platform/persistentState");
const { useProject } = await import("@/platform/project");

describe("Settings Sync storage", () => {
  it("splits IDE state by category and keeps project-scoped entries out", () => {
    expect(
      syncedStorage({
        "thoughtworks.liveTemplates.v1": "[]",
        "thoughtworks.fileTemplates.v1.project:/p": "{}",
        "thoughtworks.macros.v1": "{}",
        "thoughtworks.projectTree.options": "{}",
      }),
    ).toEqual({
      templates: { "thoughtworks.liveTemplates.v1": "[]" },
      macros: { "thoughtworks.macros.v1": "{}" },
      ui: { "thoughtworks.projectTree.options": "{}" },
    });
  });

  it("replaces only the changed categories and never writes other keys", () => {
    persistentState.clear();
    persistentState.setItem("thoughtworks.macros.v1", "old");
    persistentState.setItem("thoughtworks.postfix.v1", "mine");
    persistentState.setItem("thoughtworks.projectTree.options", "gone");
    const sent = syncedStorage();
    writeSyncedStorage(
      {
        ui: { "thoughtworks.vim.v1": "on", "thoughtworks.recentProjects": "x" },
        macros: { "thoughtworks.macros.v1": "new" },
      },
      sent,
      persistentState,
    );
    expect(persistentState.getItem("thoughtworks.macros.v1")).toBe("new");
    expect(persistentState.getItem("thoughtworks.postfix.v1")).toBe("mine");
    expect(persistentState.getItem("thoughtworks.projectTree.options")).toBeNull();
    expect(persistentState.getItem("thoughtworks.vim.v1")).toBe("on");
    expect(persistentState.getItem("thoughtworks.recentProjects")).toBeNull();
  });

  it("keeps what changed here while the sync ran", () => {
    persistentState.clear();
    persistentState.setItem("thoughtworks.toolWindowLayouts.v1", "before");
    persistentState.setItem("thoughtworks.projectTree.options", "before");
    const sent = syncedStorage();
    persistentState.setItem("thoughtworks.toolWindowLayouts.v1", "edited during the sync");
    persistentState.setItem("thoughtworks.vim.v1", "added during the sync");
    writeSyncedStorage(
      { ui: { "thoughtworks.toolWindowLayouts.v1": "remote", "thoughtworks.vim.v1": "remote" } },
      sent,
      persistentState,
    );
    expect(persistentState.getItem("thoughtworks.toolWindowLayouts.v1")).toBe("edited during the sync");
    expect(persistentState.getItem("thoughtworks.vim.v1")).toBe("added during the sync");
    expect(persistentState.getItem("thoughtworks.projectTree.options")).toBeNull();
  });
});

describe("automatic Settings Sync", () => {
  it("runs once for windows that ask at about the same time", () => {
    persistentState.clear();
    expect(claimAutoSync(60_000, 1_000_000)).toBe(true);
    expect(claimAutoSync(60_000, 1_030_000)).toBe(false);
    expect(claimAutoSync(5_000, 1_036_000)).toBe(true);
    expect(claimAutoSync(5_000, 1_038_000)).toBe(false);
    // The clock went back: the stored time is ahead, and expired.
    expect(claimAutoSync(60_000, 900_000)).toBe(true);
  });

  const ok = <T>(data: T) => Promise.resolve({ status: "ok" as const, data });
  const synced = {
    result: { needsChoice: false, overwritten: [], settingsChanged: false, storage: {}, pluginsElsewhere: {} },
    settings: null,
  };
  let dispose = () => {};

  beforeEach(() => {
    vi.useFakeTimers();
    persistentState.clear();
    settingsSyncNow.mockReset().mockImplementation(() => ok(synced));
    settingsSyncHasLocalChanges.mockReset().mockImplementation(() => ok(true));
    useProject.setState({
      settings: { settingsSync: { repository: "git@example.test:me/s.git", auto: true } } as never,
    });
  });
  afterEach(() => {
    dispose();
    vi.useRealTimers();
  });

  it("syncs once on startup and 30 seconds after the last change, without asking for credentials", async () => {
    dispose = installAutoSync();
    await vi.advanceTimersByTimeAsync(0);
    expect(settingsSyncNow).toHaveBeenCalledTimes(1);
    expect(settingsSyncNow.mock.calls[0]?.[2]).toBe(false);
    useProject.setState({});
    await vi.advanceTimersByTimeAsync(0);
    expect(settingsSyncNow).toHaveBeenCalledTimes(1);

    listeners.get("settingsChanged")!();
    await vi.advanceTimersByTimeAsync(20_000);
    listeners.get("settingsChanged")!();
    await vi.advanceTimersByTimeAsync(29_000);
    expect(settingsSyncNow).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(1_000);
    expect(settingsSyncNow).toHaveBeenCalledTimes(2);
  });

  it("stays off the network when nothing that syncs changed", async () => {
    dispose = installAutoSync();
    await vi.advanceTimersByTimeAsync(0);
    settingsSyncHasLocalChanges.mockImplementation(() => ok(false));
    listeners.get("settingsChanged")!();
    await vi.advanceTimersByTimeAsync(30_000);
    expect(settingsSyncHasLocalChanges).toHaveBeenCalledTimes(1);
    expect(settingsSyncNow).toHaveBeenCalledTimes(1);
  });

  it("gates a WebDAV auto sync on the server URL, not the git repository", async () => {
    useProject.setState({
      settings: {
        settingsSync: { backend: "webdav", repository: "git@example.test:me/s.git", webdavUrl: "  ", auto: true },
      } as never,
    });
    dispose = installAutoSync();
    await vi.advanceTimersByTimeAsync(0);
    expect(settingsSyncNow).not.toHaveBeenCalled();

    useProject.setState({
      settings: {
        settingsSync: { backend: "webdav", webdavUrl: "https://dav.example.test/dav/thoughtworks", auto: true },
      } as never,
    });
    listeners.get("settingsChanged")!();
    await vi.advanceTimersByTimeAsync(30_000);
    expect(settingsSyncNow).toHaveBeenCalledTimes(1);
  });

  it("syncs again after a sync that was running when the settings changed", async () => {
    let finish = () => {};
    settingsSyncNow.mockImplementationOnce(
      () => new Promise((resolve) => (finish = () => resolve({ status: "ok", data: synced }))),
    );
    dispose = installAutoSync();
    await vi.advanceTimersByTimeAsync(0);
    listeners.get("settingsChanged")!();
    await vi.advanceTimersByTimeAsync(30_000);
    expect(settingsSyncNow).toHaveBeenCalledTimes(1);
    finish();
    await vi.advanceTimersByTimeAsync(0);
    expect(settingsSyncNow).toHaveBeenCalledTimes(2);
  });
});

describe("plugins from other computers", () => {
  const ok = <T>(data: T) => Promise.resolve({ status: "ok" as const, data });
  const entry = (id: string, name: string, over: object = {}) => ({
    id,
    name,
    compatible: true,
    installed: null,
    ...over,
  });
  const notified: Array<{ body?: unknown; actions?: Array<{ label: string; run: () => void }> }> = [];

  beforeEach(() => {
    persistentState.clear();
    notified.length = 0;
    pickItems.mockReset();
    provideNotificationService({ notify: (n) => void notified.push(n) });
    pluginMarket
      .mockReset()
      .mockImplementation(() =>
        ok([
          entry("a.one", "One"),
          entry("a.old", "Old", { compatible: false }),
          entry("a.here", "Here", { installed: "1.0.0" }),
        ]),
      );
  });

  it("lists what can be installed under the marketplace's names, and keeps it pending until answered", async () => {
    const elsewhere = ["a.one", "a.old", "a.here", "a.unknown"];
    await offerPlugins(elsewhere, false);
    expect(notified).toHaveLength(1);
    expect(String(notified[0]?.body)).toContain("One");
    // Closing or losing the notification answers nothing.
    await offerPlugins(elsewhere, false);
    expect(notified).toHaveLength(2);
    expect(pendingPlugins(elsewhere)).toEqual(elsewhere);
    // An automatic sync doesn't repeat the same offer.
    await offerPlugins(elsewhere, true);
    expect(notified).toHaveLength(2);

    // Cancelling the list answers nothing either.
    pickItems.mockResolvedValueOnce(null);
    notified[1]?.actions?.[0]?.run();
    await vi.waitFor(() => expect(pickItems).toHaveBeenCalledTimes(1));
    expect(pickItems.mock.calls[0]?.[0].items).toEqual([{ key: "a.one", label: "One (a.one)" }]);
    expect(pendingPlugins(["a.one"])).toEqual(["a.one"]);

    notified[1]?.actions?.[1]?.run();
    expect(pendingPlugins(elsewhere)).toEqual(["a.old", "a.here", "a.unknown"]);
    await offerPlugins(elsewhere, false);
    expect(notified).toHaveLength(2);
  });

  it("declines what was left unpicked and keeps a picked plugin pending until it is installed", async () => {
    pluginMarket.mockImplementation(() => ok([entry("b.one", "One"), entry("b.two", "Two")]));
    await offerPlugins(["b.one", "b.two"], false);
    pickItems.mockResolvedValueOnce(["b.two"]);
    notified[0]?.actions?.[0]?.run();
    await vi.waitFor(() => expect(pendingPlugins(["b.one", "b.two"])).toEqual(["b.two"]));
  });

  it("falls back to the cached listing, and an empty one answers nothing", async () => {
    pluginMarket.mockImplementation((refresh: boolean) =>
      refresh ? Promise.reject(new Error("offline")) : ok([entry("c.one", "One")]),
    );
    await offerPlugins(["c.one"], false);
    expect(notified).toHaveLength(1);
    pluginMarket.mockImplementation(() => ok([]));
    await offerPlugins(["c.one"], false);
    expect(notified).toHaveLength(1);
    expect(pendingPlugins(["c.one"])).toEqual(["c.one"]);
  });

  it("never offers a handled plugin again", () => {
    markPluginsHandled(["d.one"]);
    expect(pendingPlugins(["d.one", "d.two"])).toEqual(["d.two"]);
  });
});
