/**
 * Tool window layout state, IDEA semantics: each side (left / right / bottom)
 * has a primary and a split area, each showing at most one window; showing
 * another window in the same area replaces it. Layout (visible windows,
 * sizes, split ratios, placements) is persisted per project root in UI state.
 */
import { create } from "zustand";
import { setContext } from "@/platform/context";
import { persistentState } from "@/platform/persistentState";
import { useProject } from "@/platform/project";
import {
  useContributions,
  type ToolWindowAnchor,
  type ToolWindowContribution,
  type ToolWindowService,
} from "../contributions";
import { focusEditor } from "../focus";

export const ANCHORS: readonly ToolWindowAnchor[] = ["left", "bottom", "right"];

/** Where a window docks: a side's primary area, or its split area (IDEA's `isSplit`). */
export type ToolWindowSlot = ToolWindowAnchor | `${ToolWindowAnchor}-split`;
export const SLOTS: readonly ToolWindowSlot[] = [
  "left",
  "left-split",
  "bottom",
  "bottom-split",
  "right",
  "right-split",
];
export type SlotRecord = Record<ToolWindowSlot, string | null>;

export const DEFAULT_SIZES: Record<ToolWindowAnchor, number> = { left: 240, right: 300, bottom: 280 };
/** Share of a side taken by its primary area when both areas show (IDEA's sideWeight). */
export const DEFAULT_SPLIT = 0.5;
const DEFAULT_SPLITS: Record<ToolWindowAnchor, number> = {
  left: DEFAULT_SPLIT,
  right: DEFAULT_SPLIT,
  bottom: DEFAULT_SPLIT,
};
const NONE: SlotRecord = {
  left: null,
  "left-split": null,
  bottom: null,
  "bottom-split": null,
  right: null,
  "right-split": null,
};
const DEFAULT_VISIBLE: SlotRecord = { ...NONE, left: "project" };
const STORAGE_PREFIX = "thoughtworks.layout.v1:";
/** Stored layout format: 1 = one area per side (no `v` field), 2 = primary + split areas. */
const LAYOUT_VERSION = 2;

/**
 * Options › View Mode: `dockUnpinned` docks like
 * `dockPinned` but hides once focus moves to the editor or another tool window;
 * `undock` shows over the editor without resizing it and hides the same way.
 */
export type ToolWindowViewMode = "dockPinned" | "dockUnpinned" | "undock" | "float" | "window";

export function isDetachedMode(mode: ToolWindowViewMode): mode is "float" | "window" {
  return mode === "float" || mode === "window";
}

/** User placement of a tool window (dragged on the stripes / "Move To"), overriding the contribution. */
export interface ToolWindowPlacement {
  anchor: ToolWindowAnchor;
  /** Split area; unset: the contribution's `secondary` when on its own side, else primary. */
  split?: boolean;
  order?: number;
}

/** Built-in panel id for the file editor area (behaves like any other panel: can detach, move, or attach). */
export const EDITOR_PANEL_ID = "editor";

/** A detached floating panel hosting one or more tool windows (managed as sub-tabs when `tabs.length >= 2`). */
export interface DetachedPanel {
  id: string;
  tabs: string[];
  active: string;
  x: number;
  y: number;
  width: number;
  height: number;
  z: number;
  visible: boolean;
}

/** A docked panel group combining multiple tool windows into sub-tabs inside one dock slot. */
export interface PanelGroup {
  tabs: string[];
  active: string;
}

/** The two independent regions of the center workbench area: Center Top (`center`) and Center Bottom (`center-bottom`). */
export type CenterRegion = "center" | "center-bottom";

/** One region of the center workbench area: hosts panels managed via sub-tabs when `tabs.length >= 2`. */
export interface CenterArea {
  tabs: string[];
  active: string | null;
}

const DEFAULT_CENTER: CenterArea = { tabs: [EDITOR_PANEL_ID], active: EDITOR_PANEL_ID };
const EMPTY_CENTER: CenterArea = { tabs: [], active: null };
export const DEFAULT_CENTER_SPLIT = 0.6;

function isKnownPanel(id: string): boolean {
  return id === EDITOR_PANEL_ID || useContributions.getState().toolWindows.has(id);
}

export function slotOf(tw: Pick<ToolWindowContribution, "anchor" | "secondary">): ToolWindowSlot {
  return tw.secondary ? `${tw.anchor}-split` : tw.anchor;
}

export function slotAnchor(slot: ToolWindowSlot): ToolWindowAnchor {
  return slot.replace("-split", "") as ToolWindowAnchor;
}

export function isSplitSlot(slot: ToolWindowSlot): boolean {
  return slot.endsWith("-split");
}

export interface ToolWindowLayoutState {
  scope: string;
  detachedWindows: readonly string[];
  stashedDetachedWindows: readonly string[];
  distractionFreeDetachedWindows: readonly string[];
  visible: SlotRecord;
  sizes: Record<ToolWindowAnchor, number>;
  /** Remember size for each tool window: the last size of each window along its side (persisted). */
  windowSizes: Readonly<Record<string, number>>;
  /** Per side: the primary area's share when both areas show. */
  splits: Record<ToolWindowAnchor, number>;
  maximized: ToolWindowAnchor | null;
  /** Per-window maximized preference: remembered across hide/show and reloads until restored (persisted). */
  maximizedWindows: Readonly<Record<string, boolean>>;
  /** Tool window containing DOM focus. */
  focused: string | null;
  /** Most recently activated window (target of Shift+Escape). */
  lastActive: string | null;
  /** Windows shown at least once; kept mounted while hidden in their area. */
  mounted: ReadonlySet<string>;
  /** Bumped to ask a panel to take focus. */
  focusRequest: { id: string; seq: number } | null;
  /** Visible set stashed by "Hide All" so pressing it again restores. */
  stashed: SlotRecord | null;
  stashedMaximized: ToolWindowAnchor | null;
  /** Visible detached panel ids stashed by "Hide All" so pressing it again restores. */
  stashedDetached: readonly string[] | null;
  /** Per-window placement overrides (persisted). */
  placements: Readonly<Record<string, ToolWindowPlacement>>;
  /** User choice of stripe buttons (opened → added, "Hide" → removed); persisted. */
  stripeButtons: Readonly<Record<string, boolean>>;
  /** Per-window View Mode other than Dock Pinned (persisted). */
  viewModes: Readonly<Record<string, ToolWindowViewMode>>;
  /** Detached floating panels, keyed by container id (persisted). */
  detached: Readonly<Record<string, DetachedPanel>>;
  /** Docked multi-panel sub-tab groups, keyed by group id (persisted). */
  groups: Readonly<Record<string, PanelGroup>>;
  /** Center Top workbench area (hosts Editor by default, plus any panels attached/moved here; persisted). */
  center: CenterArea;
  /** Center Bottom workbench area (independent split region below Center Top; persisted). */
  centerBottom: CenterArea;
  /** Share of the center column given to Center Top when both Center Top and Center Bottom are shown. */
  centerSplit: number;
  /** Layout before Distraction Free Mode; restored on exit and persisted in place of `visible` meanwhile. */
  distractionFreeStash: SlotRecord | null;
  /** Side windows a narrow window hides; reopened from the stripe, put back when it widens, never saved. */
  narrowStash: Partial<SlotRecord> | null;
  /** Bumped each time a project's layout loads, even for the project that was already loaded. */
  layoutLoads: number;
}

const initial = (): ToolWindowLayoutState => ({
  scope: "",
  detachedWindows: [],
  stashedDetachedWindows: [],
  distractionFreeDetachedWindows: [],
  visible: { ...DEFAULT_VISIBLE },
  sizes: { ...DEFAULT_SIZES },
  windowSizes: {},
  splits: { ...DEFAULT_SPLITS },
  maximized: null,
  maximizedWindows: {},
  focused: null,
  lastActive: null,
  mounted: new Set(Object.values(DEFAULT_VISIBLE).filter((v): v is string => !!v)),
  focusRequest: null,
  stashed: null,
  stashedMaximized: null,
  stashedDetached: null,
  placements: {},
  stripeButtons: {},
  viewModes: {},
  detached: {},
  groups: {},
  center: { tabs: [...DEFAULT_CENTER.tabs], active: DEFAULT_CENTER.active },
  centerBottom: { tabs: [...EMPTY_CENTER.tabs], active: EMPTY_CENTER.active },
  centerSplit: DEFAULT_CENTER_SPLIT,
  distractionFreeStash: null,
  narrowStash: null,
  layoutLoads: 0,
});

export const useToolWindowLayout = create<ToolWindowLayoutState>(initial);

let focusSeq = 0;

/** The contribution with the user's placement applied. */
export function placed(
  tw: ToolWindowContribution,
  placements: Readonly<Record<string, ToolWindowPlacement>>,
): ToolWindowContribution {
  const p = placements[tw.id];
  if (!p) return tw;
  const secondary = p.split ?? (p.anchor === tw.anchor && !!tw.secondary);
  return { ...tw, anchor: p.anchor, secondary, order: p.order ?? tw.order };
}

/** The area a registered window docks in, with the user's placement applied. */
export function slotOfId(id: string): ToolWindowSlot | undefined {
  const tw = useContributions.getState().toolWindows.get(id);
  return tw && slotOf(placed(tw, useToolWindowLayout.getState().placements));
}

export function anchorOf(id: string): ToolWindowAnchor | undefined {
  const slot = slotOfId(id);
  return slot && slotAnchor(slot);
}

/** The other area of the same side. */
function partnerSlot(slot: ToolWindowSlot): ToolWindowSlot {
  return isSplitSlot(slot) ? slotAnchor(slot) : `${slot as ToolWindowAnchor}-split`;
}

const byOrder = (a: ToolWindowContribution, b: ToolWindowContribution) =>
  (a.order ?? 100) - (b.order ?? 100) || a.title.localeCompare(b.title);

/**
 * Moves a tool window to an area (stripe group / "Move To"), before `before`
 * (or last). Orders of the target area are renumbered so the drop position
 * sticks. A visible window stays visible in its new area (replacing what was
 * shown there).
 */
