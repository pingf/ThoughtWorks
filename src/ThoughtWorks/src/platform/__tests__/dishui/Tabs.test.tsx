import { describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen } from "@testing-library/react";
import {
  dropIndex,
  revealHorizontally,
  revealVertically,
  TabStripRegistry,
  Tabs,
  type TabStripHandle,
} from "dishui/host";
import { registerDropTarget } from "@/ui/pointerDrag";

describe("dropIndex", () => {
  it("finds the insertion index from tab midpoints", () => {
    const rects = [
      { left: 0, width: 100 },
      { left: 100, width: 50 },
    ];
    expect(dropIndex(10, rects)).toBe(0);
    expect(dropIndex(60, rects)).toBe(1);
    expect(dropIndex(130, rects)).toBe(2);
    expect(dropIndex(500, rects)).toBe(2);
  });
});

describe("revealHorizontally", () => {
  const el = (left: number, right: number, scrollLeft = 0) =>
    ({ scrollLeft, getBoundingClientRect: () => ({ left, right }) }) as unknown as HTMLElement;

  it("scrolls right until the whole tab (incl. close button) is visible", () => {
    const scroller = el(0, 500, 100);
    revealHorizontally(scroller, el(400, 560));
    expect(scroller.scrollLeft).toBe(160);
  });
  it("scrolls left for a tab cut off on the left", () => {
    const scroller = el(0, 500, 300);
    revealHorizontally(scroller, el(-50, 100));
    expect(scroller.scrollLeft).toBe(250);
  });
  it("aligns the left edge of a tab wider than the strip", () => {
    const scroller = el(0, 300, 0);
    revealHorizontally(scroller, el(200, 700));
    expect(scroller.scrollLeft).toBe(200);
  });
  it("leaves a fully visible tab alone", () => {
    const scroller = el(0, 500, 40);
    revealHorizontally(scroller, el(100, 200));
    expect(scroller.scrollLeft).toBe(40);
  });
});

describe("revealVertically", () => {
  it("scrolls a column of tabs just enough to show the tab", () => {
    const el = (top: number, bottom: number, scrollTop = 0) =>
      ({ scrollTop, getBoundingClientRect: () => ({ top, bottom }) }) as unknown as HTMLElement;
    const scroller = el(0, 300, 50);
    revealVertically(scroller, el(290, 314));
    expect(scroller.scrollTop).toBe(64);
    revealVertically(scroller, el(-20, 4));
    expect(scroller.scrollTop).toBe(44);
  });
});

