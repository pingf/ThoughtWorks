/**
 * Window › Layouts: named arrangements of the tool windows and, optionally, of the
 * window chrome (toolbar, status bar, tool window bars, navigation bar). Saved in the
 * user's settings (`layouts`), shared by every project and window. A project opens
 * with its own last arrangement; a project seen for the first time gets the layout a
 * `LayoutRule` picks for it, else the global default.
 */
import { create } from "zustand";
import { persistentState } from "@/platform/persistentState";
import type { Settings } from "@/bindings";
import { call, commands, isTauri } from "@/platform/ipc";
import {
  CHROME_KEYS,
  matchFileTypeLayout,
  newLayoutId,
  resolveStartupLayout,
  uniqueLayoutName,
  validateLayouts,
  type LayoutChrome,
  type LayoutSettingsValid,
  type SavedLayoutValid,
  type ToolWindowArrangement,
} from "@/platform/layoutSettings";
import { useProject } from "@/platform/project";
import { useTabs } from "@/editor/core/controller";
import { useActiveServiceView } from "./contributions";
import {
  applyToolWindowLayout,
  defaultLayoutSnapshot,
  EDITOR_PANEL_ID,
  hasStoredToolWindowLayout,
  sanitizeLayoutSnapshot,
  SLOTS,
  toolWindowLayoutSnapshot,
  useToolWindowLayout,
  type ToolWindowLayoutSnapshot,
} from "./toolwindows/store";

export interface OfficialLayout {
  id: string;
  name: string;
  snapshot: () => ToolWindowLayoutSnapshot;
}

export const AGENTIC_LAYOUT_ID = "builtin.agentic";
export const CODING_LAYOUT_ID = "builtin.coding";
export const DB_ADMIN_LAYOUT_ID = "builtin.db-admin";
export const FLOW_CANVAS_LAYOUT_ID = "builtin.flow-canvas";
export const AI_PAIR_LAYOUT_ID = "builtin.ai-pair";
export const DEBUG_LAYOUT_ID = "builtin.debug";
export const GIT_REVIEW_LAYOUT_ID = "builtin.git-review";
export const FOCUS_LAYOUT_ID = "builtin.focus";

