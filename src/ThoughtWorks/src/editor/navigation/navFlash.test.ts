import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { EditorSelection, EditorState } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import type { TextEditorHandle } from "@/editor/api";

const openFile = vi.fn(async (_path: string, _options: unknown) => {});
let active: TextEditorHandle | null = null;

vi.mock("@/workbench/contributions", async (orig) => ({
  ...(await orig<typeof import("@/workbench/contributions")>()),
  maybeEditorService: () => ({ openFile }),
}));
vi.mock("@/editor/api", async (orig) => ({
  ...(await orig<typeof import("@/editor/api")>()),
  activeEditor: () => active,
  editorsFor: (path: string) => (active?.ctx.path === path ? [active] : []),
}));

const { clearFlash, flashRange, flashedRange, revealAndFlash } = await import("./navFlash");

const DOC = "class Orders {\n  void list() {}\n  int count;\n}\n";
const views: EditorView[] = [];
const makeView = () => {
  const view = new EditorView({ state: EditorState.create({ doc: DOC }), parent: document.body });
  views.push(view);
  return view;
};
const handle = (view: EditorView, path: string) => ({ view, ctx: { path, doc: 1 } }) as unknown as TextEditorHandle;

beforeEach(() => {
  openFile.mockClear();
  active = null;
});
afterEach(() => {
  clearFlash();
  views.splice(0).forEach((v) => v.destroy());
});

describe("navigation flash", () => {
  it("marks the range, replays per flash and stays until the caret moves", () => {
    const view = makeView();
    flashRange(view, { from: 22, to: 26 });
    expect(flashedRange(view)).toEqual({ from: 22, to: 26 });
    const first = view.contentDOM.querySelector(".cm-nav-flash");
    expect(first?.textContent).toBe("list");

    flashRange(view, { from: 22, to: 26 });
    const again = view.contentDOM.querySelector(".cm-nav-flash");
    expect(again?.getAttribute("data-flash")).not.toBe(first?.getAttribute("data-flash"));

    // Navigation itself (the reveal that placed the caret) keeps it.
    view.dispatch({ selection: EditorSelection.cursor(22), userEvent: "select.reveal" });
    expect(flashedRange(view)).not.toBeNull();
    view.dispatch({ selection: EditorSelection.cursor(3), userEvent: "select.pointer" });
    expect(flashedRange(view)).toBeNull();
  });

  it("an edit clears it; an empty range flashes the word there", () => {
    const view = makeView();
    flashRange(view, { from: 8, to: 8 });
    expect(flashedRange(view)).toEqual({ from: 6, to: 12 });
    view.dispatch({ changes: { from: 0, insert: " " } });
    expect(flashedRange(view)).toBeNull();
  });

  it("one flash at a time across editors", () => {
    const a = makeView();
    const b = makeView();
    flashRange(a, { from: 0, to: 5 });
    flashRange(b, { from: 22, to: 26 });
    expect(flashedRange(a)).toBeNull();
    expect(flashedRange(b)).toEqual({ from: 22, to: 26 });
  });

  it("revealAndFlash opens without focus, centring only off-screen, and flashes the target range", async () => {
    const view = makeView();
    active = handle(view, "/p/Orders.java");
    await revealAndFlash({ path: "/p/Orders.java", line: 1, col: 7, endLine: 1, endCol: 11 });
    expect(openFile).toHaveBeenCalledWith("/p/Orders.java", {
      selection: { line: 1, col: 7 },
      center: "offscreen",
      focus: false,
    });
    expect(flashedRange(view)).toEqual({ from: 22, to: 26 });

    await revealAndFlash({ path: "/p/Orders.java", line: 2, col: 6 }, { focus: true });
    expect(openFile).toHaveBeenLastCalledWith("/p/Orders.java", expect.objectContaining({ focus: true }));
    expect(flashedRange(view)).toEqual({ from: 38, to: 43 });
  });

  it("a newer navigation supersedes one still waiting for its editor", async () => {
    const view = makeView();
    const first = revealAndFlash({ path: "/p/Other.java", line: 0, col: 0 });
    active = handle(view, "/p/Orders.java");
    await revealAndFlash({ path: "/p/Orders.java", line: 1, col: 7, endLine: 1, endCol: 11 });
    await first;
    expect(flashedRange(view)).toEqual({ from: 22, to: 26 });
  });
});