export function moveToolWindow(id: string, slot: ToolWindowSlot, before: string | null = null) {
  if (!isKnownPanel(id)) return;
  if (id === EDITOR_PANEL_ID) {
    attachToolWindow(EDITOR_PANEL_ID, slot);
    return;
  }
  const contributions = useContributions.getState().toolWindows;
  const s = useToolWindowLayout.getState();
  const oldSlot = slotOfId(id)!;
  const wasDetached = detachedPanelOf(id, s.detached);
  const wasInCenter = s.center.tabs.includes(id) || s.centerBottom.tabs.includes(id);
  const wasVisible = wasDetached
    ? wasDetached.visible && wasDetached.active === id
    : wasInCenter
      ? s.center.active === id || s.centerBottom.active === id
      : s.visible[oldSlot] === id;
  const members = [...contributions.values()]
    .map((w) => placed(w, s.placements))
    .filter((w) => w.id !== id && slotOf(w) === slot)
    .sort(byOrder);
  const at = before ? members.findIndex((w) => w.id === before) : -1;
  const ids = members.map((w) => w.id);
  ids.splice(at >= 0 ? at : ids.length, 0, id);
  const placements: Record<string, ToolWindowPlacement> = { ...s.placements };
  ids.forEach((wid, i) => {
    const order = (i + 1) * 10;
    placements[wid] =
      wid === id
        ? { anchor: slotAnchor(slot), split: isSplitSlot(slot), order }
        : { ...(s.placements[wid] ?? { anchor: contributions.get(wid)!.anchor }), order };
  });
  const visible = { ...s.visible };
  const detached: Record<string, DetachedPanel> = { ...s.detached };
  const groups: Record<string, PanelGroup> = { ...s.groups };
  const center: CenterArea = { tabs: [...s.center.tabs], active: s.center.active };
  const centerBottom: CenterArea = { tabs: [...s.centerBottom.tabs], active: s.centerBottom.active };
  if (wasDetached || wasInCenter || (dockedGroupOf(id, groups) && oldSlot !== slot)) {
    extractFromContainers(id, visible, detached, groups, center, centerBottom);
    if (wasVisible) visible[slot] = id;
  } else if (wasVisible && oldSlot !== slot) {
    visible[oldSlot] = null;
    visible[slot] = id;
  }
  const oldAnchor = slotAnchor(oldSlot);
  const droppedMaximized = wasVisible && s.maximized === oldAnchor && oldAnchor !== slotAnchor(slot);
  let maximizedWindows = s.maximizedWindows;
  if (droppedMaximized && maximizedWindows[id]) {
    const next = { ...maximizedWindows };
    delete next[id];
    maximizedWindows = next;
  }
  update({
    placements,
    visible,
    detached,
    groups,
    center,
    centerBottom,
    maximized: droppedMaximized ? null : s.maximized,
    maximizedWindows,
  });
}

/** Forgets every placement override, stripe button choice, detached panels, groups, center tabs and View Mode ("Restore Default Layout"). */
export function resetToolWindowPlacements() {
  const s = useToolWindowLayout.getState();
  const visible = { ...s.visible };
  // Windows shown in an area they no longer belong to are hidden.
  for (const slot of SLOTS) {
    const id = visible[slot];
    if (id === EDITOR_PANEL_ID) {
      visible[slot] = null;
      continue;
    }
    const tw = id ? useContributions.getState().toolWindows.get(id) : undefined;
    if (tw && slotOf(tw) !== slot) visible[slot] = null;
  }
  for (const id of s.detachedWindows) {
    const tw = useContributions.getState().toolWindows.get(id);
    if (tw) visible[slotOf(tw)] = id;
  }
  update({
    placements: {},
    stripeButtons: {},
    viewModes: {},
    detached: {},
    detachedWindows: [],
    groups: {},
    center: { tabs: [EDITOR_PANEL_ID], active: EDITOR_PANEL_ID },
    centerBottom: { tabs: [], active: null },
    centerSplit: DEFAULT_CENTER_SPLIT,
    stashedDetached: null,
    stashedDetachedWindows: [],
    maximizedWindows: {},
    maximized: null,
    visible,
  });
}

// ---------------------------------------------------------------------------
// Detach / Attach / Multi-Panel Sub-Tab Groups

const DEFAULT_FLOAT_WIDTH = 460;
const DEFAULT_FLOAT_HEIGHT = 520;
export const MIN_FLOAT_WIDTH = 280;
export const MIN_FLOAT_HEIGHT = 200;

/** The detached floating panel hosting tool window `id`, if any. */
export function detachedPanelOf(
  id: string,
  detached: Readonly<Record<string, DetachedPanel>> = useToolWindowLayout.getState().detached,
): DetachedPanel | undefined {
  for (const panel of Object.values(detached)) {
    if (panel.tabs.includes(id)) return panel;
  }
  return undefined;
}

/** Whether tool window `id` is currently detached in a floating panel. */
export function isToolWindowDetached(
  id: string,
  detached: Readonly<Record<string, DetachedPanel>> = useToolWindowLayout.getState().detached,
): boolean {
  return !!detachedPanelOf(id, detached);
}

/** The docked sub-tab group hosting tool window `id`, if any (`[groupId, group]`). */
export function dockedGroupOf(
  id: string,
  groups: Readonly<Record<string, PanelGroup>> = useToolWindowLayout.getState().groups,
): [string, PanelGroup] | undefined {
  for (const entry of Object.entries(groups)) {
    if (entry[1].tabs.includes(id)) return entry;
  }
  return undefined;
}

function nextFloatZ(detached: Readonly<Record<string, DetachedPanel>>): number {
  let max = 0;
  for (const p of Object.values(detached)) if (p.z > max) max = p.z;
  return max + 1;
}

function nextFloatRect(detached: Readonly<Record<string, DetachedPanel>>): {
  x: number;
  y: number;
  width: number;
  height: number;
} {
  const vw = typeof window !== "undefined" && window.innerWidth > 0 ? window.innerWidth : 1280;
  const vh = typeof window !== "undefined" && window.innerHeight > 0 ? window.innerHeight : 800;
  const width = Math.min(DEFAULT_FLOAT_WIDTH, Math.max(MIN_FLOAT_WIDTH, vw - 80));
  const height = Math.min(DEFAULT_FLOAT_HEIGHT, Math.max(MIN_FLOAT_HEIGHT, vh - 120));
  const count = Object.keys(detached).length;
  const step = (count % 6) * 28;
  const baseX = Math.max(24, Math.round((vw - width) / 2) - 40);
  const baseY = Math.max(48, Math.round((vh - height) / 2) - 40);
  return {
    x: Math.min(Math.max(16, baseX + step), Math.max(16, vw - width - 16)),
    y: Math.min(Math.max(44, baseY + step), Math.max(44, vh - height - 16)),
    width,
    height,
  };
}

/** Which center region hosts panel `id`, if any (`"center"` = Center Top, `"center-bottom"` = Center Bottom). */
export function centerRegionOf(
  id: string,
  state: Pick<ToolWindowLayoutState, "center" | "centerBottom"> = useToolWindowLayout.getState(),
): CenterRegion | null {
  if (state.center?.tabs.includes(id)) return "center";
  if (state.centerBottom?.tabs.includes(id)) return "center-bottom";
  return null;
}

/** Whether panel `id` is currently hosted in either center workbench region. */
export function isPanelInCenter(
  id: string,
  center: CenterArea | undefined = useToolWindowLayout.getState().center,
  centerBottom: CenterArea | undefined = useToolWindowLayout.getState().centerBottom,
): boolean {
  return (center?.tabs.includes(id) ?? false) || (centerBottom?.tabs.includes(id) ?? false);
}

/** Sets the vertical split ratio between Center Top and Center Bottom. */
export function setCenterSplit(ratio: number) {
  const s = useToolWindowLayout.getState();
  const v = Math.min(MAX_SPLIT, Math.max(MIN_SPLIT, Math.round(ratio * 1000) / 1000));
  if (!isFinite(v) || s.centerSplit === v) return;
  update({ centerSplit: v });
}

/** Removes `id` from whichever detached panel, docked group, dock slot, or center region currently contains it. */
function extractFromContainers(
  id: string,
  visible: SlotRecord,
  detached: Record<string, DetachedPanel>,
  groups: Record<string, PanelGroup>,
  center: CenterArea,
  centerBottom: CenterArea,
): void {
  for (const area of [center, centerBottom]) {
    if (area.tabs.includes(id)) {
      const remaining = area.tabs.filter((t) => t !== id);
      area.tabs = remaining;
      if (area.active === id) area.active = remaining[0] ?? null;
    }
  }
  const existingDetached = detachedPanelOf(id, detached);
  if (existingDetached) {
    const remaining = existingDetached.tabs.filter((t) => t !== id);
    if (remaining.length === 0) {
      delete detached[existingDetached.id];
    } else {
      detached[existingDetached.id] = {
        ...existingDetached,
        tabs: remaining,
        active: existingDetached.active === id ? remaining[0]! : existingDetached.active,
      };
    }
  }
  const existingGroup = dockedGroupOf(id, groups);
  if (existingGroup) {
    const [gid, group] = existingGroup;
    const remaining = group.tabs.filter((t) => t !== id);
    const nextActive = group.active === id ? remaining[0] : group.active;
    if (remaining.length < 2) {
      delete groups[gid];
    } else {
      groups[gid] = { tabs: remaining, active: nextActive ?? remaining[0]! };
    }
    for (const slot of SLOTS) {
      if (visible[slot] === id) {
        visible[slot] = nextActive ?? null;
      }
    }
  } else {
    for (const slot of SLOTS) {
      if (visible[slot] === id) visible[slot] = null;
    }
  }
}

/** Detaches panel `id` (any tool window or `"editor"`) into its own floating panel. */
export function detachToolWindow(id: string) {
  if (!isKnownPanel(id)) return;
  const s = useToolWindowLayout.getState();
  const currentDetached = detachedPanelOf(id, s.detached);
  if (currentDetached && currentDetached.tabs.length === 1) {
    const z = nextFloatZ(s.detached);
    const mounted = s.mounted.has(id) ? s.mounted : new Set(s.mounted).add(id);
    lastUsed = id;
    update({
      detached: { ...s.detached, [currentDetached.id]: { ...currentDetached, visible: true, z } },
      mounted,
      lastActive: id,
      stashed: null,
      stashedDetached: null,
      focusRequest: { id, seq: ++focusSeq },
    });
    return;
  }

  const visible = { ...s.visible };
  const detached: Record<string, DetachedPanel> = { ...s.detached };
  const groups: Record<string, PanelGroup> = { ...s.groups };
  const center: CenterArea = { tabs: [...s.center.tabs], active: s.center.active };
  const centerBottom: CenterArea = { tabs: [...s.centerBottom.tabs], active: s.centerBottom.active };
  extractFromContainers(id, visible, detached, groups, center, centerBottom);

  const rect = nextFloatRect(detached);
  if (id === EDITOR_PANEL_ID) {
    const vw = typeof window !== "undefined" && window.innerWidth > 0 ? window.innerWidth : 1280;
    rect.width = Math.min(680, Math.max(rect.width, vw - 120));
  }
  const panelId = detached[id] ? `float:${id}:${Date.now()}` : id;
  detached[panelId] = {
    id: panelId,
    tabs: [id],
    active: id,
    ...rect,
    z: nextFloatZ(detached),
    visible: true,
  };
  const mounted = s.mounted.has(id) ? s.mounted : new Set(s.mounted).add(id);
  const stripeButtons =
    id === EDITOR_PANEL_ID || s.stripeButtons[id] ? s.stripeButtons : { ...s.stripeButtons, [id]: true };
  lastUsed = id;
  const maximized = s.maximized && !hasRegisteredVisibleOn(s.maximized, visible, s.placements) ? null : s.maximized;
  update({
    visible,
    detached,
    groups,
    center,
    centerBottom,
    mounted,
    stripeButtons,
    maximized,
    lastActive: id,
    stashed: null,
    stashedDetached: null,
    focusRequest: { id, seq: ++focusSeq },
  });
}