/** Official built-in layout presets available in the Layout switcher for quick switching. */
export const OFFICIAL_LAYOUTS: readonly OfficialLayout[] = [
  {
    id: AGENTIC_LAYOUT_ID,
    name: "Agentic",
    snapshot: () => ({
      ...defaultLayoutSnapshot(),
      visible: {
        left: "multi-agent",
        "left-split": null,
        bottom: null,
        "bottom-split": null,
        right: "project",
        "right-split": null,
      },
      sizes: { left: 300, bottom: 220, right: 280 },
      splits: { left: 0.5, bottom: 0.5, right: 0.5 },
      placements: {
        "multi-agent": { anchor: "left", split: false },
        project: { anchor: "right", split: false },
      },
      stripeButtons: { "multi-agent": true, agents: true, project: true, terminal: true },
      center: { tabs: ["agents", EDITOR_PANEL_ID], active: "agents" },
      centerBottom: { tabs: [], active: null },
      centerSplit: 0.6,
    }),
  },
  {
    id: CODING_LAYOUT_ID,
    name: "Standard Coding",
    snapshot: () => ({
      ...defaultLayoutSnapshot(),
      visible: {
        left: "project",
        "left-split": "structure",
        bottom: "terminal",
        "bottom-split": "problems",
        right: "agents",
        "right-split": null,
      },
      sizes: { left: 260, bottom: 220, right: 360 },
      splits: { left: 0.62, bottom: 0.55, right: 0.5 },
      placements: {
        project: { anchor: "left", split: false },
        structure: { anchor: "left", split: true },
        terminal: { anchor: "bottom", split: false },
        problems: { anchor: "bottom", split: true },
        agents: { anchor: "right", split: false },
      },
      stripeButtons: { project: true, structure: true, terminal: true, problems: true, agents: true },
      center: { tabs: [EDITOR_PANEL_ID], active: EDITOR_PANEL_ID },
      centerBottom: { tabs: [], active: null },
      centerSplit: 0.6,
    }),
  },
  {
    id: DB_ADMIN_LAYOUT_ID,
    name: "DB Admin",
    snapshot: () => ({
      ...defaultLayoutSnapshot(),
      visible: {
        left: "project",
        "left-split": "database",
        bottom: null,
        "bottom-split": null,
        right: "agents",
        "right-split": null,
      },
      sizes: { left: 260, bottom: 240, right: 380 },
      splits: { left: 0.45, bottom: 0.5, right: 0.5 },
      placements: {
        project: { anchor: "left", split: false },
        database: { anchor: "left", split: true },
        agents: { anchor: "right", split: false },
      },
      stripeButtons: { project: true, database: true, services: true, agents: true },
      center: { tabs: [EDITOR_PANEL_ID], active: EDITOR_PANEL_ID },
      centerBottom: { tabs: ["services"], active: "services" },
      centerSplit: 0.55,
    }),
  },
  {
    id: AI_PAIR_LAYOUT_ID,
    name: "AI Pair",
    snapshot: () => ({
      ...defaultLayoutSnapshot(),
      visible: {
        left: "project",
        "left-split": null,
        bottom: null,
        "bottom-split": null,
        right: "agents",
        "right-split": null,
      },
      sizes: { left: 240, bottom: 220, right: 460 },
      splits: { left: 0.5, bottom: 0.5, right: 0.5 },
      placements: {
        project: { anchor: "left", split: false },
        agents: { anchor: "right", split: false },
      },
      stripeButtons: { project: true, terminal: true, agents: true },
      center: { tabs: [EDITOR_PANEL_ID], active: EDITOR_PANEL_ID },
      centerBottom: { tabs: ["terminal"], active: "terminal" },
      centerSplit: 0.68,
    }),
  },
  {
    id: DEBUG_LAYOUT_ID,
    name: "Debug & Test",
    snapshot: () => ({
      ...defaultLayoutSnapshot(),
      visible: {
        left: "project",
        "left-split": "structure",
        bottom: "problems",
        "bottom-split": "terminal",
        right: null,
        "right-split": null,
      },
      sizes: { left: 240, bottom: 210, right: 340 },
      splits: { left: 0.58, bottom: 0.45, right: 0.5 },
      placements: {
        project: { anchor: "left", split: false },
        structure: { anchor: "left", split: true },
        problems: { anchor: "bottom", split: false },
        terminal: { anchor: "bottom", split: true },
      },
      stripeButtons: { project: true, structure: true, debug: true, problems: true, terminal: true },
      center: { tabs: [EDITOR_PANEL_ID], active: EDITOR_PANEL_ID },
      centerBottom: { tabs: ["debug"], active: "debug" },
      centerSplit: 0.58,
    }),
  },
  {
    id: GIT_REVIEW_LAYOUT_ID,
    name: "Git Review",
    snapshot: () => ({
      ...defaultLayoutSnapshot(),
      visible: {
        left: "commit",
        "left-split": "project",
        bottom: null,
        "bottom-split": null,
        right: "agents",
        "right-split": null,
      },
      sizes: { left: 280, bottom: 240, right: 360 },
      splits: { left: 0.55, bottom: 0.5, right: 0.5 },
      placements: {
        commit: { anchor: "left", split: false },
        project: { anchor: "left", split: true },
        agents: { anchor: "right", split: false },
      },
      stripeButtons: { commit: true, project: true, git: true, agents: true },
      center: { tabs: [EDITOR_PANEL_ID], active: EDITOR_PANEL_ID },
      centerBottom: { tabs: ["git"], active: "git" },
      centerSplit: 0.6,
    }),
  },
  {
    id: FOCUS_LAYOUT_ID,
    name: "Focus Writing",
    snapshot: () => ({
      ...defaultLayoutSnapshot(),
      visible: {
        left: null,
        "left-split": null,
        bottom: null,
        "bottom-split": null,
        right: null,
        "right-split": null,
      },
      sizes: { left: 260, bottom: 220, right: 340 },
      splits: { left: 0.5, bottom: 0.5, right: 0.5 },
      placements: {},
      stripeButtons: { project: true, agents: true },
      center: { tabs: [EDITOR_PANEL_ID], active: EDITOR_PANEL_ID },
      centerBottom: { tabs: [], active: null },
      centerSplit: 0.6,
    }),
  },
  {
    id: FLOW_CANVAS_LAYOUT_ID,
    name: "Flow Canvas",
    snapshot: () => ({
      ...defaultLayoutSnapshot(),
      visible: {
        left: "project",
        "left-split": "agents",
        bottom: null,
        "bottom-split": null,
        right: null,
        "right-split": null,
      },
      sizes: { left: 320, bottom: 220, right: 340 },
      splits: { left: 0.42, bottom: 0.5, right: 0.5 },
      placements: {
        project: { anchor: "left", split: false },
        agents: { anchor: "left", split: true },
      },
      stripeButtons: { project: true, agents: true },
      center: { tabs: [EDITOR_PANEL_ID], active: EDITOR_PANEL_ID },
      centerBottom: { tabs: [], active: null },
      centerSplit: 0.6,
    }),
  },
];

