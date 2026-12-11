import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { executeAction } from "@/platform/actions";
import { getContext, setContext } from "@/platform/context";
import { persistentState } from "@/platform/persistentState";
import * as ipc from "@/platform/ipc";
import { registerLayoutRule } from "@/platform/layoutSettings";
import { useProject } from "@/platform/project";
import { registerToolWindow, useActiveServiceView } from "./contributions";
import { installLayoutActions } from "./layoutActions";
import {
  applyFileTypeLayoutForPath,
  applyStartupLayout,
  deleteLayout,
  layoutSettings,
  migrateLegacyLayouts,
  renameLayout,
  restoreDefaultLayout,
  restoreLayout,
  saveLayout,
  setDefaultLayout,
  updateLayout,
  useActiveLayout,
} from "./layouts";
import {
  isToolWindowVisible,
  loadToolWindowLayout,
  resetToolWindowLayout,
  setToolWindowSize,
  showToolWindow,
  useToolWindowLayout,
} from "./toolwindows/store";

const Empty = () => null;
let disposers: Array<() => void> = [];

/** Answers `settings_set` like the backend: sets the dotted key (null removes it) and returns the settings. */
function fakeSettingsBackend() {
  vi.spyOn(ipc, "isTauri").mockReturnValue(true);
  vi.spyOn(ipc.commands, "settingsSet").mockImplementation(async (_scope, key, value) => {
    const next = structuredClone(useProject.getState().settings ?? {}) as Record<string, unknown>;
    const path = key.split(".");
    let node = next;
    for (const seg of path.slice(0, -1)) node = (node[seg] ??= {}) as Record<string, unknown>;
    const parsed: unknown = JSON.parse(value);
    if (parsed === null) delete node[path.at(-1)!];
    else node[path.at(-1)!] = parsed;
    return { status: "ok", data: next as never };
  });
}

const appearance = () => useProject.getState().settings?.appearance;

beforeEach(() => {
  persistentState.clear();
  resetToolWindowLayout();
  useActiveLayout.setState({ id: null });
  useProject.setState({ settings: {} as never, project: null });
  fakeSettingsBackend();
  disposers = [
    registerToolWindow({ id: "project", title: "Project", icon: "folder", anchor: "left", component: Empty }),
    registerToolWindow({ id: "structure", title: "Structure", icon: "structure", anchor: "left", component: Empty }),
    registerToolWindow({ id: "terminal", title: "Terminal", icon: "terminal", anchor: "bottom", component: Empty }),
  ];
  loadToolWindowLayout("/work/a");
});

afterEach(() => {
  disposers.forEach((d) => d());
  vi.restoreAllMocks();
});