/** Places panel `id` (any tool window or `"editor"`) into Center Top (`"center"`) or Center Bottom (`"center-bottom"`). */
export function attachToolWindowToCenter(id: string, region: CenterRegion = "center", focus = true) {
  if (!isKnownPanel(id)) return;
  const s = useToolWindowLayout.getState();
  const visible = { ...s.visible };
  const detached: Record<string, DetachedPanel> = { ...s.detached };
  const groups: Record<string, PanelGroup> = { ...s.groups };
  const center: CenterArea = { tabs: [...s.center.tabs], active: s.center.active };
  const centerBottom: CenterArea = { tabs: [...s.centerBottom.tabs], active: s.centerBottom.active };
  const target = region === "center-bottom" ? centerBottom : center;

  if (!target.tabs.includes(id)) {
    extractFromContainers(id, visible, detached, groups, center, centerBottom);
    target.tabs.push(id);
  }
  target.active = id;
  const mounted = s.mounted.has(id) ? s.mounted : new Set(s.mounted).add(id);
  const stripeButtons =
    id === EDITOR_PANEL_ID || s.stripeButtons[id] ? s.stripeButtons : { ...s.stripeButtons, [id]: true };
  lastUsed = id;
  update({
    visible,
    detached,
    groups,
    center,
    centerBottom,
    mounted,
    stripeButtons,
    maximized: null,
    lastActive: id,
    stashed: null,
    stashedDetached: null,
    focusRequest: focus ? { id, seq: ++focusSeq } : s.focusRequest,
  });
}

/** Attaches panel `id` back to the workbench (into `slot`, or its home slot / Center for Editor or defaultCenter panels when omitted). */
export function attachToolWindow(id: string, slot?: ToolWindowSlot) {
  if (!isKnownPanel(id)) return;
  if (id === EDITOR_PANEL_ID && !slot) {
    attachToolWindowToCenter(EDITOR_PANEL_ID);
    return;
  }
  const s = useToolWindowLayout.getState();
  if (!slot) {
    const tw = useContributions.getState().toolWindows.get(id);
    if (tw?.defaultCenter && !s.placements[id]) {
      attachToolWindowToCenter(id, "center");
      return;
    }
  }
  const targetSlot = slot ?? slotOfId(id) ?? "right";
  const visible = { ...s.visible };
  const detached: Record<string, DetachedPanel> = { ...s.detached };
  const groups: Record<string, PanelGroup> = { ...s.groups };
  const placements: Record<string, ToolWindowPlacement> = { ...s.placements };
  const center: CenterArea = { tabs: [...s.center.tabs], active: s.center.active };
  const centerBottom: CenterArea = { tabs: [...s.centerBottom.tabs], active: s.centerBottom.active };

  extractFromContainers(id, visible, detached, groups, center, centerBottom);
  if (slot || id === EDITOR_PANEL_ID) {
    placements[id] = {
      ...(placements[id] ?? {}),
      anchor: slotAnchor(targetSlot),
      split: isSplitSlot(targetSlot),
    };
  }
  visible[targetSlot] = id;
  const mounted = s.mounted.has(id) ? s.mounted : new Set(s.mounted).add(id);
  const stripeButtons =
    id === EDITOR_PANEL_ID || s.stripeButtons[id] ? s.stripeButtons : { ...s.stripeButtons, [id]: true };
  const a = slotAnchor(targetSlot);
  lastUsed = id;
  update({
    visible,
    detached,
    groups,
    placements,
    center,
    centerBottom,
    mounted,
    stripeButtons,
    lastActive: id,
    stashed: null,
    stashedDetached: null,
    maximized: s.maximized && s.maximized !== a ? null : s.maximized,
    focusRequest: { id, seq: ++focusSeq },
  });
}

/**
 * Attaches panel `id` into `targetId`'s container so both are managed via sub-tabs:
 * - If `targetId` is in Center, `id` joins Center as a sub-tab.
 * - If `targetId` is detached, `id` joins that floating panel as a sub-tab.
 * - If `targetId` is docked in a side slot, `id` moves to `targetId`'s slot and joins its docked sub-tab group.
 */
export function attachToolWindowToPanel(id: string, targetId: string) {
  if (id === targetId || !isKnownPanel(id) || !isKnownPanel(targetId)) return;

  const s = useToolWindowLayout.getState();
  const visible = { ...s.visible };
  const detached: Record<string, DetachedPanel> = { ...s.detached };
  const groups: Record<string, PanelGroup> = { ...s.groups };
  const placements: Record<string, ToolWindowPlacement> = { ...s.placements };
  const center: CenterArea = { tabs: [...s.center.tabs], active: s.center.active };
  const centerBottom: CenterArea = { tabs: [...s.centerBottom.tabs], active: s.centerBottom.active };

  extractFromContainers(id, visible, detached, groups, center, centerBottom);

  const mounted = new Set(s.mounted);
  mounted.add(id);
  mounted.add(targetId);
  const stripeButtons =
    id === EDITOR_PANEL_ID || s.stripeButtons[id] ? s.stripeButtons : { ...s.stripeButtons, [id]: true };
  lastUsed = id;

  // Target is in Center Top or Center Bottom: add `id` as a sub-tab in that same center region.
  const targetCenter = center.tabs.includes(targetId)
    ? center
    : centerBottom.tabs.includes(targetId)
      ? centerBottom
      : null;
  if (targetCenter) {
    if (!targetCenter.tabs.includes(id)) targetCenter.tabs.push(id);
    targetCenter.active = id;
    update({
      visible,
      detached,
      groups,
      placements,
      center,
      centerBottom,
      mounted,
      stripeButtons,
      maximized: null,
      lastActive: id,
      stashed: null,
      stashedDetached: null,
      focusRequest: { id, seq: ++focusSeq },
    });
    return;
  }

  const targetDetached = detachedPanelOf(targetId, detached);
  if (targetDetached) {
    const tabs = targetDetached.tabs.includes(id) ? targetDetached.tabs : [...targetDetached.tabs, id];
    detached[targetDetached.id] = {
      ...targetDetached,
      tabs,
      active: id,
      visible: true,
      z: nextFloatZ(detached),
    };
    const maximized = s.maximized && !hasRegisteredVisibleOn(s.maximized, visible, placements) ? null : s.maximized;
    update({
      visible,
      detached,
      groups,
      center,
      centerBottom,
      mounted,
      stripeButtons,
      maximized,
      lastActive: id,
      stashed: null,
      stashedDetached: null,
      focusRequest: { id, seq: ++focusSeq },
    });
    return;
  }

  // Target is docked in a side slot: co-locate `id` in target's slot and add to its docked sub-tab group.
  const contributions = useContributions.getState().toolWindows;
  const targetSlot: ToolWindowSlot =
    targetId === EDITOR_PANEL_ID
      ? (SLOTS.find((sl) => visible[sl] === EDITOR_PANEL_ID) ??
          (placements[EDITOR_PANEL_ID]
            ? slotOf({ anchor: placements[EDITOR_PANEL_ID]!.anchor, secondary: placements[EDITOR_PANEL_ID]!.split })
            : "right"))
      : slotOf(placed(contributions.get(targetId)!, placements));
  placements[id] = {
    ...(placements[id] ?? {}),
    anchor: slotAnchor(targetSlot),
    split: isSplitSlot(targetSlot),
  };

  const existingTargetGroup = dockedGroupOf(targetId, groups);
  if (existingTargetGroup) {
    const [gid, group] = existingTargetGroup;
    const tabs = group.tabs.includes(id) ? group.tabs : [...group.tabs, id];
    groups[gid] = { tabs, active: id };
  } else {
    groups[targetId] = { tabs: [targetId, id], active: id };
  }
  visible[targetSlot] = id;
  const a = slotAnchor(targetSlot);
  update({
    visible,
    detached,
    groups,
    placements,
    center,
    centerBottom,
    mounted,
    stripeButtons,
    lastActive: id,
    stashed: null,
    stashedDetached: null,
    maximized: s.maximized && s.maximized !== a ? null : s.maximized,
    focusRequest: { id, seq: ++focusSeq },
  });
}

/** Separates `id` from its multi-tab group (or moves a non-editor panel out of Center back to its dock slot). */
export function ungroupToolWindow(id: string) {
  const s = useToolWindowLayout.getState();
  if ((s.center.tabs.includes(id) || s.centerBottom.tabs.includes(id)) && id !== EDITOR_PANEL_ID) {
    attachToolWindow(id);
    return;
  }
  const groupEntry = dockedGroupOf(id, s.groups);
  if (!groupEntry) return;
  const [gid, group] = groupEntry;
  const remaining = group.tabs.filter((t) => t !== id);
  const groups: Record<string, PanelGroup> = { ...s.groups };
  if (remaining.length < 2) {
    delete groups[gid];
  } else {
    groups[gid] = { tabs: remaining, active: group.active === id ? remaining[0]! : group.active };
  }
  update({ groups });
}

