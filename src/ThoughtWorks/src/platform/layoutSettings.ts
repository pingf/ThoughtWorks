/**
 * Window › Layouts as the UI consumes them (`layouts` in the user's settings.toml):
 * every field present and valid, mirroring `ide-core::layout_settings`. Pure; the
 * workbench applies them (`workbench/layouts.ts`).
 */
import type { NavigationBarPosition } from "@/bindings";

export type LayoutAnchor = "left" | "bottom" | "right";

export interface LayoutPlacement {
  anchor: LayoutAnchor;
  split?: boolean;
  order?: number;
}

/** What a layout restores of the tool windows (the `ToolWindowLayoutSnapshot` of the store). */
export interface ToolWindowArrangement {
  /** Area (`left`, `left-split`, …) → tool window id; empty areas are left out. */
  visible: Record<string, string>;
  sizes: Partial<Record<LayoutAnchor, number>>;
  splits: Partial<Record<LayoutAnchor, number>>;
  placements: Record<string, LayoutPlacement>;
  stripeButtons: Record<string, boolean>;
}

/** The View › Appearance options a layout switches with its tool windows. */
export interface LayoutChrome {
  showMainToolbar: boolean;
  showStatusBar: boolean;
  showToolWindowBars: boolean;
  navigationBar: NavigationBarPosition;
}

export interface SavedLayoutValid {
  id: string;
  name: string;
  toolWindows: ToolWindowArrangement;
  /** Absent: the layout leaves the window chrome as it is. */
  chrome?: LayoutChrome;
}

export interface LayoutFileTypeRule {
  id: string;
  /** Normalized file extensions including leading dot (e.g. `[".flow", ".excalidraw"]`). */
  extensions: string[];
  /** Target layout id (official `builtin.*` or user saved layout id). */
  layoutId: string;
  enabled: boolean;
}

export const DEFAULT_FILE_TYPE_RULES: LayoutFileTypeRule[] = [
  {
    id: "builtin.flow-canvas-files",
    extensions: [".flow", ".excalidraw"],
    layoutId: "builtin.flow-canvas",
    enabled: true,
  },
];

export interface LayoutSettingsValid {
  saved: SavedLayoutValid[];
  /** Id of the layout new projects open with; "" = the built-in layout. */
  defaultLayout: string;
  /** Whether opening a file matching `fileTypeRules` automatically switches to its layout. */
  autoSwitchByFileType: boolean;
  /** File extension → layout auto-switch rules. */
  fileTypeRules: LayoutFileTypeRule[];
}

export const DEFAULT_LAYOUTS: LayoutSettingsValid = {
  saved: [],
  defaultLayout: "",
  autoSwitchByFileType: true,
  fileTypeRules: DEFAULT_FILE_TYPE_RULES,
};

export const CHROME_KEYS = ["showMainToolbar", "showStatusBar", "showToolWindowBars", "navigationBar"] as const;

const ANCHORS: readonly LayoutAnchor[] = ["left", "bottom", "right"];
const NAV_BAR: readonly NavigationBarPosition[] = ["top", "statusBar", "hidden"];

type Obj = Record<string, unknown>;
const obj = (v: unknown): Obj => (v && typeof v === "object" && !Array.isArray(v) ? (v as Obj) : {});
const finite = (v: unknown): v is number => typeof v === "number" && Number.isFinite(v);

function sides(v: unknown, ok: (n: number) => boolean): Partial<Record<LayoutAnchor, number>> {
  const out: Partial<Record<LayoutAnchor, number>> = {};
  const r = obj(v);
  for (const a of ANCHORS) if (finite(r[a]) && ok(r[a])) out[a] = r[a];
  return out;
}

function arrangement(v: unknown): ToolWindowArrangement {
  const r = obj(v);
  const visible: Record<string, string> = {};
  for (const [slot, id] of Object.entries(obj(r.visible))) if (typeof id === "string" && id) visible[slot] = id;
  const placements: Record<string, LayoutPlacement> = {};
  for (const [id, raw] of Object.entries(obj(r.placements))) {
    const p = obj(raw);
    if (!ANCHORS.includes(p.anchor as LayoutAnchor)) continue;
    placements[id] = {
      anchor: p.anchor as LayoutAnchor,
      ...(typeof p.split === "boolean" ? { split: p.split } : {}),
      ...(finite(p.order) ? { order: p.order } : {}),
    };
  }
  const stripeButtons: Record<string, boolean> = {};
  for (const [id, on] of Object.entries(obj(r.stripeButtons))) if (typeof on === "boolean") stripeButtons[id] = on;
  return {
    visible,
    sizes: sides(r.sizes, (n) => n >= 0),
    splits: sides(r.splits, (n) => n > 0 && n < 1),
    placements,
    stripeButtons,
  };
}

function chrome(v: unknown): LayoutChrome | undefined {
  if (!v || typeof v !== "object") return undefined;
  const r = obj(v);
  const bool = (x: unknown) => (typeof x === "boolean" ? x : true);
  return {
    showMainToolbar: bool(r.showMainToolbar),
    showStatusBar: bool(r.showStatusBar),
    showToolWindowBars: bool(r.showToolWindowBars),
    navigationBar: NAV_BAR.includes(r.navigationBar as NavigationBarPosition)
      ? (r.navigationBar as NavigationBarPosition)
      : "statusBar",
  };
}