export function officialLayoutById(idOrName: string | null | undefined): OfficialLayout | undefined {
  if (!idOrName) return undefined;
  return OFFICIAL_LAYOUTS.find((l) => l.id === idOrName) ?? OFFICIAL_LAYOUTS.find((l) => l.name === idOrName);
}

export function isOfficialLayout(id: string | null | undefined): boolean {
  return !!id && OFFICIAL_LAYOUTS.some((l) => l.id === id);
}

/** Before layouts moved to the settings: `{ layouts: [{ name, layout }], active }`. */
const LEGACY_STORAGE_KEY = "thoughtworks.toolWindowLayouts.v1";

/** The layout last saved or applied in this window (shown checked); null after Restore Default. */
export const useActiveLayout = create<{ id: string | null }>(() => ({ id: null }));

export function layoutSettings(settings: Settings | null = useProject.getState().settings): LayoutSettingsValid {
  return validateLayouts(settings?.layouts);
}

function toArrangement(s: ToolWindowLayoutSnapshot): ToolWindowArrangement {
  const visible: Record<string, string> = {};
  for (const [slot, id] of Object.entries(s.visible)) if (id) visible[slot] = id;
  return {
    visible,
    sizes: { ...s.sizes },
    splits: { ...s.splits },
    placements: { ...s.placements },
    stripeButtons: { ...s.stripeButtons },
  };
}

function currentChrome(): LayoutChrome {
  const a = useProject.getState().settings?.appearance;
  return {
    showMainToolbar: a?.showMainToolbar ?? true,
    showStatusBar: a?.showStatusBar ?? true,
    showToolWindowBars: a?.showToolWindowBars ?? true,
    navigationBar: a?.navigationBar ?? "statusBar",
  };
}

async function writeGlobal(key: string, value: unknown): Promise<void> {
  if (!isTauri()) return;
  const settings = await call(commands.settingsSet("global", key, JSON.stringify(value)));
  useProject.setState({ settings });
}

const writeSaved = (saved: readonly SavedLayoutValid[]) => writeGlobal("layouts.saved", saved);

/**
 * Save Current Layout as…: a new layout of the current tool windows, with the window
 * chrome when `withChrome`. A layout of the same name is replaced (keeping its id).
 */
export async function saveLayout(name: string, withChrome = true): Promise<SavedLayoutValid | null> {
  const n = name.trim();
  if (!n) return null;
  const { saved } = layoutSettings();
  const existing = saved.find((l) => l.name === n);
  const layout: SavedLayoutValid = {
    id: existing?.id ?? newLayoutId(),
    name: n,
    toolWindows: toArrangement(toolWindowLayoutSnapshot()),
    ...(withChrome ? { chrome: currentChrome() } : {}),
  };
  await writeSaved(existing ? saved.map((l) => (l.id === existing.id ? layout : l)) : [...saved, layout]);
  useActiveLayout.setState({ id: layout.id });
  return layout;
}

/** Update "<name>": replaces a layout's arrangement (and chrome, if it has one) with the current one. */
export async function updateLayout(id: string): Promise<boolean> {
  const { saved } = layoutSettings();
  const found = saved.find((l) => l.id === id);
  if (!found) return false;
  const next: SavedLayoutValid = {
    ...found,
    toolWindows: toArrangement(toolWindowLayoutSnapshot()),
    ...(found.chrome ? { chrome: currentChrome() } : {}),
  };
  await writeSaved(saved.map((l) => (l.id === id ? next : l)));
  useActiveLayout.setState({ id });
  return true;
}