/** Re-attaches every detached floating panel back to the workbench. */
export function attachAllDetachedToolWindows() {
  const s = useToolWindowLayout.getState();
  const panels = Object.values(s.detached);
  if (!panels.length) return;
  const contributions = useContributions.getState().toolWindows;
  const visible = { ...s.visible };
  const groups: Record<string, PanelGroup> = { ...s.groups };
  const placements: Record<string, ToolWindowPlacement> = { ...s.placements };
  const center: CenterArea = { tabs: [...s.center.tabs], active: s.center.active };

  for (const panel of panels) {
    const tabs = panel.tabs.filter((id) => id === EDITOR_PANEL_ID || contributions.has(id));
    if (!tabs.length) continue;
    const active = tabs.includes(panel.active) ? panel.active : tabs[0]!;
    if (tabs.includes(EDITOR_PANEL_ID)) {
      for (const tid of tabs) if (!center.tabs.includes(tid)) center.tabs.push(tid);
      if (panel.visible) center.active = active;
      continue;
    }
    const hostTw = contributions.get(tabs[0]!)!;
    const slot = slotOf(placed(hostTw, placements));
    if (tabs.length >= 2) {
      for (const tid of tabs) {
        placements[tid] = {
          ...(placements[tid] ?? {}),
          anchor: slotAnchor(slot),
          split: isSplitSlot(slot),
        };
      }
      groups[tabs[0]!] = { tabs, active };
    }
    if (panel.visible) visible[slot] = active;
  }
  update({ visible, detached: {}, groups, placements, center, stashedDetached: null });
}

/** Brings a detached floating panel to the front of the floating stack. */
export function bringDetachedToFront(panelId: string) {
  const s = useToolWindowLayout.getState();
  const panel = s.detached[panelId];
  if (!panel) return;
  const max = nextFloatZ(s.detached) - 1;
  if (panel.z >= max && Object.keys(s.detached).length > 0 && panel.z > 0) return;
  update({ detached: { ...s.detached, [panelId]: { ...panel, z: max + 1 } } }, false);
}

/** Updates a detached floating panel's position and/or size (persisted when `save` is true). */
export function updateDetachedPanelRect(
  panelId: string,
  rect: Partial<Pick<DetachedPanel, "x" | "y" | "width" | "height">>,
  save = true,
) {
  const s = useToolWindowLayout.getState();
  const panel = s.detached[panelId];
  if (!panel) return;
  const next: DetachedPanel = {
    ...panel,
    x: rect.x !== undefined ? Math.round(rect.x) : panel.x,
    y: rect.y !== undefined ? Math.round(rect.y) : panel.y,
    width: rect.width !== undefined ? Math.max(MIN_FLOAT_WIDTH, Math.round(rect.width)) : panel.width,
    height: rect.height !== undefined ? Math.max(MIN_FLOAT_HEIGHT, Math.round(rect.height)) : panel.height,
  };
  update({ detached: { ...s.detached, [panelId]: next } }, save);
}

/** Hides a detached floating panel (all its tabs stay grouped and return when reopened). */
export function hideDetachedPanel(panelId: string) {
  const s = useToolWindowLayout.getState();
  const panel = s.detached[panelId];
  if (!panel || !panel.visible) return;
  const hadFocus = panel.tabs.some((id) => s.focused === id || isFocusWithinToolWindow(id));
  update({
    detached: { ...s.detached, [panelId]: { ...panel, visible: false } },
    lastActive: panel.tabs.includes(s.lastActive ?? "") ? null : s.lastActive,
  });
  if (hadFocus) focusActiveCenterOrEditor();
}

export function viewModeOf(
  id: string,
  viewModes: Readonly<Record<string, ToolWindowViewMode>> = useToolWindowLayout.getState().viewModes,
): ToolWindowViewMode {
  return viewModes[id] ?? "dockPinned";
}

/** Detached windows can share a home slot with a visible docked window. */
export function setToolWindowViewMode(id: string, mode: ToolWindowViewMode) {
  const s = useToolWindowLayout.getState();
  if (viewModeOf(id, s.viewModes) === mode) return;
  const viewModes = { ...s.viewModes };
  if (mode === "dockPinned") delete viewModes[id];
  else viewModes[id] = mode;
  if (!isDetachedMode(mode) && !isDetachedMode(viewModeOf(id))) return update({ viewModes });
  const slot = slotOfId(id);
  if (!slot || !(s.visible[slot] === id || s.detachedWindows.includes(id))) return update({ viewModes });
  const detachedWindows = s.detachedWindows.filter((wid) => wid !== id);
  const visible = { ...s.visible };
  if (isDetachedMode(mode)) {
    detachedWindows.push(id);
    if (visible[slot] === id) visible[slot] = null;
  } else visible[slot] = id;
  update({ viewModes, detachedWindows, visible, maximized: s.visible[slot] === id ? null : s.maximized });
}

function storageKey(scope: string) {
  return STORAGE_PREFIX + scope;
}

function readStorage(scope: string): Record<string, unknown> | null {
  try {
    const raw = persistentState.getItem(storageKey(scope));
    const v: unknown = raw ? JSON.parse(raw) : null;
    return v && typeof v === "object" ? (v as Record<string, unknown>) : null;
  } catch {
    return null;
  }
}

/** Whether `scope` (a project root) has an arrangement of its own saved: opened before. */
export function hasStoredToolWindowLayout(scope: string): boolean {
  return readStorage(scope) !== null;
}

function withoutDetachedSessions(ids: readonly string[]) {
  const windows = useContributions.getState().toolWindows;
  return ids.filter((id) => !windows.get(id)?.sessionContent);
}

function persist() {
  const {
    scope,
    visible: current,
    detachedWindows,
    distractionFreeDetachedWindows,
    sizes,
    windowSizes,
    splits,
    placements,
    stripeButtons,
    viewModes,
    detached,
    groups,
    center,
    centerBottom,
    centerSplit,
    maximizedWindows,
    distractionFreeStash,
    narrowStash,
  } = useToolWindowLayout.getState();
  // Distraction Free Mode and a narrow window's collapsed sides are not saved: the layout to restore is.
  const visible = withoutSessionWindows({ ...(distractionFreeStash ?? current), ...narrowStash });
  try {
    persistentState.setItem(
      storageKey(scope),
      JSON.stringify({
        v: LAYOUT_VERSION,
        detachedWindows: withoutDetachedSessions(
          distractionFreeStash ? distractionFreeDetachedWindows : detachedWindows,
        ),
        visible,
        sizes,
        windowSizes,
        splits,
        placements,
        stripeButtons,
        viewModes,
        detached,
        groups,
        center,
        centerBottom,
        centerSplit,
        maximizedWindows,
      }),
    );
  } catch {
    /* storage unavailable */
  }
}

function sanitizeWindowSizes(sizes: unknown): Record<string, number> {
  const out: Record<string, number> = {};
  if (sizes && typeof sizes === "object")
    for (const [id, v] of Object.entries(sizes as Record<string, unknown>))
      if (typeof v === "number" && isFinite(v) && v >= 80 && v <= 4000) out[id] = Math.round(v);
  return out;
}

function sanitizeSizes(sizes: unknown): Record<ToolWindowAnchor, number> {
  const out = { ...DEFAULT_SIZES };
  if (sizes && typeof sizes === "object") {
    for (const a of ANCHORS) {
      const v = (sizes as Record<string, unknown>)[a];
      if (typeof v === "number" && isFinite(v) && v >= 80 && v <= 4000) out[a] = Math.round(v);
    }
  }
  return out;
}

export const MIN_SPLIT = 0.1;
export const MAX_SPLIT = 0.9;

function sanitizeSplits(splits: unknown): Record<ToolWindowAnchor, number> {
  const out = { ...DEFAULT_SPLITS };
  if (splits && typeof splits === "object") {
    for (const a of ANCHORS) {
      const v = (splits as Record<string, unknown>)[a];
      if (typeof v === "number" && v >= MIN_SPLIT && v <= MAX_SPLIT) out[a] = v;
    }
  }
  return out;
}

/**
 * Stored placements. Format 1 had no split areas: `secondary` only picked the
 * lower group of the right stripe, which is now the Right Bottom area; on the
 * left and bottom it meant nothing, so the contribution's default applies.
 */
export function sanitizePlacements(raw: unknown, version = LAYOUT_VERSION): Record<string, ToolWindowPlacement> {
  const out: Record<string, ToolWindowPlacement> = {};
  if (!raw || typeof raw !== "object") return out;
  for (const [id, v] of Object.entries(raw as Record<string, unknown>)) {
    const p = v as { anchor?: unknown; split?: unknown; secondary?: unknown; order?: unknown } | null;
    if (!p || !ANCHORS.includes(p.anchor as ToolWindowAnchor)) continue;
    const anchor = p.anchor as ToolWindowAnchor;
    const split =
      version >= 2
        ? typeof p.split === "boolean"
          ? p.split
          : undefined
        : anchor === "right" && p.secondary
          ? true
          : undefined;
    out[id] = {
      anchor,
      ...(split !== undefined ? { split } : {}),
      ...(typeof p.order === "number" && isFinite(p.order) ? { order: p.order } : {}),
    };
  }
  return out;
}

function sanitizeStripeButtons(raw: unknown): Record<string, boolean> {
  const out: Record<string, boolean> = {};
  if (raw && typeof raw === "object")
    for (const [id, v] of Object.entries(raw as Record<string, unknown>)) if (typeof v === "boolean") out[id] = v;
  return out;
}

function sanitizeViewModes(raw: unknown): Record<string, ToolWindowViewMode> {
  const out: Record<string, ToolWindowViewMode> = {};
  if (raw && typeof raw === "object")
    for (const [id, v] of Object.entries(raw as Record<string, unknown>))
      if (v === "dockUnpinned" || v === "undock" || v === "float" || v === "window") out[id] = v;
  return out;
}

function sanitizeDetached(raw: unknown): Record<string, DetachedPanel> {
  const out: Record<string, DetachedPanel> = {};
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return out;
  const seen = new Set<string>();
  for (const [key, v] of Object.entries(raw as Record<string, unknown>)) {
    const p = v as Partial<DetachedPanel> | null;
    if (!p || !Array.isArray(p.tabs)) continue;
    const tabs = p.tabs.filter((t): t is string => typeof t === "string" && !seen.has(t));
    if (!tabs.length) continue;
    tabs.forEach((t) => seen.add(t));
    const active = typeof p.active === "string" && tabs.includes(p.active) ? p.active : tabs[0]!;
    out[key] = {
      id: typeof p.id === "string" && p.id ? p.id : key,
      tabs,
      active,
      x: typeof p.x === "number" && isFinite(p.x) ? Math.round(p.x) : 80,
      y: typeof p.y === "number" && isFinite(p.y) ? Math.round(p.y) : 80,
      width:
        typeof p.width === "number" && isFinite(p.width)
          ? Math.max(MIN_FLOAT_WIDTH, Math.min(4000, Math.round(p.width)))
          : DEFAULT_FLOAT_WIDTH,
      height:
        typeof p.height === "number" && isFinite(p.height)
          ? Math.max(MIN_FLOAT_HEIGHT, Math.min(4000, Math.round(p.height)))
          : DEFAULT_FLOAT_HEIGHT,
      z: typeof p.z === "number" && isFinite(p.z) ? Math.max(1, Math.round(p.z)) : 1,
      visible: p.visible !== false,
    };
  }
  return out;
}

