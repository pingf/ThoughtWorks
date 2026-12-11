import { createContext } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { persistentState } from "@/platform/persistentState";
import {
  Button, Checkbox, Dialog, Input, Radio, Toast, Tree, SplitGroup, SplitPanel, SplitHandle,
  configureHostAdapter, getHostAdapter, resolveMenuItems,
} from "dishui/host";
import * as ui from "./index";

const Verbatim = createContext(false);
let previous: ReturnType<typeof getHostAdapter>;
beforeEach(() => {
  previous = getHostAdapter();
  configureHostAdapter({ ...previous, storage: persistentState, verbatimTextContext: Verbatim, translate: (text) => `translated:${text}` });
});
afterEach(() => {
  cleanup();
  configureHostAdapter(previous);
});

describe("upstream capabilities on DishUI", () => {
  it("keeps the application barrel utilities/translations only", () => {
    for (const name of ["Button", "Icon", "SymbolBadge", "Tree", "Dialog", "Select", "LogPane", "Scrollbar"])
      expect(ui).not.toHaveProperty(name);
    expect(ui).toHaveProperty("fileIconName");
    expect(ui).toHaveProperty("Given");
    expect(ui).toHaveProperty("T");
  });

  it("preserves plugin text in controls while translating ordinary host labels", () => {
    const controls = <><Button>Run</Button><Input aria-label="Name" placeholder="Name" /><Checkbox label="Enabled" checked onChange={vi.fn()} /><Radio name="mode" label="Mode" checked onChange={vi.fn()} /></>;
    const { rerender } = render(<Verbatim.Provider value={false}>{controls}</Verbatim.Provider>);
    expect(screen.getByRole("button", { name: "translated:Run" })).toBeInTheDocument();
    expect(screen.getByPlaceholderText("translated:Name")).toBeInTheDocument();
    rerender(<Verbatim.Provider value>{controls}</Verbatim.Provider>);
    expect(screen.getByRole("button", { name: "Run" })).toBeInTheDocument();
    expect(screen.getByPlaceholderText("Name")).toBeInTheDocument();
    expect(screen.getByRole("checkbox", { name: "Enabled" })).toBeChecked();
    expect(screen.getByRole("radio", { name: "Mode" })).toBeChecked();
  });

  it("keeps supplied dialog text verbatim, but translates the library's own Close label", () => {
    render(<Verbatim.Provider value><Dialog open title="Plugin dialog" platform="other" onClose={vi.fn()} buttons={[{ label: "Proceed", onClick: vi.fn() }]}><Input placeholder="Plugin value" /></Dialog></Verbatim.Provider>);
    expect(screen.getByRole("dialog", { name: "Plugin dialog" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Proceed" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "translated:Close" })).toBeInTheDocument();
    expect(screen.getByPlaceholderText("Plugin value")).toBeInTheDocument();
  });

  it("preserves notification text/actions without translating Dismiss as plugin text", () => {
    const run = vi.fn();
    render(<Verbatim.Provider value><Toast level="info" title="Plugin title" body="Plugin body" actions={[{ label: "Plugin action", run }]} onClose={vi.fn()} /></Verbatim.Provider>);
    expect(screen.getByText("Plugin title")).toBeInTheDocument();
    expect(screen.getByText("Plugin body")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Plugin action" }));
    expect(run).toHaveBeenCalledOnce();
    expect(screen.getByRole("button", { name: "translated:Dismiss" })).toBeInTheDocument();
  });

  it("keeps per-argument action rows distinct and honors explicit unchecked state", () => {
    const execute = vi.fn();
    configureHostAdapter({ ...getHostAdapter(), getAction: () => ({ title: "Widget", checked: true }), executeActionFrom: execute });
    const rows = resolveMenuItems([
      { kind: "action", action: "toggle", arg: "one", checked: false },
      { kind: "action", action: "toggle", arg: "two" },
    ]);
    expect(rows.map((row) => row.key)).toEqual(["toggle|one", "toggle|two"]);
    expect(rows.map((row) => row.checked)).toEqual([false, true]);
    rows[0]!.run?.();
    expect(execute).toHaveBeenCalledWith("menu", "toggle", "one");
  });

  it("restores splitter sizes by panel id and persists keyboard resize commits", () => {
    const storageKey = "dishui-merge-test-split";
    const changed = vi.fn();
    persistentState.setItem(storageKey, JSON.stringify({ left: 30, right: 70 }));
    try {
      render(<SplitGroup storageKey={storageKey} onLayoutChanged={changed}>
        <SplitPanel id="left">Left</SplitPanel><SplitHandle /><SplitPanel id="right">Right</SplitPanel>
      </SplitGroup>);
      const separator = screen.getByRole("separator");
      expect(separator).toHaveAttribute("aria-valuenow", "30");
      fireEvent.keyDown(separator, { key: "ArrowRight" });
      const layout = JSON.parse(persistentState.getItem(storageKey)!);
      expect(layout.left).toBeGreaterThan(30);
      expect(layout.left + layout.right).toBeCloseTo(100);
      expect(changed).toHaveBeenLastCalledWith(layout, { isUserInteraction: true, requestedLayout: layout });
    } finally {
      persistentState.removeItem(storageKey);
    }
  });

  it("renders ReactNode/zero tree details and clears the focus context on unmount", () => {
    const setContext = vi.fn();
    configureHostAdapter({ ...getHostAdapter(), setContext });
    const { unmount } = render(<Tree roots={["one", "two"]} getKey={(node) => node} getLabel={(node) => node} getChildren={() => []} isExpandable={() => false} getDetail={(node) => node === "one" ? <b>Detail</b> : 0} focusContext="pluginTreeFocus" />);
    expect(screen.getByText("Detail")).toBeInTheDocument();
    expect(screen.getByText("0")).toBeInTheDocument();
    fireEvent.focus(screen.getByRole("tree"));
    expect(setContext).toHaveBeenLastCalledWith("pluginTreeFocus", true);
    unmount();
    expect(setContext).toHaveBeenLastCalledWith("pluginTreeFocus", false);
  });
});