describe("Tabs interactions", () => {
  const items = [
    { id: "a", label: "A" },
    { id: "b", label: "B" },
    { id: "c", label: "C", closable: false },
  ];

  it("Alt+click on a close button closes the other tabs", () => {
    const onClose = vi.fn();
    const onCloseOthers = vi.fn();
    render(<Tabs items={items} activeId="a" onSelect={() => {}} onClose={onClose} onCloseOthers={onCloseOthers} />);
    // DishUI appends the tab's text to the close button's name ("Close Tab B").
    const close = screen.getAllByRole("button", { name: /^Close Tab\b/ })[1]!;
    fireEvent.click(close, { altKey: true });
    expect(onCloseOthers).toHaveBeenCalledWith("b");
    fireEvent.click(close);
    expect(onClose).toHaveBeenCalledWith("b");
  });

  // Regression: "Close button position: None" hides the × but must not disable
  // middle click (or the other close gestures). closable used to be bound to
  // showCloseButton, so hiding the button made the tab unclosable.
  it("a hidden close button keeps the middle-click gesture", () => {
    const onClose = vi.fn();
    const hidden = items.map((it) => ({ ...it, showCloseButton: false }));
    render(<Tabs items={hidden} activeId="a" onSelect={() => {}} onClose={onClose} />);
    expect(screen.queryByRole("button", { name: /^Close Tab\b/ })).toBeNull();
    fireEvent(screen.getByRole("tab", { name: "B" }), new MouseEvent("auxclick", { bubbles: true, button: 1 }));
    expect(onClose).toHaveBeenCalledWith("b");
  });

  it("lets a container close the selected tab when it is closable", () => {
    const handles: TabStripHandle[] = [];
    const register = (h: TabStripHandle) => (handles.push(h), () => void handles.splice(handles.indexOf(h), 1));
    const onClose = vi.fn();
    const ui = (activeId: string) => (
      // oxlint-disable-next-line react/jsx-no-constructed-context-values -- test harness helper
      <TabStripRegistry.Provider value={register}>
        <Tabs items={items} activeId={activeId} onSelect={() => {}} onClose={onClose} />
      </TabStripRegistry.Provider>
    );
    const { rerender, unmount } = render(ui("b"));
    expect(handles[0]!.closeSelected()).toBe(true);
    expect(onClose).toHaveBeenCalledWith("b");
    rerender(ui("c"));
    expect(handles[0]!.closeSelected()).toBe(false);
    unmount();
    expect(handles).toHaveLength(0);
  });

  it("a vertical strip moves with ↑/↓, shows actions above the tabs and has no overflow dropdown", () => {
    const onSelect = vi.fn();
    render(
      <Tabs
        items={items}
        activeId="a"
        onSelect={onSelect}
        orientation="vertical"
        aria-label="Vertical"
        trailing={<button type="button">Actions</button>}
      />,
    );
    const list = screen.getByRole("tablist", { name: "Vertical" });
    expect(list.getAttribute("aria-orientation")).toBe("vertical");
    const [first] = screen.getAllByRole("tab");
    fireEvent.keyDown(first!, { key: "ArrowDown" });
    expect(onSelect).toHaveBeenLastCalledWith("b");
    fireEvent.keyDown(first!, { key: "ArrowUp" });
    expect(onSelect).toHaveBeenLastCalledWith("c");
    fireEvent.keyDown(first!, { key: "ArrowRight" });
    expect(onSelect).toHaveBeenCalledTimes(2);
    const actions = screen.getByRole("button", { name: "Actions" });
    expect(actions.compareDocumentPosition(list) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(screen.queryByRole("button", { name: /^Show Hidden Tabs/ })).toBeNull();
  });

  it.each([false, true])("cancels a no-button move without dropping or detaching (started=%s)", (started) => {
    const zone = document.createElement("div");
    document.body.appendChild(zone);
    const drop = vi.fn();
    const over = vi.fn();
    const leave = vi.fn();
    const onDrop = vi.fn();
    const onDropOutside = vi.fn();
    const dispose = registerDropTarget(zone, { accepts: (t) => t === "x-tab", over, leave, drop });
    Object.defineProperty(document, "elementFromPoint", { configurable: true, value: () => zone });
    try {
      render(
        <Tabs
          items={items}
          activeId="a"
          onSelect={() => {}}
          dnd={{ type: "x-tab", payload: (id) => `p:${id}`, onDrop, onDropOutside }}
        />,
      );
      fireEvent.pointerDown(screen.getByRole("tab", { name: "B" }), {
        pointerId: 1,
        button: 0,
        buttons: 1,
        clientX: 5,
        clientY: 5,
      });
      if (started) {
        fireEvent.pointerMove(window, { pointerId: 1, buttons: 1, clientX: 50, clientY: 300 });
        expect(over).toHaveBeenCalledExactlyOnceWith({ type: "x-tab", payload: "p:b" }, 50, 300);
      }
      fireEvent.pointerMove(window, { pointerId: 1, buttons: 0, clientX: -50, clientY: -50 });
      // A late move/up cannot resurrect a cancelled drag or detach a window.
      fireEvent.pointerMove(window, { pointerId: 1, buttons: 1, clientX: -60, clientY: -60 });
      fireEvent.pointerUp(window, { pointerId: 1, button: 0, buttons: 0, clientX: -60, clientY: -60 });
      expect(over).toHaveBeenCalledTimes(started ? 1 : 0);
      expect(leave).toHaveBeenCalledTimes(started ? 1 : 0);
      expect(drop).not.toHaveBeenCalled();
      expect(onDrop).not.toHaveBeenCalled();
      expect(onDropOutside).not.toHaveBeenCalled();
    } finally {
      dispose();
      zone.remove();
      delete (document as { elementFromPoint?: unknown }).elementFromPoint;
    }
  });

  it("hands a tab dragged out of every strip to the pointerDrag targets of its type", () => {
    const zone = document.createElement("div");
    document.body.appendChild(zone);
    const drop = vi.fn();
    const over = vi.fn();
    const leave = vi.fn();
    const dispose = registerDropTarget(zone, { accepts: (t) => t === "x-tab", over, leave, drop });
    const elementFromPoint = vi.fn(() => zone);
    Object.defineProperty(document, "elementFromPoint", { configurable: true, value: elementFromPoint });
    const onDrop = vi.fn();
    try {
      render(
        <Tabs
          items={items}
          activeId="a"
          onSelect={() => {}}
          dnd={{ type: "x-tab", payload: (id) => `p:${id}`, onDrop }}
        />,
      );
      const [, tab] = screen.getAllByRole("tab");
      fireEvent.pointerDown(tab!, { pointerId: 1, button: 0, buttons: 1, clientX: 5, clientY: 5 });
      fireEvent.pointerMove(window, { pointerId: 1, buttons: 1, clientX: 50, clientY: 300 });
      expect(over).toHaveBeenCalledWith({ type: "x-tab", payload: "p:b" }, 50, 300);
      fireEvent.pointerUp(window, { pointerId: 1, button: 0, buttons: 0, clientX: 60, clientY: 310 });
      expect(drop).toHaveBeenCalledExactlyOnceWith({ type: "x-tab", payload: "p:b" }, 60, 310);
      expect(leave).toHaveBeenCalled();
      expect(onDrop).not.toHaveBeenCalled();
    } finally {
      dispose();
      zone.remove();
      delete (document as { elementFromPoint?: unknown }).elementFromPoint;
    }
  });
});
