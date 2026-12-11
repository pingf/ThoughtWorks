import { useRef, useState } from "react";
import { describe, expect, it, vi } from "vitest";
import { act, fireEvent, render, screen } from "@testing-library/react";
import { Popover } from "dishui";
import { getContext, setContext } from "@/platform/context";
import { registerAction } from "@/platform/actions";
import { Popup } from "dishui/host";
import { ContextMenuHost, Menu, MenuList, hideContextMenu, showContextMenu, useContextMenuStore } from "dishui/host";
import { Dialog } from "dishui/host";

function Harness({ onClose }: { onClose?: (r: string) => void }) {
  const [open, setOpen] = useState(true);
  const ref = useRef<HTMLButtonElement>(null);
  return (
    <>
      <button ref={ref}>anchor</button>
      <button>outside</button>
      <Popup
        open={open}
        anchor={ref}
        aria-label="Test popup"
        onClose={(r) => {
          onClose?.(r);
          setOpen(false);
        }}
      >
        <button>inside</button>
      </Popup>
    </>
  );
}

describe("Popup", () => {
  it("closes on Escape, publishes popupOpen and restores focus", () => {
    const onClose = vi.fn();
    const anchorFocus = document.createElement("button");
    document.body.appendChild(anchorFocus);
    anchorFocus.focus();
    render(<Harness onClose={onClose} />);
    expect(screen.getByRole("dialog", { name: "Test popup" })).toBeInTheDocument();
    expect(getContext().popupOpen).toBe(true);
    expect(document.activeElement).toBe(screen.getByText("inside"));
    fireEvent.keyDown(document.activeElement!, { key: "Escape" });
    expect(onClose).toHaveBeenCalledWith("escape");
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(getContext().popupOpen).toBe(false);
    expect(document.activeElement).toBe(anchorFocus);
    anchorFocus.remove();
  });

  it("closes on outside pointer down but not inside or on the anchor", () => {
    const onClose = vi.fn();
    render(<Harness onClose={onClose} />);
    fireEvent.pointerDown(screen.getByText("inside"));
    fireEvent.pointerDown(screen.getByText("anchor"));
    expect(onClose).not.toHaveBeenCalled();
    fireEvent.pointerDown(screen.getByText("outside"));
    expect(onClose).toHaveBeenCalledWith("outside");
  });

  it("closes when the app window is deactivated, but not when focus moves into a frame", () => {
    vi.useFakeTimers();
    const hasFocus = vi.spyOn(document, "hasFocus").mockReturnValue(true);
    try {
      const onClose = vi.fn();
      render(<Harness onClose={onClose} />);
      fireEvent.blur(window);
      act(() => void vi.runAllTimers());
      expect(onClose).not.toHaveBeenCalled();
      hasFocus.mockReturnValue(false);
      fireEvent.blur(window);
      act(() => void vi.runAllTimers());
      expect(onClose).toHaveBeenCalledWith("outside");
    } finally {
      hasFocus.mockRestore();
      vi.useRealTimers();
    }
  });

  it("only the top-most layer handles Escape", () => {
    const outer = vi.fn();
    const inner = vi.fn();
    const ui = (withPopup: boolean) => (
      <Dialog open onClose={outer} title="Outer">
        <Popup open={withPopup} anchor={{ x: 0, y: 0 }} onClose={inner} aria-label="Inner">
          <button>x</button>
        </Popup>
      </Dialog>
    );
    const { rerender } = render(ui(false));
    rerender(ui(true));
    fireEvent.keyDown(document.body, { key: "Escape" });
    expect(inner).toHaveBeenCalledTimes(1);
    expect(outer).not.toHaveBeenCalled();
  });

  it("shares DishUI's layer stack: a DishUI Popover above it owns Escape and keeps popupOpen", () => {
    const ide = vi.fn();
    const ui = (withPopover: boolean) => (
      <>
        <Popup open anchor={{ x: 0, y: 0 }} onClose={ide} aria-label="IDE">
          <button>x</button>
        </Popup>
        <Popover open={withPopover} anchor={{ x: 0, y: 0 }} onClose={() => {}} aria-label="DishUI">
          <button>y</button>
        </Popover>
      </>
    );
    const { rerender } = render(ui(false));
    expect(document.querySelector('[role="dialog"][aria-label="IDE"]')).toHaveAttribute("data-popup", "");
    rerender(ui(true));
    fireEvent.keyDown(document.body, { key: "Escape" });
    expect(ide).not.toHaveBeenCalled();
    rerender(ui(false));
    expect(getContext().popupOpen).toBe(true);
    fireEvent.keyDown(document.body, { key: "Escape" });
    expect(ide).toHaveBeenCalledWith("escape");
  });

  it("leaves Tab to the content first when trapping focus", () => {
    const onTab = vi.fn((e: React.KeyboardEvent) => e.preventDefault());
    render(
      <Popup open anchor={{ x: 0, y: 0 }} onClose={() => {}} trapFocus aria-label="Trap">
        <input aria-label="line" onKeyDown={(e) => e.key === "Tab" && onTab(e)} />
        <button>last</button>
      </Popup>,
    );
    fireEvent.keyDown(screen.getByLabelText("line"), { key: "Tab" });
    expect(onTab).toHaveBeenCalledTimes(1);
    screen.getByText("last").focus();
    fireEvent.keyDown(screen.getByText("last"), { key: "Tab" });
    expect(document.activeElement).toBe(screen.getByLabelText("line"));
  });
});

