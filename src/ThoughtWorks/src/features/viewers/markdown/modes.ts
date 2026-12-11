/**
 * Markdown editor layout per editor tab: Editor only / Editor and Preview / Preview only. Split
 * panes showing the same file each keep their own.
 */
import { create } from "zustand";
import { persistentState } from "@/platform/persistentState";
import type { LayoutMode } from "../layoutModes";

export type MarkdownMode = LayoutMode;

const DEFAULT_KEY = "thoughtworks.markdown.defaultMode";
const MODES: readonly MarkdownMode[] = ["editor", "split", "preview"];

function storedDefault(): MarkdownMode {
  try {
    const v = persistentState.getItem(DEFAULT_KEY);
    return MODES.includes(v as MarkdownMode) ? (v as MarkdownMode) : "split";
  } catch {
    return "split";
  }
}

interface ModesState {
  byTab: Record<string, MarkdownMode>;
  /** Mode of tabs opened since: the last one chosen. */
  fallback: MarkdownMode;
}

export const useMarkdownModes = create<ModesState>(() => ({ byTab: {}, fallback: storedDefault() }));

export const modeOf = (s: ModesState, tabId: string): MarkdownMode => s.byTab[tabId] ?? s.fallback;

/** Preview Only hides the source editor of `tabId`. */
export const useMarkdownSourceHidden = (tabId: string) => useMarkdownModes((s) => modeOf(s, tabId) === "preview");

/** Fixes a shown tab's mode, so choosing one in another tab doesn't change it. */
export function pinMarkdownMode(tabId: string) {
  if (useMarkdownModes.getState().byTab[tabId]) return;
  useMarkdownModes.setState((s) => ({ byTab: { ...s.byTab, [tabId]: s.fallback } }));
}

export function setMarkdownMode(tabId: string, mode: MarkdownMode) {
  useMarkdownModes.setState((s) => ({ byTab: { ...s.byTab, [tabId]: mode }, fallback: mode }));
  try {
    persistentState.setItem(DEFAULT_KEY, mode);
  } catch {
    // Per-viewer convenience only.
  }
}

const SPLIT_KEY = "thoughtworks.markdown.splitRatio";
const WIDTH_KEY = "thoughtworks.markdown.previewMaxWidth";
/** Editor share (percent) of Editor and Preview; the preview gets the rest. */
export const DEFAULT_SPLIT = 50;
/** Readable width of the preview text; `null` fills the pane. */
export const DEFAULT_PREVIEW_MAX_WIDTH = 980;
export const PREVIEW_MAX_WIDTHS: readonly (number | null)[] = [720, 980, 1200, null];

function stored<T>(key: string, fallback: T, valid: (v: unknown) => v is T): T {
  try {
    const raw = persistentState.getItem(key);
    if (raw === null) return fallback;
    const v: unknown = JSON.parse(raw);
    return valid(v) ? v : fallback;
  } catch {
    return fallback;
  }
}
function persist(key: string, value: unknown) {
  try {
    persistentState.setItem(key, JSON.stringify(value));
  } catch {
    // Per-viewer convenience only.
  }
}
const isSplit = (v: unknown): v is number => typeof v === "number" && v > 0 && v < 100;
const isMaxWidth = (v: unknown): v is number | null => v === null || (typeof v === "number" && v >= 320);

/** Layout of the split editor shared by all Markdown files (as IDEA): editor share and preview text width. */
export const useMarkdownLayout = create<{ split: number; maxWidth: number | null }>(() => ({
  split: stored(SPLIT_KEY, DEFAULT_SPLIT, isSplit),
  maxWidth: stored(WIDTH_KEY, DEFAULT_PREVIEW_MAX_WIDTH, isMaxWidth),
}));

export function setMarkdownSplit(split: number) {
  if (!isSplit(split)) return;
  useMarkdownLayout.setState({ split });
  persist(SPLIT_KEY, split);
}

export function setPreviewMaxWidth(maxWidth: number | null) {
  if (!isMaxWidth(maxWidth)) return;
  useMarkdownLayout.setState({ maxWidth });
  persist(WIDTH_KEY, maxWidth);
}
