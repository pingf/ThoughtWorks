/**
 * Navigation flash: the target of a tool window navigation (Hierarchy,
 * Structure, …) briefly lights up, then keeps a soft highlight until the caret
 * moves or the document changes, so it stays findable while the tool window
 * keeps the focus (and the caret isn't drawn). One flash at a time across
 * editors.
 */
import { StateEffect, StateField, type Extension } from "@codemirror/state";
import { Decoration, EditorView, type DecorationSet } from "@codemirror/view";
import { activeEditor, editorsFor } from "@/editor/api";
import { maybeEditorService } from "@/workbench/contributions";

export interface FlashRange {
  from: number;
  to: number;
}

const setFlash = StateEffect.define<(FlashRange & { id: number }) | null>();

const flashField = StateField.define<DecorationSet>({
  create: () => Decoration.none,
  update(value, tr) {
    for (const e of tr.effects)
      if (e.is(setFlash))
        return e.value
          ? Decoration.set(
              // A fresh attribute per flash: CodeMirror reuses equal marks, which wouldn't replay the animation.
              Decoration.mark({ class: "cm-nav-flash", attributes: { "data-flash": String(e.value.id) } }).range(
                e.value.from,
                e.value.to,
              ),
            )
          : Decoration.none;
    if (value === Decoration.none) return value;
    if (tr.docChanged) return Decoration.none;
    if (tr.selection && !tr.isUserEvent("select.reveal")) return Decoration.none;
    return value;
  },
  provide: (f) => EditorView.decorations.from(f),
});

const flashTheme = EditorView.baseTheme({
  ".cm-nav-flash": {
    borderRadius: "2px",
    backgroundColor: "var(--bg-text-search-result)",
    animation: "cm-nav-flash-in 900ms ease-out",
  },
  "@keyframes cm-nav-flash-in": {
    "0%, 35%": { backgroundColor: "var(--bg-text-search-result-current)" },
    "100%": { backgroundColor: "var(--bg-text-search-result)" },
  },
  "@media (prefers-reduced-motion: reduce)": {
    ".cm-nav-flash": { animation: "none" },
  },
});

function flashExtension(): Extension {
  return [flashField, flashTheme];
}

let nextId = 1;
let flashedView: EditorView | null = null;

/** Clears the current flash, wherever it is. */
export function clearFlash(): void {
  const view = flashedView;
  flashedView = null;
  if (view?.dom.isConnected && view.state.field(flashField, false) !== undefined)
    view.dispatch({ effects: setFlash.of(null) });
}

/** Flashes `range` (an empty one: the word at it) in `view`, replacing any other flash. */
export function flashRange(view: EditorView, range: FlashRange): void {
  const len = view.state.doc.length;
  let from = Math.max(0, Math.min(range.from, len));
  let to = Math.max(from, Math.min(range.to, len));
  if (from === to) {
    const word = view.state.wordAt(from);
    if (word) {
      from = word.from;
      to = word.to;
    }
  }
  if (flashedView !== view) clearFlash();
  flashedView = view;
  if (from === to) {
    if (view.state.field(flashField, false) !== undefined) view.dispatch({ effects: setFlash.of(null) });
    return;
  }
  const effects: StateEffect<unknown>[] = [setFlash.of({ from, to, id: nextId++ })];
  if (view.state.field(flashField, false) === undefined) effects.unshift(StateEffect.appendConfig.of(flashExtension()));
  view.dispatch({ effects });
}

/** The flashed range of `view`, if any (tests). */
export function flashedRange(view: EditorView): FlashRange | null {
  const set = view.state.field(flashField, false);
  const it = set?.iter();
  return it?.value ? { from: it.from, to: it.to } : null;
}

export interface NavTarget {
  path: string;
  /** 0-based line / UTF-16 col of the caret (the start of the flashed range). */
  line: number;
  col: number;
  /** End of the flashed range; without it the word at the caret flashes. */
  endLine?: number;
  endCol?: number;
}

let navSeq = 0;

/**
 * Shows `target` in the editor: opens its file (without taking the focus unless `focus`),
 * puts the caret at its start, scrolls it into view (centred only when it was off-screen)
 * and flashes it. Later calls supersede pending ones.
 */
export async function revealAndFlash(target: NavTarget, options: { focus?: boolean } = {}): Promise<void> {
  const service = maybeEditorService();
  if (!service) return;
  const my = ++navSeq;
  await service.openFile(target.path, {
    selection: { line: target.line, col: target.col },
    center: "offscreen",
    focus: options.focus ?? false,
  });
  const view = await mountedView(target.path, () => my !== navSeq);
  if (!view || my !== navSeq) return;
  const doc = view.state.doc;
  const offset = (line: number, col: number) => {
    const l = doc.line(Math.min(Math.max(1, line + 1), doc.lines));
    return l.from + Math.min(Math.max(0, col), l.length);
  };
  const from = offset(target.line, target.col);
  const to = target.endLine === undefined ? from : offset(target.endLine, target.endCol ?? 0);
  flashRange(view, { from: Math.min(from, to), to: Math.max(from, to) });
}

/** The editor view showing `path` once it is mounted (the active one first); null after ~0.5 s. */
async function mountedView(path: string, stale: () => boolean): Promise<EditorView | null> {
  for (let i = 0; i < 30 && !stale(); i++) {
    const active = activeEditor();
    if (active?.ctx.path === path) return active.view;
    // oxlint-disable-next-line no-await-in-loop -- polls one animation frame at a time until the editor mounts
    await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
  }
  return editorsFor(path)[0]?.view ?? null;
}