describe("Menu", () => {
  it("navigates with arrows, skips disabled items, runs actions and closes", async () => {
    const run = vi.fn();
    const actionRun = vi.fn();
    const dispose = registerAction({ id: "test.menuAction", title: "From Action", run: actionRun });
    const onClose = vi.fn();
    render(
      <Menu
        open
        onClose={onClose}
        anchor={{ x: 0, y: 0 }}
        items={[
          { label: "First", run },
          { label: "Disabled", disabled: true },
          { kind: "separator" },
          { kind: "action", action: "test.menuAction" },
          { kind: "action", action: "missing.action" },
        ]}
      />,
    );
    const items = screen.getAllByRole("menuitem");
    expect(items.map((i) => i.textContent)).toEqual(["First", "Disabled", "From Action"]);
    expect(document.activeElement).toBe(items[0]);
    fireEvent.keyDown(items[0]!, { key: "ArrowDown" });
    expect(document.activeElement).toBe(items[2]);
    await act(async () => {
      fireEvent.keyDown(items[2]!, { key: "Enter" });
    });
    expect(onClose).toHaveBeenCalled();
    expect(actionRun).toHaveBeenCalled();
    dispose();
  });

  it("is one layer: Escape closes it and popupOpen follows it", () => {
    const onClose = vi.fn();
    const { rerender } = render(<Menu open onClose={onClose} anchor={{ x: 0, y: 0 }} items={[{ label: "One" }]} />);
    expect(getContext().popupOpen).toBe(true);
    fireEvent.keyDown(screen.getByRole("menuitem"), { key: "Escape" });
    expect(onClose).toHaveBeenCalledTimes(1);
    rerender(<Menu open={false} onClose={onClose} anchor={{ x: 0, y: 0 }} items={[{ label: "One" }]} />);
    expect(getContext().popupOpen).toBe(false);
  });
});

describe("Dialog deactivation", () => {
  it("closes popups but not modal dialogs when the app window loses focus", () => {
    vi.useFakeTimers();
    const hasFocus = vi.spyOn(document, "hasFocus").mockReturnValue(false);
    try {
      const popup = vi.fn();
      const modal = vi.fn();
      render(
        <>
          <Dialog open onClose={modal} title="Modal">
            <p>body</p>
          </Dialog>
          <Dialog open onClose={popup} position="top" aria-label="Popup">
            <p>body</p>
          </Dialog>
        </>,
      );
      fireEvent.blur(window);
      act(() => void vi.runAllTimers());
      expect(popup).toHaveBeenCalledTimes(1);
      expect(modal).not.toHaveBeenCalled();
    } finally {
      hasFocus.mockRestore();
      vi.useRealTimers();
    }
  });
});

describe("Dialog initial focus", () => {
  it("focuses the first control of the content, not the header close button", () => {
    render(
      <Dialog open onClose={() => {}} title="Configs" footer={<button>OK</button>}>
        <input aria-label="Name" />
      </Dialog>,
    );
    expect(document.activeElement).toBe(screen.getByLabelText("Name"));
  });

  it("falls back to the footer when the content has no controls", () => {
    render(
      <Dialog open onClose={() => {}} title="Info" footer={<button>OK</button>}>
        <p>Nothing to edit</p>
      </Dialog>,
    );
    expect(document.activeElement).toBe(screen.getByText("OK"));
  });
});