/** Parses a comma/whitespace-separated extension string into normalized lowercase extensions with leading `.`. */
export function parseFileTypeExtensions(raw: string): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const part of raw.split(/[\s,;]+/)) {
    const trimmed = part.trim().replace(/^\*+/, "").toLowerCase();
    if (!trimmed) continue;
    const ext = trimmed.startsWith(".") ? trimmed : `.${trimmed}`;
    if (ext.length <= 1 || seen.has(ext)) continue;
    seen.add(ext);
    out.push(ext);
  }
  return out;
}

function validateFileTypeRules(raw: unknown): LayoutFileTypeRule[] {
  if (!Array.isArray(raw)) return DEFAULT_FILE_TYPE_RULES.map((r) => ({ ...r, extensions: [...r.extensions] }));
  const seen = new Set<string>();
  const out: LayoutFileTypeRule[] = [];
  for (const item of raw) {
    const r = obj(item);
    if (typeof r.id !== "string" || !r.id || typeof r.layoutId !== "string" || !r.layoutId || seen.has(r.id)) continue;
    seen.add(r.id);
    const exts = Array.isArray(r.extensions)
      ? parseFileTypeExtensions(r.extensions.filter((e): e is string => typeof e === "string").join(","))
      : [];
    out.push({
      id: r.id,
      extensions: exts,
      layoutId: r.layoutId,
      enabled: typeof r.enabled === "boolean" ? r.enabled : true,
    });
  }
  return out;
}

/** Returns the target layout id if `path` matches an enabled file-type auto-switch rule, else `null`. */
export function matchFileTypeLayout(path: string, settings: LayoutSettingsValid): string | null {
  if (!settings.autoSwitchByFileType || !path) return null;
  const lower = path.toLowerCase();
  for (const rule of settings.fileTypeRules) {
    if (!rule.enabled || !rule.layoutId || !rule.extensions.length) continue;
    if (rule.extensions.some((ext) => lower.endsWith(ext))) return rule.layoutId;
  }
  return null;
}

/** Never throws: malformed or repeated entries are dropped, like the backend does. */
export function validateLayouts(raw: unknown): LayoutSettingsValid {
  const r = obj(raw);
  const ids = new Set<string>();
  const saved: SavedLayoutValid[] = [];
  for (const item of Array.isArray(r.saved) ? r.saved : []) {
    const l = obj(item);
    if (typeof l.id !== "string" || !l.id || typeof l.name !== "string" || !l.name.trim() || ids.has(l.id)) continue;
    ids.add(l.id);
    const c = chrome(l.chrome);
    saved.push({ id: l.id, name: l.name, toolWindows: arrangement(l.toolWindows), ...(c ? { chrome: c } : {}) });
  }
  const defaultLayout =
    typeof r.defaultLayout === "string" && (ids.has(r.defaultLayout) || r.defaultLayout.startsWith("builtin."))
      ? r.defaultLayout
      : "";
  const autoSwitchByFileType = typeof r.autoSwitchByFileType === "boolean" ? r.autoSwitchByFileType : true;
  const fileTypeRules = validateFileTypeRules(r.fileTypeRules);
  return { saved, defaultLayout, autoSwitchByFileType, fileTypeRules };
}

/** A name not used by another layout ("Layout", "Layout 2", …). */
export function uniqueLayoutName(base: string, layouts: readonly SavedLayoutValid[], except?: string): string {
  const taken = new Set(layouts.filter((l) => l.id !== except).map((l) => l.name));
  const name = base.trim() || "Layout";
  if (!taken.has(name)) return name;
  for (let i = 2; ; i++) if (!taken.has(`${name} ${i}`)) return `${name} ${i}`;
}

let idSeq = 0;
export const newLayoutId = () => `layout-${Date.now().toString(36)}-${(++idSeq).toString(36)}`;

// ---------------------------------------------------------------------------
// Which layout a project opens with

/** What a layout rule sees of the project being opened. */
export interface LayoutProject {
  root: string;
  name: string;
}

/**
 * Picks the layout a project opens with when it has none of its own: a saved layout's
 * id, or null to defer to the next rule and finally the global default. Rules run by
 * `priority`, highest first (built-in: none yet; plugins or project-type detection
 * register them with `registerLayoutRule`).
 */
export interface LayoutRule {
  id: string;
  priority: number;
  pick(project: LayoutProject, layouts: readonly SavedLayoutValid[]): string | null;
}

const rules = new Map<string, LayoutRule>();

export function registerLayoutRule(rule: LayoutRule): () => void {
  rules.set(rule.id, rule);
  return () => {
    if (rules.get(rule.id) === rule) rules.delete(rule.id);
  };
}

/**
 * The layout to open `project` with, when it has no saved arrangement of its own:
 * the first rule's pick that names a saved layout, else the global default, else
 * null (the built-in layout).
 */
export function resolveStartupLayout(project: LayoutProject, settings: LayoutSettingsValid): SavedLayoutValid | null {
  const picks: (string | null)[] = [];
  for (const rule of [...rules.values()].sort((a, b) => b.priority - a.priority)) {
    try {
      picks.push(rule.pick(project, settings.saved));
    } catch (e) {
      console.warn(`layout rule ${rule.id} failed`, e);
    }
  }
  picks.push(settings.defaultLayout);
  for (const id of picks) {
    const found = id ? settings.saved.find((l) => l.id === id) : undefined;
    if (found) return found;
  }
  return null;
}