async function applyChrome(chrome: LayoutChrome | undefined) {
  if (!chrome) return;
  const current = currentChrome();
  for (const key of CHROME_KEYS) if (chrome[key] !== current[key]) await writeGlobal(`appearance.${key}`, chrome[key]);
}

function applyLayout(layout: SavedLayoutValid): Promise<void> {
  applyToolWindowLayout(sanitizeLayoutSnapshot(layout.toolWindows));
  useActiveLayout.setState({ id: layout.id });
  return applyChrome(layout.chrome);
}

/** Switches to the layout with `idOrName` (official presets first, then user-saved layouts). */
export async function restoreLayout(idOrName: string): Promise<boolean> {
  const official = officialLayoutById(idOrName);
  if (official) {
    applyToolWindowLayout(official.snapshot());
    useActiveLayout.setState({ id: official.id });
    if (official.id === DB_ADMIN_LAYOUT_ID) {
      useActiveServiceView.setState((s) => ({
        active: "dbResults",
        used: new Set(s.used).add("dbResults"),
      }));
    }
    return true;
  }
  const { saved } = layoutSettings();
  const found = saved.find((l) => l.id === idOrName) ?? saved.find((l) => l.name === idOrName);
  if (!found) return false;
  await applyLayout(found);
  return true;
}

/** Restore Current Layout: the active saved layout again, or the default one when none is active. */
export async function restoreCurrentLayout(): Promise<void> {
  const id = useActiveLayout.getState().id;
  if (!id || !(await restoreLayout(id))) await restoreDefaultLayout();
}

/** Save Changes in Current Layout: the active saved layout takes the windows (and chrome, if saved) as they are now. */
export async function saveCurrentLayout(): Promise<boolean> {
  const id = useActiveLayout.getState().id;
  return id ? updateLayout(id) : false;
}

/** Restore Default Layout: the user's default layout (saved or official), else the built-in Agentic layout. */
export async function restoreDefaultLayout(): Promise<void> {
  const settings = layoutSettings();
  if (settings.defaultLayout && (await restoreLayout(settings.defaultLayout))) return;
  if (await restoreLayout(AGENTIC_LAYOUT_ID)) return;
  applyToolWindowLayout(defaultLayoutSnapshot());
  useActiveLayout.setState({ id: null });
}

/** Renames `id`; false when `to` is blank or another layout has that name. */
export async function renameLayout(id: string, to: string): Promise<boolean> {
  const n = to.trim();
  const { saved } = layoutSettings();
  if (!n || !saved.some((l) => l.id === id) || saved.some((l) => l.id !== id && l.name === n)) return false;
  await writeSaved(saved.map((l) => (l.id === id ? { ...l, name: n } : l)));
  return true;
}

/** Deletes a layout; deleting the default one makes the built-in layout the default again. */
export async function deleteLayout(id: string): Promise<void> {
  const settings = layoutSettings();
  await writeSaved(settings.saved.filter((l) => l.id !== id));
  if (settings.defaultLayout === id) await writeGlobal("layouts.defaultLayout", "");
  if (useActiveLayout.getState().id === id) useActiveLayout.setState({ id: null });
}

/** The layout new projects open with; "" = the built-in layout. */
export function setDefaultLayout(id: string): Promise<void> {
  return writeGlobal("layouts.defaultLayout", id);
}

/**
 * Opening `root` without a saved arrangement of its own (a project opened for the
 * first time): starts it in the layout the rules or the global default pick.
 * Synchronous for the tool windows, so the first frame shows them; the chrome follows.
 */
export function applyStartupLayout(root: string) {
  if (hasStoredToolWindowLayout(root)) return;
  const { project, settings } = useProject.getState();
  const valid = layoutSettings(settings);
  const layout = resolveStartupLayout({ root, name: project?.name ?? "" }, valid);
  if (layout) {
    void applyLayout(layout).catch((e) => console.warn("cannot apply the default layout", e));
    return;
  }
  const official = officialLayoutById(valid.defaultLayout || AGENTIC_LAYOUT_ID);
  if (official) {
    applyToolWindowLayout(official.snapshot());
    useActiveLayout.setState({ id: official.id });
  }
}

/**
 * Moves the legacy layouts imported into persistent UI state into
 * `layouts.saved` (names already there win), then forgets them.
 */
