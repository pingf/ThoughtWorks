import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, renderHook, screen } from "@testing-library/react";
import { EditorSelection, EditorState } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { editorContributions, useShownLine, type EditorDocContext } from "@/editor/api";
import { editorController, useTabErrors } from "@/editor/core/controller";

const { registerMarkdownLiveSource, useLiveMarkdown } = await import("./live");
const { MarkdownEditor } = await import("./MarkdownEditor");
const { useMarkdownModes } = await import("./modes");

const path = "/p/README.md";
const ctx: EditorDocContext = { doc: 1, path, language: "markdown", uiMode: null, readOnly: false };
const source = Array.from({ length: 40 }, (_, i) => (i % 10 === 0 ? `# H${i / 10}` : i % 10 === 5 ? "text" : "")).join(
  "\n",
);
/** Each source line is 10px tall in the fake layout. */
const LINE = 10;

describe("Markdown Preview only", () => {
  const disposers: Array<() => void> = [];
  let view: EditorView;
  beforeAll(() => {
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
      const source = /^(\d+):\d+-(\d+):/.exec(this.getAttribute("data-sourcepos") ?? "");
      const preview = this.closest('[role="document"]') as HTMLElement | null;
      const top = source ? (Number(source[1]) - 1) * LINE - (preview?.scrollTop ?? 0) : 0;
      const height = source ? (Number(source[2]) - Number(source[1]) + 1) * LINE : 400;
      return { x: 0, y: top, top, bottom: top + height, left: 0, right: 400, width: 400, height, toJSON() {} };
    });
    vi.spyOn(HTMLElement.prototype, "getClientRects").mockImplementation(function (this: HTMLElement) {
      return [this.getBoundingClientRect()] as unknown as DOMRectList;
    });
  });
  afterAll(() => vi.restoreAllMocks());

  beforeEach(() => {
    vi.spyOn(window, "requestAnimationFrame").mockImplementation((cb) => {
      cb(0);
      return 0;
    });
    disposers.push(registerMarkdownLiveSource());
    const live = editorContributions().find((c) => c.id === "viewers.markdownLive")!;
    view = new EditorView({ state: EditorState.create({ doc: source, extensions: [live.extensions(ctx)] }) });
    act(() => useMarkdownModes.setState((s) => ({ byTab: { ...s.byTab, t: "preview" } })));
  });
  afterEach(() => {
    cleanup();
    view.destroy();
    for (const dispose of disposers.splice(0).reverse()) dispose();
    useLiveMarkdown.setState({}, true);
    useTabErrors.setState({}, true);
    vi.mocked(window.requestAnimationFrame).mockRestore();
  });

  const preview = () => {
    render(
      <MarkdownEditor path={path} tabId="t">
        <div />
      </MarkdownEditor>,
    );
    const el = screen.getByRole("document", { name: "Markdown preview" });
    Object.defineProperty(el, "scrollHeight", { configurable: true, value: 40 * LINE });
    return el;
  };
  const shown = () => renderHook(() => useShownLine(path)).result.current;
  const goTo = (line: number) =>
    act(() => view.dispatch({ selection: EditorSelection.cursor(view.state.doc.line(line + 1).from) }));

  it("reads the document path reported by the editor when a tab opens through a symlink", async () => {
    const controller = editorController();
    const spy = vi
      .spyOn(controller, "ensureSlot")
      .mockResolvedValue({ ctx } as NonNullable<ReturnType<typeof controller.slotFor>>);
    try {
      render(
        <MarkdownEditor path="/p/CLAUDE.md" tabId="t">
          <div />
        </MarkdownEditor>,
      );

      expect(await screen.findByRole("heading", { name: "H0" })).toBeInTheDocument();
    } finally {
      spy.mockRestore();
    }
  });

  it("scrolls to where the hidden editor's caret is sent, again on the same place", () => {
    const el = preview();
    expect(shown()).toBe(0);

    goTo(20);
    expect(el.scrollTop).toBe(200);
    expect(shown()).toBe(20);

    act(() => {
      el.scrollTop = 0;
    });
    goTo(20);
    expect(el.scrollTop).toBe(200);
  });

  it("reports the line on screen as the user scrolls, not after navigating", () => {
    const el = preview();
    goTo(30);
    fireEvent.scroll(el);
    expect(shown()).toBe(30);

    el.scrollTop = 157;
    fireEvent.scroll(el);
    expect(shown()).toBe(15);
  });

  it("reports the restored line when shown again after a remount", () => {
    act(() => useLiveMarkdown.setState((s) => ({ [path]: { ...s[path]!, previewTop: 205 } })));
    const el = preview();
    expect(el.scrollTop).toBe(205);
    expect(shown()).toBe(20);
  });

  it("leaves the split preview to the editor's scroll sync", () => {
    act(() => useMarkdownModes.setState((s) => ({ byTab: { ...s.byTab, t: "split" } })));
    const el = preview();
    goTo(20);
    expect(el.scrollTop).toBe(0);
    el.scrollTop = 157;
    fireEvent.scroll(el);
    expect(shown()).toBeNull();
  });

  it("stops standing in for the editor when the editor comes back or the preview closes", () => {
    const el = preview();
    goTo(20);
    expect(shown()).toBe(20);
    act(() => useMarkdownModes.setState((s) => ({ byTab: { ...s.byTab, t: "split" } })));
    expect(shown()).toBeNull();

    act(() => useMarkdownModes.setState((s) => ({ byTab: { ...s.byTab, t: "preview" } })));
    expect(shown()).not.toBeNull();
    cleanup();
    expect(shown()).toBeNull();
    void el;
  });

  it("keeps the tab error visible instead of rendering a blank preview when the file failed to open", () => {
    act(() => useTabErrors.setState({ t: "File not found: /outside/SKILL.md" }));
    render(
      <MarkdownEditor path="/outside/SKILL.md" tabId="t">
        <div>Cannot open file</div>
      </MarkdownEditor>,
    );
    expect(screen.getByText("Cannot open file")).toBeVisible();
    expect(screen.queryByRole("document", { name: "Markdown preview" })).not.toBeInTheDocument();

    act(() => useMarkdownModes.setState((s) => ({ byTab: { ...s.byTab, t: "split" } })));
    expect(screen.getByText("Cannot open file")).toBeVisible();
    expect(screen.queryByRole("document", { name: "Markdown preview" })).not.toBeInTheDocument();
  });
});