function sanitizeGroups(raw: unknown, detached: Readonly<Record<string, DetachedPanel>>): Record<string, PanelGroup> {
  const out: Record<string, PanelGroup> = {};
  if (!raw || typeof raw !== "object") return out;
  const seen = new Set<string>();
  for (const p of Object.values(detached)) p.tabs.forEach((t) => seen.add(t));
  for (const [key, v] of Object.entries(raw as Record<string, unknown>)) {
    const g = v as Partial<PanelGroup> | null;
    if (!g || !Array.isArray(g.tabs)) continue;
    const tabs = g.tabs.filter((t): t is string => typeof t === "string" && !seen.has(t));
    if (tabs.length < 2) continue;
    tabs.forEach((t) => seen.add(t));
    const active = typeof g.active === "string" && tabs.includes(g.active) ? g.active : tabs[0]!;
    out[key] = { tabs, active };
  }
  return out;
}

function sanitizeMaximizedWindows(raw: unknown): Record<string, boolean> {
  const out: Record<string, boolean> = {};
  if (raw && typeof raw === "object")
    for (const [id, v] of Object.entries(raw as Record<string, unknown>)) if (v === true) out[id] = true;
  return out;
}

function sanitizeVisible(raw: unknown): SlotRecord {
  if (!raw || typeof raw !== "object") return { ...DEFAULT_VISIBLE };
  const out = { ...NONE };
  for (const slot of SLOTS) {
    const v = (raw as Record<string, unknown>)[slot];
    out[slot] = typeof v === "string" ? v : null;
  }
  return out;
}

/** `visible` without the windows whose content doesn't outlive the project window (Run, Debug). */
function withoutSessionWindows(visible: SlotRecord): SlotRecord {
  const windows = useContributions.getState().toolWindows;
  const out = { ...visible };
  for (const slot of SLOTS) {
    const id = out[slot];
    if (id && windows.get(id)?.sessionContent) out[slot] = null;
  }
  return out;
}

/**
 * Moves visible windows recorded in an area they don't dock in (a layout
 * saved before a window became split, or before split areas existed) to
 * their area, unless that area already shows another window. Null: no change.
 */
function reconcile(visible: SlotRecord, placements: Readonly<Record<string, ToolWindowPlacement>>): SlotRecord | null {
  const windows = useContributions.getState().toolWindows;
  let out: SlotRecord | null = null;
  for (const slot of SLOTS) {
    const id = visible[slot];
    const tw = id ? windows.get(id) : undefined;
    if (!tw) continue;
    const home = slotOf(placed(tw, placements));
    if (home === slot) continue;
    out ??= { ...visible };
    out[slot] = null;
    if (!out[home]) out[home] = id;
  }
  return out;
}

function sanitizeCenterArea(raw: unknown, seen: Set<string>, fallback: CenterArea): CenterArea {
  if (!raw || typeof raw !== "object") {
    return { tabs: [...fallback.tabs], active: fallback.active };
  }
  const c = raw as Partial<CenterArea>;
  const tabs = Array.isArray(c.tabs)
    ? c.tabs.filter((t): t is string => typeof t === "string" && !seen.has(t) && (seen.add(t), true))
    : [...fallback.tabs];
  const active = typeof c.active === "string" && tabs.includes(c.active) ? c.active : (tabs[0] ?? null);
  return { tabs, active };
}

/** Loads the layout saved for `scope` (a project root; "" without a project), or seeds it from a fallback layout. */
export function loadToolWindowLayout(scope: string, fallback?: ToolWindowLayoutSnapshot) {
  const saved = readStorage(scope);
  const version = typeof saved?.v === "number" ? saved.v : 1;
  const raw = saved ?? (fallback as Record<string, unknown> | undefined);
  const placements = sanitizePlacements(raw?.placements, version);
  const detached = sanitizeDetached(saved?.detached);
  const groups = sanitizeGroups(saved?.groups, detached);
  const viewModes = sanitizeViewModes(raw?.viewModes);
  const rawDetachedWindows = Array.isArray(raw?.detachedWindows)
    ? raw.detachedWindows
    : Array.isArray(saved?.detached)
      ? saved.detached
      : [];
  const detachedWindows = withoutDetachedSessions([
    ...new Set(
      rawDetachedWindows.filter(
        (id): id is string => typeof id === "string" && isDetachedMode(viewModeOf(id, viewModes)),
      ),
    ),
  ]);
  let visible = withoutSessionWindows(sanitizeVisible(raw?.visible));
  visible = reconcile(visible, placements) ?? visible;
  const seen = new Set<string>();
  for (const p of Object.values(detached)) p.tabs.forEach((t) => seen.add(t));
  const centerBottom = sanitizeCenterArea(raw?.centerBottom, seen, EMPTY_CENTER);
  const editorElsewhere =
    !!detachedPanelOf(EDITOR_PANEL_ID, detached) ||
    Object.values(visible).includes(EDITOR_PANEL_ID) ||
    centerBottom.tabs.includes(EDITOR_PANEL_ID);
  const center = sanitizeCenterArea(raw?.center, seen, editorElsewhere ? EMPTY_CENTER : DEFAULT_CENTER);
  const rawCenterSplit = raw?.centerSplit;
  const centerSplit =
    typeof rawCenterSplit === "number" && rawCenterSplit >= MIN_SPLIT && rawCenterSplit <= MAX_SPLIT
      ? rawCenterSplit
      : DEFAULT_CENTER_SPLIT;
  const mounted = new Set(Object.values(visible).filter((v): v is string => !!v));
  for (const p of Object.values(detached)) if (p.visible) mounted.add(p.active);
  if (center.active) mounted.add(center.active);
  if (centerBottom.active) mounted.add(centerBottom.active);
  useToolWindowLayout.setState({
    ...initial(),
    layoutLoads: useToolWindowLayout.getState().layoutLoads + 1,
    scope,
    visible,
    sizes: sanitizeSizes(raw?.sizes),
    windowSizes: sanitizeWindowSizes(raw?.windowSizes),
    splits: sanitizeSplits(raw?.splits),
    placements,
    stripeButtons: sanitizeStripeButtons(raw?.stripeButtons),
    viewModes,
    detached,
    detachedWindows,
    groups,
    center,
    centerBottom,
    centerSplit,
    maximizedWindows: sanitizeMaximizedWindows(raw?.maximizedWindows),
    mounted,
  });
  publishVisibility();
}

function hasRegisteredVisibleOn(
  anchor: ToolWindowAnchor,
  visible: SlotRecord,
  placements: Readonly<Record<string, ToolWindowPlacement>>,
): boolean {
  const windows = useContributions.getState().toolWindows;
  for (const slot of [anchor, `${anchor}-split`] as const) {
    const id = visible[slot];
    const tw = id ? windows.get(id) : undefined;
    if (tw && slotOf(placed(tw, placements)) === slot) return true;
  }
  return false;
}

/**
 * Keeps the layout in step with tool window registrations: windows that
 * register after the layout loaded get their visibility context, and a
 * visible window recorded in the wrong area moves to its own.
 */
export function installToolWindowLayoutSync(): () => void {
  return useContributions.subscribe((c, prev) => {
    if (c.toolWindows === prev.toolWindows) return;
    const s = useToolWindowLayout.getState();
    const reconciled = reconcile(s.visible, s.placements);
    const nextVisible = reconciled ?? s.visible;
    const clearMaximized = !!s.maximized && !hasRegisteredVisibleOn(s.maximized, nextVisible, s.placements);
    const staleFocused = !!s.focused && !c.toolWindows.has(s.focused);
    const staleLastActive = !!s.lastActive && !c.toolWindows.has(s.lastActive);
    if (staleFocused) setFocusedToolWindow(null);
    if (reconciled || clearMaximized || staleLastActive) {
      const patch: Partial<ToolWindowLayoutState> = {};
      if (reconciled) {
        const mounted = new Set(s.mounted);
        for (const id of Object.values(reconciled)) if (id) mounted.add(id);
        patch.visible = reconciled;
        patch.mounted = mounted;
      }
      if (clearMaximized) patch.maximized = null;
      if (staleLastActive) patch.lastActive = null;
      update(patch, !!reconciled && !!s.scope && !s.distractionFreeStash);
    } else publishVisibility();
    if (staleFocused) focusActiveCenterOrEditor();
  });
}

function publishVisibility() {
  const { visible, placements, maximized, detached, detachedWindows, center, centerBottom } =
    useToolWindowLayout.getState();
  const effectiveMax = maximized && hasRegisteredVisibleOn(maximized, visible, placements) ? maximized : null;
  for (const tw of useContributions.getState().toolWindows.values()) {
    const float = detachedPanelOf(tw.id, detached);
    if (float) {
      setContext(`toolWindow.${tw.id}.visible`, float.visible && float.active === tw.id);
      continue;
    }
    if (center?.tabs.includes(tw.id)) {
      setContext(`toolWindow.${tw.id}.visible`, !effectiveMax && center.active === tw.id);
      continue;
    }
    if (centerBottom?.tabs.includes(tw.id)) {
      setContext(`toolWindow.${tw.id}.visible`, !effectiveMax && centerBottom.active === tw.id);
      continue;
    }
    const window = placed(tw, placements);
    setContext(
      `toolWindow.${tw.id}.visible`,
      detachedWindows.includes(tw.id) ||
        ((!effectiveMax || effectiveMax === window.anchor) && visible[slotOf(window)] === tw.id),
    );
  }
}

/** Settings › Appearance › Remember size for each tool window (off by default, as in IDEA's new UI). */
function rememberEachSize(): boolean {
  return useProject.getState().settings?.appearance?.rememberToolWindowSizes === true;
}

/** Settings › Appearance › Hide open tool windows on shortcut (off by default, as in IDEA). */
function toggleOnShortcut(): boolean {
  return useProject.getState().settings?.appearance?.toggleToolWindowsOnShortcut === true;
}

/** The windows docked on `anchor`'s areas in `visible`. */
function windowsOn(anchor: ToolWindowAnchor, visible: SlotRecord): string[] {
  return [visible[anchor], visible[`${anchor}-split` as ToolWindowSlot]].filter((id): id is string => !!id);
}