export async function migrateLegacyLayouts(): Promise<void> {
  let raw: string | null = null;
  try {
    raw = persistentState.getItem(LEGACY_STORAGE_KEY);
  } catch {
    return;
  }
  if (!raw || !isTauri()) return;
  let legacy: unknown = null;
  try {
    legacy = JSON.parse(raw);
  } catch {
    /* unreadable: nothing to move */
  }
  const entries: unknown[] =
    legacy && typeof legacy === "object" && "layouts" in legacy && Array.isArray(legacy.layouts) ? legacy.layouts : [];
  const { saved } = layoutSettings();
  const names = new Set(saved.map((l) => l.name));
  const moved: SavedLayoutValid[] = [];
  for (const e of entries) {
    if (!e || typeof e !== "object" || !("name" in e) || typeof e.name !== "string") continue;
    if (!e.name.trim() || names.has(e.name)) continue;
    names.add(e.name);
    const snapshot = sanitizeLayoutSnapshot("layout" in e ? e.layout : null);
    moved.push({ id: newLayoutId(), name: e.name, toolWindows: toArrangement(snapshot) });
  }
  if (moved.length) await writeSaved([...saved, ...moved]);
  persistentState.removeItem(LEGACY_STORAGE_KEY);
}

/** A name for Save Current Layout as… that no layout has yet. */
export function suggestedLayoutName(): string {
  const { saved } = layoutSettings();
  const active = saved.find((l) => l.id === useActiveLayout.getState().id);
  return active ? active.name : uniqueLayoutName("Layout", saved);
}

/** Keeps the checked layout honest: one deleted in another window is no longer active here. */
export function installLayoutTracking(): () => void {
  return useProject.subscribe((s, prev) => {
    if (s.settings?.layouts === prev.settings?.layouts) return;
    const id = useActiveLayout.getState().id;
    if (id && !isOfficialLayout(id) && !layoutSettings(s.settings).saved.some((l) => l.id === id))
      useActiveLayout.setState({ id: null });
  });
}

/** Whether the tool windows no longer show the active layout's windows (the switcher marks it modified). */
export function useLayoutModified(): boolean {
  const id = useActiveLayout((s) => s.id);
  const layouts = useProject((s) => s.settings?.layouts);
  const visible = useToolWindowLayout((s) => s.distractionFreeStash ?? s.visible);
  const centerBottom = useToolWindowLayout((s) => s.centerBottom);
  const official = officialLayoutById(id);
  if (official) {
    const expected = official.snapshot();
    const slotChanged = SLOTS.some((slot) => expected.visible[slot] !== visible[slot]);
    const expectedBottom = expected.centerBottom?.active ?? null;
    return slotChanged || expectedBottom !== (centerBottom?.active ?? null);
  }
  const layout = id ? validateLayouts(layouts).saved.find((l) => l.id === id) : undefined;
  if (!layout) return false;
  const expected = sanitizeLayoutSnapshot(layout.toolWindows).visible;
  return SLOTS.some((slot) => expected[slot] !== visible[slot]);
}

/** Switches layout if `path` matches an enabled file-type auto-switch rule (e.g. `.flow`, `.excalidraw` → Flow Canvas). */
export async function applyFileTypeLayoutForPath(path: string | null | undefined): Promise<boolean> {
  if (!path) return false;
  const targetLayoutId = matchFileTypeLayout(path, layoutSettings());
  if (!targetLayoutId || useActiveLayout.getState().id === targetLayoutId) return false;
  return restoreLayout(targetLayoutId);
}

function activeTabFilePath(): string | null {
  const s = useTabs.getState();
  const pane = s.panes[s.activePane];
  const tab = pane?.tabs.find((t) => t.id === pane.active);
  return tab?.input.path ?? null;
}

/** Watches active editor tab changes and automatically switches layouts for matching file types. */
export function installFileTypeLayoutSync(): () => void {
  let lastPath = activeTabFilePath();
  if (lastPath) void applyFileTypeLayoutForPath(lastPath);
  return useTabs.subscribe(() => {
    const nextPath = activeTabFilePath();
    if (nextPath === lastPath) return;
    lastPath = nextPath;
    if (nextPath) void applyFileTypeLayoutForPath(nextPath);
  });
}
