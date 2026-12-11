import type { EditorView } from "@codemirror/view";
import { editorsFor, useEditorRegistry } from "@/editor/api";
import { observeMarkdownLayout } from "./live";
import {
  measurePreviewOffsets,
  previewLineForOffset,
  previewOffsetForLine,
  topLevelBlocks,
  type PreviewOffset,
} from "./render";

type Side = "editor" | "preview";
const EPSILON = 1;
const clamp = (value: number, max: number) => Math.max(0, Math.min(value, max));
const maxScroll = (el: HTMLElement) => Math.max(0, el.scrollHeight - el.clientHeight);

/** CM block coordinates exclude content padding and may span folded source lines. */
function editorOrigin(view: EditorView): number {
  return (
    view.documentTop - view.scrollDOM.getBoundingClientRect().top - view.scrollDOM.clientTop + view.scrollDOM.scrollTop
  );
}

function editorLine(view: EditorView): number {
  const height = Math.max(0, view.scrollDOM.scrollTop - editorOrigin(view));
  const block = view.lineBlockAtHeight(height);
  const first = view.state.doc.lineAt(block.from).number - 1;
  const end = view.state.doc.lineAt(block.to).number;
  return first + clamp((height - block.top) / Math.max(1, block.height), 1) * (end - first);
}

function editorOffset(view: EditorView, line: number): number {
  const doc = view.state.doc;
  const source = doc.line(Math.min(doc.lines, Math.floor(Math.max(0, line)) + 1));
  const block = view.lineBlockAt(source.from);
  const first = doc.lineAt(block.from).number - 1;
  const end = doc.lineAt(block.to).number;
  return editorOrigin(view) + block.top + clamp((line - first) / (end - first), 1) * block.height;
}