/** A window shown on a side brings back its remembered size. */
function withRememberedSizes(patch: Partial<ToolWindowLayoutState>): Partial<ToolWindowLayoutState> {
  const s = useToolWindowLayout.getState();
  if (!patch.visible || patch.sizes || !rememberEachSize()) return patch;
  let sizes: Record<ToolWindowAnchor, number> | null = null;
  for (const anchor of ANCHORS) {
    const before = windowsOn(anchor, s.visible);
    const shown = windowsOn(anchor, patch.visible).find((id) => !before.includes(id) && s.windowSizes[id]);
    if (shown && s.windowSizes[shown] !== s.sizes[anchor]) {
      sizes ??= { ...s.sizes };
      sizes[anchor] = s.windowSizes[shown]!;
    }
  }
  return sizes ? { ...patch, sizes } : patch;
}

function update(patch: Partial<ToolWindowLayoutState>, save = true) {
  useToolWindowLayout.setState(withRememberedSizes(patch));
  keepNarrowStashToHiddenSides();
  publishVisibility();
  if (save) persist();
}

export function isToolWindowVisible(id: string): boolean {
  const { visible, placements, maximized, detached, detachedWindows, center, centerBottom } =
    useToolWindowLayout.getState();
  const float = detachedPanelOf(id, detached);
  if (float) return float.visible && float.active === id;
  if (center?.tabs.includes(id)) {
    const effectiveMax = maximized && hasRegisteredVisibleOn(maximized, visible, placements) ? maximized : null;
    return !effectiveMax && center.active === id;
  }
  if (centerBottom?.tabs.includes(id)) {
    const effectiveMax = maximized && hasRegisteredVisibleOn(maximized, visible, placements) ? maximized : null;
    return !effectiveMax && centerBottom.active === id;
  }
  if (id === EDITOR_PANEL_ID) {
    return Object.values(visible).includes(EDITOR_PANEL_ID);
  }
  const slot = slotOfId(id);
  const effectiveMax = maximized && hasRegisteredVisibleOn(maximized, visible, placements) ? maximized : null;
  if (slot && detachedWindows.includes(id)) return true;
  return !!slot && (!effectiveMax || effectiveMax === slotAnchor(slot)) && visible[slot] === id;
}

/** Last shown or focused tool window, kept after it is hidden (Jump to Last Tool Window). */
let lastUsed: string | null = null;

/**
 * `seq` of the last focus request that reached its window or was dropped with it. A window with a
 * newer request does not hide as unpinned: a menu that ran the action returns focus to the editor
 * before the window takes it.
 */
let servedFocusSeq = 0;

export function lastUsedToolWindow(): string | null {
  return lastUsed && anchorOf(lastUsed) ? lastUsed : null;
}

/** F12: focus the last used tool window, reopening it if it was hidden. */
export function jumpToLastToolWindow() {
  const id = lastUsedToolWindow() ?? (anchorOf("project") ? "project" : null);
  if (id) focusToolWindow(id);
}

export function showToolWindow(id: string, focus = false) {
  const s = useToolWindowLayout.getState();
  const float = detachedPanelOf(id, s.detached);
  if (float) {
    lastUsed = id;
    const mounted = s.mounted.has(id) ? s.mounted : new Set(s.mounted).add(id);
    update({
      detached: {
        ...s.detached,
        [float.id]: { ...float, active: id, visible: true, z: nextFloatZ(s.detached) },
      },
      stripeButtons:
        id === EDITOR_PANEL_ID || s.stripeButtons[id] ? s.stripeButtons : { ...s.stripeButtons, [id]: true },
      mounted,
      lastActive: id,
      stashed: null,
      stashedDetached: null,
      focusRequest: focus ? { id, seq: ++focusSeq } : s.focusRequest,
    });
    return;
  }
  if (s.center?.tabs.includes(id)) {
    lastUsed = id;
    const mounted = s.mounted.has(id) ? s.mounted : new Set(s.mounted).add(id);
    update({
      center: { ...s.center, active: id },
      mounted,
      maximized: null,
      lastActive: id,
      stashed: null,
      stashedDetached: null,
      focusRequest: focus ? { id, seq: ++focusSeq } : s.focusRequest,
    });
    return;
  }
  if (s.centerBottom?.tabs.includes(id)) {
    lastUsed = id;
    const mounted = s.mounted.has(id) ? s.mounted : new Set(s.mounted).add(id);
    update({
      centerBottom: { ...s.centerBottom, active: id },
      mounted,
      maximized: null,
      lastActive: id,
      stashed: null,
      stashedDetached: null,
      focusRequest: focus ? { id, seq: ++focusSeq } : s.focusRequest,
    });
    return;
  }
  if (id === EDITOR_PANEL_ID) {
    const dockedSlot = SLOTS.find((sl) => s.visible[sl] === EDITOR_PANEL_ID);
    if (dockedSlot) {
      update({ lastActive: id, focusRequest: focus ? { id, seq: ++focusSeq } : s.focusRequest });
      return;
    }
    attachToolWindowToCenter(EDITOR_PANEL_ID, "center", focus);
    return;
  }
  const tw = useContributions.getState().toolWindows.get(id);
  if (tw?.defaultCenter && !s.placements[id] && !dockedGroupOf(id, s.groups)) {
    attachToolWindowToCenter(id, "center", focus);
    return;
  }
  const slot = slotOfId(id);
  if (!slot) return;
  const a = slotAnchor(slot);
  lastUsed = id;
  const wasVisible = isToolWindowVisible(id);
  const detachedWindow = isDetachedMode(viewModeOf(id));
  const nextVisible = detachedWindow ? s.visible : { ...s.visible, [slot]: id };
  const mounted = s.mounted.has(id) ? s.mounted : new Set(s.mounted).add(id);
  const groupEntry = dockedGroupOf(id, s.groups);
  const groups =
    groupEntry && groupEntry[1].active !== id
      ? { ...s.groups, [groupEntry[0]]: { ...groupEntry[1], active: id } }
      : s.groups;
  const nextMaximized =
    !wasVisible && s.maximizedWindows[id]
      ? a
      : s.maximized === a && (wasVisible || windowsOn(a, nextVisible).some((wid) => s.maximizedWindows[wid]))
        ? a
        : null;
  update({
    visible: nextVisible,
    groups,
    detachedWindows: detachedWindow && !s.detachedWindows.includes(id) ? [...s.detachedWindows, id] : s.detachedWindows,
    // Opening a window puts its button on the stripe (IDEA).
    stripeButtons: s.stripeButtons[id] ? s.stripeButtons : { ...s.stripeButtons, [id]: true },
    mounted,
    lastActive: id,
    stashed: null,
    stashedDetached: null,
    stashedDetachedWindows: [],
    maximized: detachedWindow ? s.maximized : nextMaximized,
    focusRequest: focus ? { id, seq: ++focusSeq } : s.focusRequest,
  });
}

export function hideToolWindow(id: string) {
  const s = useToolWindowLayout.getState();
  const float = detachedPanelOf(id, s.detached);
  if (float) {
    if (!float.visible) return;
    hideDetachedPanel(float.id);
    return;
  }
  if (s.detachedWindows.includes(id)) {
    update({
      detachedWindows: s.detachedWindows.filter((wid) => wid !== id),
      lastActive: s.lastActive === id ? null : s.lastActive,
    });
    if (s.focused === id) {
      setFocusedToolWindow(null);
      focusActiveCenterOrEditor();
    }
    return;
  }
  if (s.center?.tabs.includes(id)) {
    if (s.center.active !== id) return;
    const remaining = s.center.tabs.filter((t) => t !== id);
    if (id === EDITOR_PANEL_ID) {
      update({ center: { ...s.center, active: remaining[0] ?? null } });
    } else {
      update({ center: { tabs: remaining, active: remaining[0] ?? null } });
    }
    return;
  }
  if (s.centerBottom?.tabs.includes(id)) {
    if (s.centerBottom.active !== id) return;
    const remaining = s.centerBottom.tabs.filter((t) => t !== id);
    if (id === EDITOR_PANEL_ID) {
      update({ centerBottom: { ...s.centerBottom, active: remaining[0] ?? null } });
    } else {
      update({ centerBottom: { tabs: remaining, active: remaining[0] ?? null } });
    }
    return;
  }
  const slot = id === EDITOR_PANEL_ID ? SLOTS.find((sl) => s.visible[sl] === EDITOR_PANEL_ID) : slotOfId(id);
  if (!slot || s.visible[slot] !== id) return;
  if (s.focusRequest?.id === id) servedFocusSeq = s.focusRequest.seq;
  const hadFocus = s.focused === id || isFocusWithinToolWindow(id);
  const nextVisible = { ...s.visible, [slot]: null };
  // The side stays maximized while its other area still shows a registered window.
  const sideEmpty = !hasRegisteredVisibleOn(slotAnchor(slot), nextVisible, s.placements);
  update({
    visible: nextVisible,
    maximized: s.maximized === slotAnchor(slot) && sideEmpty ? null : s.maximized,
    lastActive: s.lastActive === id ? null : s.lastActive,
  });
  if (hadFocus) {
    const partner = s.visible[partnerSlot(slot)];
    if (s.maximized === slotAnchor(slot) && !sideEmpty && partner) focusToolWindow(partner);
    else focusActiveCenterOrEditor();
  }
}

/** Whether `tw` has a stripe button: the user's choice, else its default. */
export function hasStripeButton(tw: ToolWindowContribution, stripeButtons: Readonly<Record<string, boolean>>): boolean {
  return stripeButtons[tw.id] ?? tw.stripe !== "onUse";
}

/** Stripe button context menu "Hide": closes the window and removes its button (back under "…"). */
export function removeFromStripe(id: string) {
  hideToolWindow(id);
  const s = useToolWindowLayout.getState();
  update({ stripeButtons: { ...s.stripeButtons, [id]: false } });
}

export function toggleToolWindow(id: string) {
  if (isToolWindowVisible(id)) hideToolWindow(id);
  else showToolWindow(id, true);
}

/**
 * The `toolwindow.<id>` action: hidden → show + focus; visible → hide immediately when
 * `toggleToolWindowsOnShortcut` is on, otherwise focus first and hide once focused (IDEA).
 */
export function activateToolWindow(id: string) {
  if (!isToolWindowVisible(id)) showToolWindow(id, true);
  else if (!toggleOnShortcut() && useToolWindowLayout.getState().focused !== id && !isFocusWithinToolWindow(id))
    focusToolWindow(id);
  else hideToolWindow(id);
}

