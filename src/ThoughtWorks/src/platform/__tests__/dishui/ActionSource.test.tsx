import { afterEach, describe, expect, expectTypeOf, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import {
  Button,
  ContextMenuHost,
  getHostAdapter,
  hideContextMenu,
  IconButton,
  Menu,
  MenuList,
  showContextMenu,
  type HostActionSource,
} from "dishui/host";
import {
  executeAction,
  executeActionFrom,
  onActionExecuted,
  registerAction,
  type Action,
  type ActionSource,
} from "../../actions";

// Use the production adapter installed by test/setup, and the linked package's dist.
// Do not mock dishui/host or reconfigure its adapter: this is a consumption regression.
const disposers: (() => void)[] = [];
function observe() {
  const listener = vi.fn();
  disposers.push(onActionExecuted(listener));
  return listener;
}
function action(id: string, run = vi.fn<Action["run"]>(), when?: string) {
  disposers.push(registerAction({ id, title: id, run, when }));
  return run;
}

afterEach(() => {
  cleanup();
  hideContextMenu();
  disposers
    .splice(0)
    .reverse()
    .forEach((dispose) => dispose());
});

describe("packaged DishUI menu action sources", () => {
  it("consumes dist and wires both dispatch contracts without changing the source union", () => {
    expect(import.meta.resolve("dishui/host").replaceAll("\\", "/")).toMatch(/\/dist\/host\.js$/);
    expectTypeOf<HostActionSource>().toEqualTypeOf<ActionSource>();
    expect(getHostAdapter().executeAction).toBe(executeAction);
    expect(getHostAdapter().executeActionFrom).toBe(executeActionFrom);
  });

  it.each(["pointer", "keyboard"])("labels %s menu activation as menu exactly once with the original arg", (input) => {
    const id = "test.source.menu";
    const run = action(id);
    const listener = observe();
    const arg = { path: "/project/file.ts" };
    const onClose = vi.fn();
    render(<Menu open anchor={{ x: 0, y: 0 }} onClose={onClose} items={[{ kind: "action", action: id, arg }]} />);
    const item = screen.getByRole("menuitem", { name: id });
    if (input === "pointer") fireEvent.click(item);
    else fireEvent.keyDown(item, { key: "Enter" });
    expect(listener).toHaveBeenCalledExactlyOnceWith(id, arg, "menu");
    expect(listener.mock.calls[0]?.[1]).toBe(arg);
    expect(run).toHaveBeenCalledTimes(1);
    expect(run.mock.calls[0]?.[0].arg).toBe(arg);
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("labels nested MenuList actions as menu", () => {
    const id = "test.source.nested";
    action(id);
    const listener = observe();
    render(
      <MenuList onDone={() => {}} items={[{ label: "Parent", submenu: [{ kind: "action", action: id, arg: 7 }] }]} />,
    );
    fireEvent.keyDown(screen.getByRole("menuitem", { name: /Parent/ }), { key: "ArrowRight" });
    fireEvent.keyDown(screen.getByRole("menuitem", { name: id }), { key: "Enter" });
    expect(listener).toHaveBeenCalledExactlyOnceWith(id, 7, "menu");
  });

  it("keeps the upstream menu source for imperative context-menu action entries", () => {
    const id = "test.source.context";
    action(id);
    const listener = observe();
    render(<ContextMenuHost />);
    act(() => showContextMenu({ x: 20, y: 30 }, [{ kind: "action", action: id }]));
    fireEvent.click(screen.getByRole("menuitem", { name: id }));
    expect(listener).toHaveBeenCalledExactlyOnceWith(id, undefined, "menu");
    expect(screen.queryByRole("menu")).toBeNull();
  });

  it("does not dispatch missing, explicitly disabled or context-disabled actions", () => {
    const disabled = action("test.source.disabled");
    const unavailable = action("test.source.unavailable", undefined, "dishuiSourceUnavailable");
    const listener = observe();
    render(
      <MenuList
        onDone={() => {}}
        items={[
          { kind: "action", action: "test.source.missing" },
          { kind: "action", action: "test.source.disabled", disabled: true },
          { kind: "action", action: "test.source.unavailable" },
        ]}
      />,
    );
    expect(screen.queryByText("test.source.missing")).toBeNull();
    for (const item of screen.getAllByRole("menuitem")) {
      expect(item).toHaveAttribute("aria-disabled", "true");
      fireEvent.click(item);
      fireEvent.keyDown(item, { key: "Enter" });
    }
    expect(listener).not.toHaveBeenCalled();
    expect(disabled).not.toHaveBeenCalled();
    expect(unavailable).not.toHaveBeenCalled();
  });

  it("preserves plain run callbacks and explicitly chosen non-menu sources", () => {
    const id = "test.source.plain";
    action(id);
    const listener = observe();
    render(
      <MenuList
        onDone={() => {}}
        items={[
          { label: "Plain", run: () => void executeAction(id, "plain") },
          { label: "Explicit", run: () => void executeActionFrom("search", id, "explicit") },
        ]}
      />,
    );
    fireEvent.click(screen.getByRole("menuitem", { name: "Plain" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Explicit" }));
    expect(listener.mock.calls).toEqual([
      [id, "plain", "other"],
      [id, "explicit", "search"],
    ]);
  });

  it("does not leak menu source into toolbar buttons while an async menu action is pending", async () => {
    const id = "test.source.pending";
    let finish!: () => void;
    const pending = new Promise<void>((resolve) => {
      finish = resolve;
    });
    action(
      id,
      vi.fn(() => pending),
    );
    const buttonId = "test.source.button";
    action(buttonId);
    const listener = observe();
    render(
      <>
        <MenuList onDone={() => {}} items={[{ kind: "action", action: id }]} />
        <div role="toolbar">
          <IconButton icon="check" title="Ordinary icon" action={buttonId} actionArg="icon" />
          <Button onClick={() => void executeAction(buttonId, "button")}>Ordinary button</Button>
          <Button onClick={() => void executeActionFrom("toolbar", buttonId, "toolbar")}>Explicit toolbar</Button>
        </div>
      </>,
    );
    try {
      fireEvent.click(screen.getByRole("menuitem", { name: id }));
      fireEvent.click(screen.getByRole("button", { name: "Ordinary icon" }));
      fireEvent.click(screen.getByRole("button", { name: "Ordinary button" }));
      fireEvent.click(screen.getByRole("button", { name: "Explicit toolbar" }));
      expect(listener.mock.calls).toEqual([
        [id, undefined, "menu"],
        [buttonId, "icon", "other"],
        [buttonId, "button", "other"],
        [buttonId, "toolbar", "toolbar"],
      ]);
    } finally {
      await act(async () => {
        finish();
        await pending;
      });
    }
    await executeAction(buttonId, "after");
    expect(listener).toHaveBeenLastCalledWith(buttonId, "after", "other");
  });
});
