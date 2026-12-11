import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, render, screen } from "@testing-library/react";
import type { OutlineItem } from "@/platform/ipc";

const openLocation = vi.fn(async () => {});
vi.mock("../structure/store", async (orig) => ({
  ...(await orig<typeof import("../structure/store")>()),
  useLiveOutline: () => undefined,
}));
vi.mock("../common/open", async (orig) => ({
  ...(await orig<typeof import("../common/open")>()),
  openLocation: (...a: unknown[]) => openLocation(...(a as [])),
}));

const { StructureView } = await import("../structure/StructureView");
const { loadStructureOptions, useOutline, useStructureOptions } = await import("../structure/store");
const { useTracking } = await import("../common/tracking");

const item = (name: string, kind: OutlineItem["kind"], from: number, to: number, children: OutlineItem[] = []) =>
  ({
    name,
    detail: null,
    kind,
    range: { start: { line: from, col: 0 }, end: { line: to, col: 1 } },
    selection_range: { start: { line: from, col: 4 }, end: { line: from, col: 4 + name.length } },
    children,
  }) satisfies OutlineItem;

const ORDERS = [
  item("OrderController", "class", 0, 20, [item("list", "method", 2, 6), item("create", "method", 8, 12)]),
  item("helper", "function", 22, 24),
];
const caretAt = (path: string, line: number) =>
  act(() => useTracking.setState({ caret: { path, doc: 1, line, col: 2, offset: 0 } }));
const selected = () =>
  screen
    .getAllByRole("treeitem")
    .filter((r) => r.getAttribute("aria-selected") === "true")
    .map((r) => r.textContent);
const rows = () => screen.getAllByRole("treeitem").map((r) => r.textContent);

beforeEach(() => {
  openLocation.mockClear();
  useStructureOptions.setState({ autoscrollFromSource: true, autoscrollToSource: true });
  useOutline.setState({ path: "/p/Order.kt", doc: 1, loading: false, error: null, items: ORDERS });
});
afterEach(() => useTracking.setState({ caret: null }));

describe("Structure: autoscroll from source", () => {
  it("defaults on; options saved before schema 2 drop the old default", () => {
    expect(loadStructureOptions({ autoscrollFromSource: false, alphabetical: true })).toEqual({ alphabetical: true });
    expect(loadStructureOptions({ schema: 2, autoscrollFromSource: false })).toEqual({ autoscrollFromSource: false });
  });

  it("selects the symbol at the caret and follows caret moves without navigating back", () => {
    caretAt("/p/Order.kt", 3);
    render(<StructureView />);
    expect(selected()).toEqual(["list"]);
    caretAt("/p/Order.kt", 10);
    expect(selected()).toEqual(["create"]);
    caretAt("/p/Order.kt", 23);
    expect(selected()).toEqual(["helper"]);
    expect(openLocation).not.toHaveBeenCalled();
  });

  it("expands collapsed ancestors (the file root included) to reach the caret's symbol", () => {
    caretAt("/p/Order.kt", 23);
    render(<StructureView />);
    // Collapse the file root, then move the caret into a nested member.
    act(() => screen.getAllByRole("treeitem")[0]!.querySelector<HTMLElement>("[data-chevron]")!.dispatchEvent(
      new MouseEvent("mousedown", { bubbles: true, button: 0 }),
    ));
    expect(rows()).toEqual(["Order.kt"]);
    caretAt("/p/Order.kt", 9);
    expect(rows()).toEqual(["Order.kt", "OrderController", "list", "create", "helper"]);
    expect(selected()).toEqual(["create"]);
  });

  it("follows a switch to another file", () => {
    caretAt("/p/Order.kt", 3);
    render(<StructureView />);
    act(() => {
      useOutline.setState({ path: "/p/Util.kt", items: [item("Util", "class", 0, 9, [item("pad", "function", 4, 6)])] });
      useTracking.setState({ caret: { path: "/p/Util.kt", doc: 2, line: 5, col: 0, offset: 0 } });
    });
    expect(selected()).toEqual(["pad"]);
    expect(openLocation).not.toHaveBeenCalled();
  });

  it("does nothing when off", () => {
    useStructureOptions.setState({ autoscrollFromSource: false });
    caretAt("/p/Order.kt", 3);
    render(<StructureView />);
    expect(selected()).toEqual([]);
  });
});