describe("Menu action enablement", () => {
  it("follows context changes after the menu opened", () => {
    const dispose = registerAction({ id: "test.menuWhen", title: "Needs Flag", when: "qaMenuFlag", run: () => {} });
    setContext("qaMenuFlag", false);
    render(<MenuList items={[{ kind: "action", action: "test.menuWhen" }]} onDone={() => {}} />);
    expect(screen.getByRole("menuitem", { name: /Needs Flag/ })).toHaveAttribute("aria-disabled", "true");
    act(() => setContext("qaMenuFlag", true));
    expect(screen.getByRole("menuitem", { name: /Needs Flag/ })).not.toHaveAttribute("aria-disabled", "true");
    dispose();
  });
});

describe("Menu numeric mnemonics", () => {
  const rows = (n: number) => [...Array(n)].map((_, i) => ({ label: `Row ${i + 1}`, run: () => {} }));
  const digit = (name: string) =>
    screen.getByRole("menuitem", { name }).querySelector("[data-menu-number]")?.getAttribute("data-menu-number") ??
    null;

  it("numbers the selectable rows in display order and skips headers and disabled rows", () => {
    render(
      <MenuList
        numbers
        items={[
          { kind: "header", label: "Select In" },
          { label: "Project View", run: () => {} },
          { label: "Disabled", disabled: true, run: () => {} },
          ...rows(9),
        ]}
        onDone={() => {}}
      />,
    );
    expect(digit("Project View")).toBe("1");
    // The disabled row keeps the column but gets no digit.
    expect(screen.getByRole("menuitem", { name: "Disabled" }).querySelector('[aria-hidden="true"]')).toBeTruthy();
    expect(digit("Disabled")).toBeNull();
    expect(digit("Row 1")).toBe("2");
    expect(digit("Row 8")).toBe("9");
    // IDEA caps numeric mnemonics at nine: the tenth row shows the column, unnumbered.
    expect(digit("Row 9")).toBeNull();
  });

  it("activates the row of a digit without running speed search", () => {
    const run = vi.fn();
    const done = vi.fn();
    render(
      <MenuList
        numbers
        items={[
          { label: "Project View", run: () => {} },
          { label: "Terminal", run },
        ]}
        onDone={done}
      />,
    );
    fireEvent.keyDown(screen.getByRole("menuitem", { name: "Terminal" }), { key: "2" });
    expect(run).toHaveBeenCalledTimes(1);
    expect(done).toHaveBeenCalledTimes(1);
  });

  it("leaves a digit that numbers no row alone", () => {
    const run = vi.fn();
    render(<MenuList numbers items={[{ label: "Project View", run }]} onDone={() => {}} />);
    fireEvent.keyDown(screen.getByRole("menuitem", { name: "Project View" }), { key: "5" });
    expect(run).not.toHaveBeenCalled();
  });

  it("keeps first-letter speed search for non-digit keys", () => {
    const run = vi.fn();
    render(
      <MenuList
        numbers
        items={[
          { label: "Project View", run },
          { label: "Terminal", run: () => {} },
        ]}
        onDone={() => {}}
      />,
    );
    fireEvent.keyDown(screen.getByRole("menuitem", { name: "Project View" }), { key: "t" });
    expect(screen.getByRole("menuitem", { name: "Terminal" })).toHaveFocus();
    expect(run).not.toHaveBeenCalled();
  });

  it("does not number submenu rows", () => {
    render(
      <MenuList
        numbers
        items={[
          { label: "One", run: () => {} },
          { label: "Parent", submenu: [{ label: "Child", run: () => {} }] },
        ]}
        onDone={() => {}}
      />,
    );
    fireEvent.keyDown(screen.getByRole("menuitem", { name: "One" }), { key: "ArrowDown" });
    fireEvent.keyDown(screen.getByRole("menuitem", { name: /Parent/ }), { key: "ArrowRight" });
    const child = screen.getByRole("menuitem", { name: "Child" });
    expect(child.closest('[role="menu"]')!.querySelectorAll("[data-menu-number]")).toHaveLength(0);
  });

  it("carries the option through the context menu store", () => {
    render(<ContextMenuHost />);
    act(() => showContextMenu({ x: 0, y: 0 }, rows(3), { numbers: true }));
    expect(screen.getByRole("menuitem", { name: "Row 1" })).toHaveFocus();
    fireEvent.keyDown(screen.getByRole("menuitem", { name: "Row 1" }), { key: "3" });
    expect(useContextMenuStore.getState().menu).toBeNull();
    act(() => showContextMenu({ x: 0, y: 0 }, rows(3)));
    expect(document.querySelectorAll("[data-menu-number]")).toHaveLength(0);
    act(() => hideContextMenu());
  });
});