export function focusToolWindow(id: string) {
  if (!isToolWindowVisible(id)) return showToolWindow(id, true);
  update({ focusRequest: { id, seq: ++focusSeq }, lastActive: id }, false);
}

/** Whether Hide All Tool Windows would now restore the windows it hid (nothing visible, a stash kept). */
export function toolWindowsRestorable(
  s: Pick<
    ToolWindowLayoutState,
    "visible" | "stashed" | "detached" | "stashedDetached" | "detachedWindows" | "stashedDetachedWindows"
  > = useToolWindowLayout.getState(),
) {
  const anyDetached = Object.values(s.detached).some((p) => p.visible) || s.detachedWindows.length > 0;
  return (
    (!!s.stashed || !!s.stashedDetached?.length || s.stashedDetachedWindows.length > 0) &&
    !SLOTS.some((slot) => s.visible[slot]) &&
    !anyDetached
  );
}

/** Hides every visible window (docked and detached); called again with nothing visible, restores them. */
export function hideAllToolWindows() {
  const s = useToolWindowLayout.getState();
  const visibleDetached = Object.values(s.detached).filter((p) => p.visible);
  const anyVisible =
    SLOTS.some((slot) => s.visible[slot]) || visibleDetached.length > 0 || s.detachedWindows.length > 0;
  if (anyVisible) {
    const hadFocus = !!s.focused;
    const detached: Record<string, DetachedPanel> = { ...s.detached };
    for (const p of visibleDetached) detached[p.id] = { ...p, visible: false };
    update({
      stashed: { ...s.visible },
      stashedMaximized: s.maximized,
      stashedDetached: visibleDetached.length ? visibleDetached.map((p) => p.id) : null,
      stashedDetachedWindows: s.detachedWindows,
      visible: { ...NONE },
      detached,
      detachedWindows: [],
      maximized: null,
    });
    if (hadFocus) focusActiveCenterOrEditor();
  } else if (s.stashed || s.stashedDetached?.length || s.stashedDetachedWindows.length > 0) {
    const detached: Record<string, DetachedPanel> = { ...s.detached };
    for (const pid of s.stashedDetached ?? []) {
      if (detached[pid]) detached[pid] = { ...detached[pid]!, visible: true };
    }
    update({
      visible: s.stashed ? { ...s.stashed } : s.visible,
      detached,
      detachedWindows: s.stashedDetachedWindows,
      maximized: s.stashedMaximized,
      stashed: null,
      stashedMaximized: null,
      stashedDetached: null,
      stashedDetachedWindows: [],
    });
  }
}

/**
 * Entering Distraction Free Mode: remembers the visible windows and hides
 * them. Windows can still be opened meanwhile (by shortcut); exiting
 * restores the remembered layout. No-op without a project layout loaded.
 */
export function enterDistractionFreeLayout() {
  const s = useToolWindowLayout.getState();
  if (!s.scope || s.distractionFreeStash) return;
  const hadFocus = !!s.focused;
  update({
    distractionFreeDetachedWindows: s.detachedWindows,
    detachedWindows: [],
    distractionFreeStash: { ...s.visible },
    visible: { ...NONE },
    maximized: null,
    stashed: null,
  });
  if (hadFocus) focusActiveCenterOrEditor();
}

export function exitDistractionFreeLayout() {
  const s = useToolWindowLayout.getState();
  if (!s.distractionFreeStash) return;
  const visible = { ...s.distractionFreeStash };
  const mounted = new Set(s.mounted);
  for (const id of Object.values(visible)) if (id) mounted.add(id);
  update({
    visible,
    mounted,
    detachedWindows: s.distractionFreeDetachedWindows,
    distractionFreeDetachedWindows: [],
    distractionFreeStash: null,
    maximized: null,
    stashed: null,
  });
  if (s.focused && !Object.values(visible).includes(s.focused)) focusActiveCenterOrEditor();
}

const SIDE_SLOTS: readonly ToolWindowSlot[] = ["left", "left-split", "right", "right-split"];

/** A side area the user fills while the window is narrow is their choice now, so it leaves the stash. */
function keepNarrowStashToHiddenSides() {
  const { narrowStash, visible } = useToolWindowLayout.getState();
  if (!narrowStash) return;
  const kept: Partial<SlotRecord> = {};
  for (const slot of SIDE_SLOTS) if (narrowStash[slot] && !visible[slot]) kept[slot] = narrowStash[slot];
  if (Object.keys(kept).length === Object.keys(narrowStash).length) return;
  useToolWindowLayout.setState({ narrowStash: Object.keys(kept).length ? kept : null });
}

/**
 * A window too narrow for the side areas to leave the editor any room hides them; their stripe
 * buttons stay, so one click reopens a window. The layout on disk is untouched.
 */
export function collapseSidesForNarrowWindow() {
  const s = useToolWindowLayout.getState();
  if (!s.scope || s.narrowStash || s.distractionFreeStash) return;
  const shown = SIDE_SLOTS.filter((slot) => s.visible[slot]);
  if (!shown.length) return;
  const stash: Partial<SlotRecord> = {};
  const visible = { ...s.visible };
  for (const slot of shown) {
    stash[slot] = s.visible[slot];
    visible[slot] = null;
  }
  const hadFocus = !!s.focused && shown.some((slot) => s.visible[slot] === s.focused);
  update({
    narrowStash: stash,
    visible,
    maximized: s.maximized === "bottom" ? s.maximized : null,
    lastActive: shown.some((slot) => s.visible[slot] === s.lastActive) ? null : s.lastActive,
  });
  if (hadFocus) focusActiveCenterOrEditor();
}

/** Puts back the side windows a narrow window hid, except in areas the user has since filled. */
export function restoreSidesAfterNarrowWindow() {
  const s = useToolWindowLayout.getState();
  if (!s.narrowStash) return;
  const visible = { ...s.visible };
  const mounted = new Set(s.mounted);
  for (const slot of SIDE_SLOTS) {
    const id = s.narrowStash[slot];
    if (!id || visible[slot]) continue;
    visible[slot] = id;
    mounted.add(id);
  }
  update({ visible, mounted, narrowStash: null });
}

export function hideActiveToolWindow() {
  const s = useToolWindowLayout.getState();
  if (s.maximized && !hasRegisteredVisibleOn(s.maximized, s.visible, s.placements)) {
    update({ maximized: null }, false);
    return;
  }
  const id = s.focused ?? s.lastActive;
  if (id) hideToolWindow(id);
}

/**
 * Hide Side Tool Windows (IDEA's HideSideWindows): hides both areas of the side the active
 * (else last active) window is docked on. Nothing when that window isn't shown.
 */
export function hideSideToolWindows() {
  const s = useToolWindowLayout.getState();
  const id = s.focused ?? s.lastActive;
  const anchor = id && isToolWindowVisible(id) ? anchorOf(id) : undefined;
  if (!anchor) return;
  const side = windowsOn(anchor, s.visible);
  const hadFocus = side.some((w) => s.focused === w || isFocusWithinToolWindow(w));
  update({
    visible: { ...s.visible, [anchor]: null, [`${anchor}-split`]: null },
    maximized: s.maximized === anchor ? null : s.maximized,
    lastActive: s.lastActive && side.includes(s.lastActive) ? null : s.lastActive,
  });
  if (hadFocus) focusActiveCenterOrEditor();
}

export function setToolWindowSize(anchor: ToolWindowAnchor, px: number) {
  const s = useToolWindowLayout.getState();
  const v = Math.round(px);
  if (s.maximized === anchor || v < 80 || s.sizes[anchor] === v) return;
  const shown = windowsOn(anchor, s.visible);
  const windowSizes = rememberEachSize()
    ? { ...s.windowSizes, ...Object.fromEntries(shown.map((id) => [id, v])) }
    : s.windowSizes;
  let maximizedWindows = s.maximizedWindows;
  if (shown.some((id) => maximizedWindows[id])) {
    const next = { ...maximizedWindows };
    for (const id of shown) delete next[id];
    maximizedWindows = next;
  }
  update({ sizes: { ...s.sizes, [anchor]: v }, windowSizes, maximizedWindows });
}

export type ResizeDirection = "left" | "right" | "up" | "down";

/** Pixels per Resize Tool Window step. */
export const RESIZE_STEP = 24;

/** Size change of a window docked at `anchor` for an arrow: moving its inner edge outwards grows it. */
export function resizeDelta(anchor: ToolWindowAnchor, dir: ResizeDirection): number {
  const grow = { left: "right", right: "left", bottom: "up" } as const;
  const shrink = { left: "left", right: "right", bottom: "down" } as const;
  return dir === grow[anchor] ? RESIZE_STEP : dir === shrink[anchor] ? -RESIZE_STEP : 0;
}

/** Window › Resize Tool Window: moves the inner edge of the active tool window by one step. */
export function resizeActiveToolWindow(dir: ResizeDirection) {
  const s = useToolWindowLayout.getState();
  const id = s.focused ?? s.lastActive;
  const anchor = id && isToolWindowVisible(id) ? anchorOf(id) : undefined;
  if (!anchor) return;
  const delta = resizeDelta(anchor, dir);
  if (!delta) return;
  const room = (anchor === "bottom" ? window.innerHeight : window.innerWidth) - 160;
  setToolWindowSize(anchor, Math.min(room, s.sizes[anchor] + delta));
}

/** Share of `anchor`'s side given to its primary area when both areas show. */
export function setToolWindowSplit(anchor: ToolWindowAnchor, ratio: number) {
  const s = useToolWindowLayout.getState();
  const v = Math.min(MAX_SPLIT, Math.max(MIN_SPLIT, Math.round(ratio * 1000) / 1000));
  if (!isFinite(v) || s.splits[anchor] === v) return;
  update({ splits: { ...s.splits, [anchor]: v } });
}

export function toggleMaximizeToolWindow(id: string) {
  if (isDetachedMode(viewModeOf(id))) return;
  const a = anchorOf(id);
  if (!a) return;
  const wasVisible = isToolWindowVisible(id);
  if (!wasVisible) showToolWindow(id, true);
  const s = useToolWindowLayout.getState();
  const maximizing = wasVisible ? s.maximized !== a : true;
  const maximizedWindows = { ...s.maximizedWindows };
  if (maximizing) {
    maximizedWindows[id] = true;
  } else {
    for (const wid of windowsOn(a, s.visible)) delete maximizedWindows[wid];
    delete maximizedWindows[id];
  }
  update({ maximized: maximizing ? a : null, maximizedWindows, focusRequest: { id, seq: ++focusSeq } });
}

