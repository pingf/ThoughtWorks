import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { Diagnostic } from "@/bindings";
import { setIconAppearance } from "@/ui/iconAppearance";

const source = vi.hoisted(() => ({ text: "old source", load: vi.fn() }));
vi.mock(import("./ipc"), async (original) => ({ ...(await original()), previewText: source.load }));
vi.mock(import("@/editor/lineTokens"), async (original) => ({
  ...(await original()),
  previewColors: async () => null,
}));
const { ProblemsView, useProblemsOptions, useProblemsView } = await import("./ProblemsView");
const { useProblems, applyDiagnosticsEvent, clearProblems } = await import("./problemsStore");
const { UsagesView, useUsagesOptions } = await import("./UsagesView");
const { useUsages, pinUsageTab } = await import("./usages");
const savedProblems = useProblems.getState();
const savedOptions = useProblemsOptions.getState();
const savedView = useProblemsView.getState();
const savedUsages = useUsages.getState();
const savedUsageOptions = useUsagesOptions.getState();

const diag = (message: string, line = 0): Diagnostic => ({
  range: { start: { line, col: 0 }, end: { line, col: 1 } },
  severity: "error",
  message,
  source: "test",
  code: null,
});
const replace = (path: string, items: Diagnostic[]) => applyDiagnosticsEvent(path, "test", items);
const preview = () => document.querySelector(".dishui-source-preview-code");

beforeEach(() => {
  source.text = "old source";
  source.load.mockReset().mockImplementation(async () => source.text);
  clearProblems();
  useProblemsView.setState({ tab: "project", show: { error: true, warning: true, info: true } });
  useProblemsOptions.setState({ preview: true, autoscroll: false });
  useUsagesOptions.setState({ preview: true });
});
afterEach(() => {
  cleanup();
  useProblems.setState(savedProblems);
  useProblemsOptions.setState(savedOptions);
  useProblemsView.setState(savedView);
  useUsages.setState(savedUsages);
  useUsagesOptions.setState(savedUsageOptions);
  setIconAppearance(null);
  window.getSelection()?.removeAllRanges();
  vi.restoreAllMocks();
});

describe("SourcePreview application refresh wiring", () => {
  it("reloads only on the selected file's diagnostic replacement, not row height, selection or another file", async () => {
    replace("/p/a.ts", [diag("problem A"), diag("problem A2", 1)]);
    render(<ProblemsView />);
    fireEvent.mouseDown(screen.getByText("problem A"));
    await waitFor(() => expect(preview()).toHaveTextContent("old source"));
    expect(source.load).toHaveBeenCalledTimes(1);
    act(() => {
      replace("/p/b.ts", [diag("problem B")]);
      setIconAppearance({ rowHeight: 36 });
      useProblemsOptions.setState({ byName: true });
    });
    fireEvent.mouseDown(screen.getByText("problem A2"));
    await new Promise((resolve) => setTimeout(resolve, 120));
    expect(source.load).toHaveBeenCalledTimes(1);
    source.text = "new source";
    act(() => replace("/p/a.ts", [diag("problem A"), diag("problem A2", 1)]));
    expect(preview()).toBeNull();
    await waitFor(() => expect(preview()).toHaveTextContent("new source"));
    expect(source.load).toHaveBeenCalledTimes(2);
  });

  it("lets a source text selection use native Copy instead of copying the selected problem description", async () => {
    replace("/p/a.ts", [diag("problem A")]);
    render(<ProblemsView />);
    const row = screen.getByText("problem A");
    fireEvent.mouseDown(row);
    await waitFor(() => expect(preview()).toHaveTextContent("old source"));
    const range = document.createRange();
    range.selectNodeContents(preview()!.querySelector("[data-source-code]")!);
    window.getSelection()!.addRange(range);
    const writeText = vi.fn();
    Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
    expect(fireEvent.keyDown(row, { key: "c", metaKey: true })).toBe(true);
    expect(writeText).not.toHaveBeenCalled();
    window.getSelection()!.removeAllRanges();
    expect(fireEvent.keyDown(row, { key: "c", metaKey: true })).toBe(false);
    expect(writeText).toHaveBeenCalledWith("problem A (test)");
  });

  it("uses the existing usage search id to reload the same file across runs, but not on pin changes", async () => {
    const search = {
      id: 100,
      symbol: "foo",
      loading: false,
      error: null,
      note: null,
      rerun: null,
      groups: [{ path: "/p/a.ts", usages: [{ path: "/p/a.ts", line: 0, col: 0, endCol: 3, text: "foo" }] }],
    };
    useUsages.setState({ tabs: [search], active: search.id });
    render(<UsagesView />);
    fireEvent.mouseDown(screen.getByText("a.ts"));
    await waitFor(() => expect(preview()).toHaveTextContent("old source"));
    act(() => pinUsageTab(search.id, true));
    await new Promise((resolve) => setTimeout(resolve, 120));
    expect(source.load).toHaveBeenCalledTimes(1);
    source.text = "rerun source";
    act(() => useUsages.setState({ tabs: [{ ...search, id: 101 }], active: 101 }));
    await waitFor(() => expect(preview()).toHaveTextContent("rerun source"));
    expect(source.load).toHaveBeenCalledTimes(2);
  });
});