/** One controller per mounted pair; it never dispatches a selection or focuses a pane. */
function connectScroll(view: EditorView, preview: HTMLElement): () => void {
  const panes = { editor: view.scrollDOM, preview };
  let owner: Side = "editor";
  let frame = 0;
  let dirty = true;
  let blocksDirty = true;
  let blocks: HTMLElement[] = [];
  let offsets: PreviewOffset[] = [];
  const expected: Partial<Record<Side, number>> = {};
  const last = { editor: panes.editor.scrollTop, preview: preview.scrollTop };
  const sizes = { editor: "", preview: "" };
  const sizeOf = (el: HTMLElement) => `${el.clientWidth}:${el.clientHeight}:${el.scrollHeight}`;

  const schedule = () => {
    if (!frame) frame = requestAnimationFrame(flush);
  };
  const layout = () => {
    dirty = true;
    schedule();
  };
  const resize = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(layout);
  const observeBlocks = () => {
    resize?.disconnect();
    for (const el of [preview, preview.firstElementChild, view.scrollDOM, view.contentDOM, ...blocks])
      if (el) resize?.observe(el);
  };

  function flush() {
    frame = 0;
    if (!view.dom.isConnected || !preview.clientHeight || !view.scrollDOM.clientHeight) return;
    if (blocksDirty) {
      blocksDirty = false;
      blocks = topLevelBlocks(preview);
      observeBlocks();
    }
    if (dirty) {
      offsets = measurePreviewOffsets(preview, blocks);
      dirty = false;
    }
    for (const side of ["editor", "preview"] as const) sizes[side] = sizeOf(panes[side]);
    if (!offsets.length) return;

    const source = panes[owner];
    const other: Side = owner === "editor" ? "preview" : "editor";
    const target = panes[other];
    const sourceMax = maxScroll(source);
    const targetMax = maxScroll(target);
    let top: number;
    if (source.scrollTop <= EPSILON) top = 0;
    else if (sourceMax > EPSILON && source.scrollTop >= sourceMax - EPSILON) top = targetMax;
    else if (owner === "editor")
      top = previewOffsetForLine(offsets, editorLine(view), offsets[offsets.length - 1]!.top);
    else top = editorOffset(view, previewLineForOffset(offsets, preview.scrollTop));
    top = clamp(top, targetMax);
    if (Math.abs(target.scrollTop - top) > EPSILON) {
      target.scrollTo({ top, behavior: "instant" });
      // Read back the clamped/rounded position. Keep it until an actual input or different scroll,
      // since browsers may deliver scroll events after more than one animation frame.
      expected[other] = target.scrollTop;
    }
    last.editor = panes.editor.scrollTop;
    last.preview = preview.scrollTop;
  }

  const disposers: Array<() => void> = [];
  for (const side of ["editor", "preview"] as const) {
    const el = panes[side];
    const takeOver = (event: Event) => {
      if (
        side === "preview" &&
        event instanceof KeyboardEvent &&
        !["ArrowUp", "ArrowDown", "PageUp", "PageDown", "Home", "End", " ", "Enter"].includes(event.key)
      )
        return;
      owner = side;
      delete expected[side];
    };
    const scroll = () => {
      const top = el.scrollTop;
      if (expected[side] !== undefined && Math.abs(top - expected[side]!) <= EPSILON) {
        last[side] = top;
        return;
      }
      if (Math.abs(top - last[side]) <= EPSILON) return; // Horizontal-only scroll.
      delete expected[side];
      last[side] = top;
      // Native scroll anchoring/clamping after reflow must not reverse the user's direction.
      const resized = sizeOf(el) !== sizes[side];
      if (!dirty && !resized) owner = side;
      if (resized) dirty = true;
      schedule();
    };
    el.addEventListener("scroll", scroll, { passive: true });
    for (const type of ["wheel", "touchstart", "touchmove", "pointerdown", "keydown", "click"])
      el.addEventListener(type, takeOver, { passive: true });
    disposers.push(() => {
      el.removeEventListener("scroll", scroll);
      for (const type of ["wheel", "touchstart", "touchmove", "pointerdown", "keydown", "click"])
        el.removeEventListener(type, takeOver);
    });
  }

  // Async highlighting/diagrams may replace source-position elements without changing total height.
  const mutations = new MutationObserver(() => {
    blocksDirty = true;
    layout();
  });
  mutations.observe(preview, { childList: true, subtree: true, attributes: true, attributeFilter: ["data-sourcepos"] });
  disposers.push(observeMarkdownLayout(view, layout));
  window.addEventListener("resize", layout);
  preview.addEventListener("load", layout, true);
  preview.addEventListener("error", layout, true);
  observeBlocks();
  schedule();
  return () => {
    cancelAnimationFrame(frame);
    resize?.disconnect();
    mutations.disconnect();
    window.removeEventListener("resize", layout);
    preview.removeEventListener("load", layout, true);
    preview.removeEventListener("error", layout, true);
    for (const dispose of disposers) dispose();
  };
}

/** Registry lookup is constrained to this tab's container, including delayed editor mounts. */
export function syncMarkdownScroll(container: HTMLElement, preview: HTMLElement, path: string): () => void {
  let view: EditorView | undefined;
  let disconnect: (() => void) | undefined;
  let frame = 0;
  const refresh = () => {
    frame = 0;
    const next = editorsFor(path).find((handle) => container.contains(handle.view.dom))?.view;
    if (next === view) return;
    disconnect?.();
    view = next;
    disconnect = next ? connectScroll(next, preview) : undefined;
  };
  const schedule = () => {
    if (!frame) frame = requestAnimationFrame(refresh);
  };
  const unsubscribe = useEditorRegistry.subscribe((state, prev) => {
    if (state.editors === prev.editors) return;
    if (view && ![...state.editors].some((handle) => handle.view === view)) {
      disconnect?.();
      disconnect = undefined;
      view = undefined;
    }
    schedule();
  });
  schedule();
  return () => {
    cancelAnimationFrame(frame);
    unsubscribe();
    disconnect?.();
  };
}