describe("layouts", () => {
  it("restores the current layout, and saves changes into it", async () => {
    const disposeActions = installLayoutActions();
    setContext("projectOpen", true);
    try {
      setToolWindowSize("bottom", 400);
      await saveLayout("Custom 1");
      setToolWindowSize("bottom", 200);
      await executeAction("layout.restoreCurrent");
      expect(useToolWindowLayout.getState().sizes.bottom).toBe(400);

      expect(getContext().layoutActive).toBe(true);
      setToolWindowSize("bottom", 300);
      await executeAction("layout.saveCurrent");
      setToolWindowSize("bottom", 200);
      await executeAction("layout.restoreCurrent");
      expect(useToolWindowLayout.getState().sizes.bottom).toBe(300);
      expect(layoutSettings().saved.map((l) => l.name)).toEqual(["Custom 1"]);

      // With no active layout it is the default one.
      await restoreDefaultLayout();
      expect(getContext().layoutActive).toBe(false);
      const defaultBottom = useToolWindowLayout.getState().sizes.bottom;
      setToolWindowSize("bottom", 350);
      await executeAction("layout.restoreCurrent");
      expect(useToolWindowLayout.getState().sizes.bottom).toBe(defaultBottom);
    } finally {
      setContext("projectOpen", false);
      disposeActions();
    }
  });

  it("saves the tool windows and chrome under a name and switches back to them", async () => {
    showToolWindow("structure");
    showToolWindow("terminal");
    setToolWindowSize("bottom", 400);
    const debug = await saveLayout("Debug");
    expect(debug).not.toBeNull();
    expect(useActiveLayout.getState().id).toBe(debug!.id);

    showToolWindow("project");
    setToolWindowSize("bottom", 200);
    useProject.setState({ settings: { ...useProject.getState().settings, appearance: { showStatusBar: false } } });

    expect(await restoreLayout(debug!.id)).toBe(true);
    expect(isToolWindowVisible("structure")).toBe(true);
    expect(isToolWindowVisible("terminal")).toBe(true);
    expect(useToolWindowLayout.getState().sizes.bottom).toBe(400);
    // The chrome saved with it comes back too.
    expect(appearance()?.showStatusBar).toBe(true);
    // Older keymaps and macros pass the name.
    expect(await restoreLayout("Debug")).toBe(true);
    expect(await restoreLayout("Missing")).toBe(false);
  });

  it("leaves the chrome alone for a layout saved without it", async () => {
    const plain = await saveLayout("Plain", false);
    useProject.setState({ settings: { ...useProject.getState().settings, appearance: { showStatusBar: false } } });
    await restoreLayout(plain!.id);
    expect(appearance()?.showStatusBar).toBe(false);
  });

  it("replaces a layout of the same name in place and keeps its id across renames", async () => {
    const a = await saveLayout("A");
    await saveLayout("B");
    showToolWindow("terminal");
    const again = await saveLayout("A");
    expect(again!.id).toBe(a!.id);
    expect(layoutSettings().saved.map((l) => l.name)).toEqual(["A", "B"]);

    expect(await renameLayout(a!.id, "B")).toBe(false);
    expect(await renameLayout(a!.id, "  ")).toBe(false);
    expect(await renameLayout(a!.id, "C")).toBe(true);
    expect(layoutSettings().saved.map((l) => [l.id, l.name])).toEqual([
      [a!.id, "C"],
      [layoutSettings().saved[1]!.id, "B"],
    ]);
  });

  it("updates the active layout with the current arrangement", async () => {
    const l = await saveLayout("Work");
    showToolWindow("terminal");
    expect(await updateLayout(l!.id)).toBe(true);
    showToolWindow("project");
    useToolWindowLayout.setState({ visible: { ...useToolWindowLayout.getState().visible, bottom: null } });
    await restoreLayout(l!.id);
    expect(isToolWindowVisible("terminal")).toBe(true);
  });

  it("restores the user's default layout, else the built-in one", async () => {
    showToolWindow("terminal");
    const term = await saveLayout("Terminal");
    useToolWindowLayout.setState({ visible: { ...useToolWindowLayout.getState().visible, bottom: null } });

    await restoreDefaultLayout();
    expect(isToolWindowVisible("terminal")).toBe(false);
    expect(isToolWindowVisible("project")).toBe(true);
    expect(useActiveLayout.getState().id).toBeNull();

    await setDefaultLayout(term!.id);
    await restoreDefaultLayout();
    expect(isToolWindowVisible("terminal")).toBe(true);
    expect(useActiveLayout.getState().id).toBe(term!.id);

    // Deleting the default makes the built-in layout the default again.
    await deleteLayout(term!.id);
    expect(layoutSettings().saved).toEqual([]);
    expect(layoutSettings().defaultLayout).toBe("");
    expect(useActiveLayout.getState().id).toBeNull();
  });

  it("starts a project opened for the first time in the rule's layout, else the default", async () => {
    showToolWindow("terminal");
    const term = await saveLayout("Terminal");
    showToolWindow("structure");
    const tree = await saveLayout("Structure");
    await setDefaultLayout(term!.id);

    resetToolWindowLayout();
    loadToolWindowLayout("/work/new");
    applyStartupLayout("/work/new");
    expect(isToolWindowVisible("terminal")).toBe(true);
    expect(isToolWindowVisible("structure")).toBe(false);

    const dispose = registerLayoutRule({
      id: "test.structure",
      priority: 10,
      pick: (project) => (project.root.endsWith("/java") ? tree!.id : null),
    });
    resetToolWindowLayout();
    loadToolWindowLayout("/work/java");
    applyStartupLayout("/work/java");
    expect(isToolWindowVisible("structure")).toBe(true);
    dispose();

    // Reopened, a project keeps its own arrangement over the default layout.
    useToolWindowLayout.setState({ visible: { ...useToolWindowLayout.getState().visible, bottom: null } });
    showToolWindow("project");
    resetToolWindowLayout();
    loadToolWindowLayout("/work/java");
    applyStartupLayout("/work/java");
    expect(isToolWindowVisible("project")).toBe(true);
    expect(isToolWindowVisible("terminal")).toBe(false);
  });

  it("moves imported legacy layouts into the settings once", async () => {
    await saveLayout("Kept");
    persistentState.setItem(
      "thoughtworks.toolWindowLayouts.v1",
      JSON.stringify({
        layouts: [
          { name: "Kept", layout: {} },
          { name: "Old", layout: { visible: { bottom: "terminal" } } },
          { nope: 1 },
        ],
      }),
    );
    await migrateLegacyLayouts();
    expect(layoutSettings().saved.map((l) => l.name)).toEqual(["Kept", "Old"]);
    expect(persistentState.getItem("thoughtworks.toolWindowLayouts.v1")).toBeNull();
    await restoreLayout("Old");
    expect(isToolWindowVisible("terminal")).toBe(true);
  });

  it("restores the official DB Admin layout preset with Project/Database on left, Editor/Services in center split, and Agents on right", async () => {
    const ok = await restoreLayout("DB Admin");
    expect(ok).toBe(true);
    expect(useActiveLayout.getState().id).toBe("builtin.db-admin");
    const state = useToolWindowLayout.getState();
    expect(state.visible.left).toBe("project");
    expect(state.visible["left-split"]).toBe("database");
    expect(state.visible.right).toBe("agents");
    expect(state.visible.bottom).toBeNull();
    expect(state.center.tabs).toEqual(["editor"]);
    expect(state.centerBottom.tabs).toEqual(["services"]);
    expect(state.centerBottom.active).toBe("services");
    expect(useActiveServiceView.getState().active).toBe("dbResults");
    expect(useActiveServiceView.getState().used.has("dbResults")).toBe(true);
  });

  it("provides all built-in official layouts including Flow Canvas", async () => {
    for (const name of [
      "Standard Coding",
      "DB Admin",
      "AI Pair",
      "Debug & Test",
      "Git Review",
      "Focus Writing",
      "Flow Canvas",
    ]) {
      // oxlint-disable-next-line no-await-in-loop -- restores layouts sequentially so Flow Canvas ends active
      expect(await restoreLayout(name)).toBe(true);
    }
    const flowState = useToolWindowLayout.getState();
    expect(useActiveLayout.getState().id).toBe("builtin.flow-canvas");
    expect(flowState.visible.left).toBe("project");
    expect(flowState.visible["left-split"]).toBe("agents");
    expect(flowState.visible.right).toBeNull();
    expect(flowState.visible.bottom).toBeNull();
    expect(flowState.center.tabs).toEqual(["editor"]);
    expect(flowState.centerBottom.tabs).toEqual([]);
  });

  it("auto-switches to Flow Canvas when opening .flow or .excalidraw by default, and respects opt-out", async () => {
    // Default: enabled for .flow and .excalidraw
    expect(await applyFileTypeLayoutForPath("/work/diagram.flow")).toBe(true);
    expect(useActiveLayout.getState().id).toBe("builtin.flow-canvas");

    // Switch back to Standard Coding, then test .excalidraw
    await restoreLayout("Standard Coding");
    expect(useActiveLayout.getState().id).toBe("builtin.coding");
    expect(await applyFileTypeLayoutForPath("/work/sketch.excalidraw")).toBe(true);
    expect(useActiveLayout.getState().id).toBe("builtin.flow-canvas");

    // Non-matching extension does not switch
    await restoreLayout("Standard Coding");
    expect(await applyFileTypeLayoutForPath("/work/main.ts")).toBe(false);
    expect(useActiveLayout.getState().id).toBe("builtin.coding");

    // User disables autoSwitchByFileType -> does NOT switch on .flow
    const cur = useProject.getState().settings!;
    useProject.setState({
      settings: {
        ...cur,
        layouts: { ...layoutSettings(cur), autoSwitchByFileType: false },
      } as never,
    });
    expect(await applyFileTypeLayoutForPath("/work/diagram.flow")).toBe(false);
    expect(useActiveLayout.getState().id).toBe("builtin.coding");
  });
});