/** Reveals the editor when navigation opens or focuses an editor tab. */
export function restoreMaximizedToolWindow() {
  const maximized = !!useToolWindowLayout.getState().maximized;
  if (maximized) update({ maximized: null }, false);
  return maximized;
}

/** Whether the Editor panel is currently visible and active without switching any tab. */
export function isEditorPanelActive(s: ToolWindowLayoutState = useToolWindowLayout.getState()): boolean {
  const effectiveMax = s.maximized && hasRegisteredVisibleOn(s.maximized, s.visible, s.placements) ? s.maximized : null;
  if (s.center?.tabs.includes(EDITOR_PANEL_ID)) {
    return !effectiveMax && s.center.active === EDITOR_PANEL_ID;
  }
  if (s.centerBottom?.tabs.includes(EDITOR_PANEL_ID)) {
    return !effectiveMax && s.centerBottom.active === EDITOR_PANEL_ID;
  }
  const float = detachedPanelOf(EDITOR_PANEL_ID, s.detached);
  if (float) return float.visible && float.active === EDITOR_PANEL_ID;
  const groupEntry = dockedGroupOf(EDITOR_PANEL_ID, s.groups);
  if (groupEntry) return groupEntry[1].active === EDITOR_PANEL_ID && isToolWindowVisible(EDITOR_PANEL_ID);
  return Object.values(s.visible).includes(EDITOR_PANEL_ID);
}

/**
 * Passive focus restoration (closing popups/menus/dialogs like Settings, or hiding a side tool window):
 * focuses the editor only if the editor is already active; otherwise keeps the active center panel
 * (e.g. Agents or LLM Wiki) instead of forcibly switching to the editor.
 */
export function focusActiveCenterOrEditor() {
  const s = useToolWindowLayout.getState();
  if (isEditorPanelActive(s)) {
    focusEditor();
    return;
  }
  const centerActive = s.center?.active;
  if (centerActive && centerActive !== EDITOR_PANEL_ID && isToolWindowVisible(centerActive)) {
    focusToolWindow(centerActive);
    return;
  }
  const centerBottomActive = s.centerBottom?.active;
  if (centerBottomActive && centerBottomActive !== EDITOR_PANEL_ID && isToolWindowVisible(centerBottomActive)) {
    focusToolWindow(centerBottomActive);
  }
}

/**
 * Ensures the Editor panel is visible and active (e.g. when Center or a floating/docked
 * group is currently showing another tab such as Agents). Returns true if layout visibility changed.
 */
export function ensureEditorVisible(): boolean {
  const restored = restoreMaximizedToolWindow();
  const s = useToolWindowLayout.getState();
  if (s.center.tabs.includes(EDITOR_PANEL_ID)) {
    if (s.center.active !== EDITOR_PANEL_ID) {
      showToolWindow(EDITOR_PANEL_ID, false);
      return true;
    }
    return restored;
  }
  if (s.centerBottom.tabs.includes(EDITOR_PANEL_ID)) {
    if (s.centerBottom.active !== EDITOR_PANEL_ID) {
      showToolWindow(EDITOR_PANEL_ID, false);
      return true;
    }
    return restored;
  }
  const float = detachedPanelOf(EDITOR_PANEL_ID, s.detached);
  if (float) {
    if (!float.visible || float.active !== EDITOR_PANEL_ID) {
      showToolWindow(EDITOR_PANEL_ID, false);
      return true;
    }
    return restored;
  }
  const groupEntry = dockedGroupOf(EDITOR_PANEL_ID, s.groups);
  if (groupEntry) {
    if (groupEntry[1].active !== EDITOR_PANEL_ID || !isToolWindowVisible(EDITOR_PANEL_ID)) {
      showToolWindow(EDITOR_PANEL_ID, false);
      return true;
    }
    return restored;
  }
  if (!Object.values(s.visible).includes(EDITOR_PANEL_ID)) {
    showToolWindow(EDITOR_PANEL_ID, false);
    return true;
  }
  return restored;
}

/**
 * Focus moved to tool window `id`, or (`id` null) out of the tool windows; `editor`:
 * into the editor area. Unpinned and undocked windows hide when focus lands in the
 * editor or another tool window, not when it goes to a popup, menu or dialog.
 */
export function setFocusedToolWindow(id: string | null, editor = false) {
  const s = useToolWindowLayout.getState();
  const request = s.focusRequest;
  if (id && request?.id === id) servedFocusSeq = request.seq;
  if (s.focused !== id) {
    if (id) lastUsed = id;
    useToolWindowLayout.setState({ focused: id, lastActive: id ?? s.lastActive });
    setContext("toolWindowFocus", !!id);
    setContext("activeToolWindow", id ?? "");
  }
  if (!id && !editor) return;
  for (const slot of SLOTS) {
    const shown = useToolWindowLayout.getState().visible[slot];
    const pending = request?.id === shown && request.seq !== servedFocusSeq;
    const mode = shown && viewModeOf(shown);
    if (shown && shown !== id && !pending && (mode === "dockUnpinned" || mode === "undock")) hideToolWindow(shown);
  }
}

function isFocusWithinToolWindow(id: string): boolean {
  if (typeof document === "undefined") return false;
  const el = document.activeElement?.closest?.("[data-toolwindow]");
  return el?.getAttribute("data-toolwindow") === id;
}

export const toolWindowServiceImpl: ToolWindowService = {
  show: (id, focus) => showToolWindow(id, focus),
  hide: (id, options) => (options?.removeFromStripe ? removeFromStripe(id) : hideToolWindow(id)),
  toggle: toggleToolWindow,
  isVisible: isToolWindowVisible,
};

/** What Window › Tool Window Layouts saves and restores. */
export interface ToolWindowLayoutSnapshot {
  detachedWindows?: string[];
  visible: SlotRecord;
  sizes: Record<ToolWindowAnchor, number>;
  windowSizes: Record<string, number>;
  splits: Record<ToolWindowAnchor, number>;
  placements: Record<string, ToolWindowPlacement>;
  stripeButtons: Record<string, boolean>;
  viewModes: Record<string, ToolWindowViewMode>;
  center?: CenterArea;
  centerBottom?: CenterArea;
  centerSplit?: number;
  maximizedWindows?: Record<string, boolean>;
}

export function toolWindowLayoutSnapshot(): ToolWindowLayoutSnapshot {
  const s = useToolWindowLayout.getState();
  return {
    detachedWindows: [...(s.distractionFreeStash ? s.distractionFreeDetachedWindows : s.detachedWindows)],
    visible: { ...(s.distractionFreeStash ?? s.visible), ...s.narrowStash },
    sizes: { ...s.sizes },
    windowSizes: { ...s.windowSizes },
    splits: { ...s.splits },
    placements: { ...s.placements },
    stripeButtons: { ...s.stripeButtons },
    viewModes: { ...s.viewModes },
    maximizedWindows: { ...s.maximizedWindows },
  };
}

/** Validates a stored snapshot (unknown shape: from storage). */
export function sanitizeLayoutSnapshot(raw: unknown, version = LAYOUT_VERSION): ToolWindowLayoutSnapshot {
  const r = raw && typeof raw === "object" ? (raw as Record<string, unknown>) : {};
  const modes = sanitizeViewModes(r.viewModes);
  const rawDetachedWindows = Array.isArray(r.detachedWindows)
    ? r.detachedWindows
    : Array.isArray(r.detached)
      ? r.detached
      : [];
  return {
    detachedWindows: [
      ...new Set(
        rawDetachedWindows.filter((id): id is string => typeof id === "string" && isDetachedMode(viewModeOf(id, modes))),
      ),
    ],
    visible: sanitizeVisible(r.visible),
    sizes: sanitizeSizes(r.sizes),
    windowSizes: sanitizeWindowSizes(r.windowSizes),
    splits: sanitizeSplits(r.splits),
    placements: sanitizePlacements(r.placements, version),
    stripeButtons: sanitizeStripeButtons(r.stripeButtons),
    viewModes: modes,
    maximizedWindows: sanitizeMaximizedWindows(r.maximizedWindows),
  };
}

/** The built-in layout (Restore Default Layout). */
export function defaultLayoutSnapshot(): ToolWindowLayoutSnapshot {
  return sanitizeLayoutSnapshot(null);
}

/** Applies a saved layout to this project (and persists it as the project's layout). */
export function applyToolWindowLayout(snapshot: ToolWindowLayoutSnapshot) {
  const s = useToolWindowLayout.getState();
  const placements = { ...snapshot.placements };
  // Windows registered later keep their saved area; unknown ones simply never show.
  const visible = reconcile(snapshot.visible, placements) ?? { ...snapshot.visible };
  const center: CenterArea = snapshot.center
    ? { tabs: [...snapshot.center.tabs], active: snapshot.center.active }
    : { tabs: [EDITOR_PANEL_ID], active: EDITOR_PANEL_ID };
  const centerBottom: CenterArea = snapshot.centerBottom
    ? { tabs: [...snapshot.centerBottom.tabs], active: snapshot.centerBottom.active }
    : { tabs: [], active: null };
  const centerSplit =
    typeof snapshot.centerSplit === "number" && snapshot.centerSplit >= MIN_SPLIT && snapshot.centerSplit <= MAX_SPLIT
      ? snapshot.centerSplit
      : DEFAULT_CENTER_SPLIT;
  const mounted = new Set(s.mounted);
  for (const id of Object.values(visible)) if (id) mounted.add(id);
  if (center.active) mounted.add(center.active);
  if (centerBottom.active) mounted.add(centerBottom.active);
  const hadFocus = !!s.focused && !Object.values(visible).includes(s.focused);
  update({
    visible,
    sizes: { ...snapshot.sizes },
    windowSizes: { ...snapshot.windowSizes },
    splits: { ...snapshot.splits },
    placements,
    stripeButtons: { ...snapshot.stripeButtons },
    viewModes: { ...snapshot.viewModes },
    detachedWindows: snapshot.detachedWindows ?? [],
    maximizedWindows: sanitizeMaximizedWindows(snapshot.maximizedWindows),
    mounted,
    detached: {},
    groups: {},
    center,
    centerBottom,
    centerSplit,
    maximized: null,
    stashed: null,
    stashedDetached: null,
    stashedDetachedWindows: [],
    distractionFreeStash: null,
    distractionFreeDetachedWindows: [],
    narrowStash: null,
  });
  if (hadFocus) focusActiveCenterOrEditor();
}

/** Test helper. */
export function resetToolWindowLayout() {
  lastUsed = null;
  useToolWindowLayout.setState(initial());
}
