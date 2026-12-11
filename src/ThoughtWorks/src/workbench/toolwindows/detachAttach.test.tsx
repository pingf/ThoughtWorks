import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { persistentState } from "@/platform/persistentState";
import { useProject } from "@/platform/project";
import { registerToolWindow } from "../contributions";
import {
  attachAllDetachedToolWindows,
  attachToolWindow,
  attachToolWindowToCenter,
  attachToolWindowToPanel,
  centerRegionOf,
  detachToolWindow,
  EDITOR_PANEL_ID,
  hideAllToolWindows,
  isPanelInCenter,
  isToolWindowDetached,
  isToolWindowVisible,
  loadToolWindowLayout,
  resetToolWindowLayout,
  setCenterSplit,
  showToolWindow,
  ungroupToolWindow,
  updateDetachedPanelRect,
  useToolWindowLayout,
} from "./store";
import { ToolWindowLayout } from "./ToolWindows";
import { PanelsButton } from "./PanelsMenu";

const disposers: Array<() => void> = [];

function registerPanel(id: string, title: string, anchor: "left" | "right" | "bottom") {
  disposers.push(
    registerToolWindow({
      id,
      title,
      icon: "layout",
      anchor,
      component: () => <div data-testid={`panel-content-${id}`}>{title} body</div>,
    }),
  );
}

beforeEach(() => {
  persistentState.clear();
  resetToolWindowLayout();
  useProject.setState({ project: { root: "/proj", name: "proj", trusted: true } as never });
  registerPanel("project", "Project", "left");
  registerPanel("terminal", "Terminal", "bottom");
  registerPanel("agents", "Agents", "right");
  registerPanel("problems", "Problems", "bottom");
  loadToolWindowLayout("/proj");
});

afterEach(() => {
  disposers.splice(0).forEach((d) => d());
  resetToolWindowLayout();
  persistentState.clear();
});

describe("Tool window detach, attach, sub-tabs, and Panels menu", () => {
  it("detaches any panel into a floating window and attaches it back to the workbench", () => {
    render(<ToolWindowLayout editor={<div data-testid="editor" />} />);
    act(() => showToolWindow("agents", true));
    expect(isToolWindowVisible("agents")).toBe(true);
    expect(isToolWindowDetached("agents")).toBe(false);

    // Detach Agents into a floating panel.
    act(() => detachToolWindow("agents"));
    expect(isToolWindowDetached("agents")).toBe(true);
    expect(isToolWindowVisible("agents")).toBe(true);
    const floating = document.querySelector('[data-floating-panel="agents"]') as HTMLElement;
    expect(floating).toBeTruthy();
    expect(floating.hidden).toBe(false);
    expect(within(floating).getByTestId("panel-content-agents")).toBeVisible();

    // Update position/size and verify persistence across reload.
    act(() => updateDetachedPanelRect("agents", { x: 140, y: 90, width: 520, height: 420 }));
    act(() => loadToolWindowLayout("/proj"));
    expect(isToolWindowDetached("agents")).toBe(true);
    expect(useToolWindowLayout.getState().detached["agents"]).toMatchObject({
      x: 140,
      y: 90,
      width: 520,
      height: 420,
      visible: true,
    });

    // Attach back via the floating header button.
    fireEvent.click(within(floating).getByRole("button", { name: "Attach to Workbench" }));
    expect(isToolWindowDetached("agents")).toBe(false);
    expect(isToolWindowVisible("agents")).toBe(true);
    expect(document.querySelector('[data-floating-panel="agents"]')).toBeNull();
  });

  it("attaches multiple panels together into docked sub-tabs and supports switching, detaching one tab, and ungrouping", () => {
    render(<ToolWindowLayout editor={<div data-testid="editor" />} />);
    act(() => showToolWindow("agents", true));
    act(() => attachToolWindowToPanel("terminal", "agents"));
    act(() => attachToolWindowToPanel("problems", "agents"));

    const subtabs = document.querySelector("[data-panel-subtabs]") as HTMLElement;
    expect(subtabs).toBeTruthy();
    const tabs = within(subtabs).getAllByRole("tab");
    expect(tabs.map((t) => t.getAttribute("data-panel-subtab"))).toEqual(["agents", "terminal", "problems"]);
    expect(isToolWindowVisible("problems")).toBe(true);
    expect(isToolWindowVisible("agents")).toBe(false);

    // Click Agents sub-tab to switch.
    fireEvent.click(tabs[0]!);
    expect(isToolWindowVisible("agents")).toBe(true);
    expect(isToolWindowVisible("problems")).toBe(false);

    // Detach one sub-tab out into its own floating panel; the other two remain grouped.
    fireEvent.click(within(tabs[2]!).getByRole("button", { name: "Detach Problems" }));
    expect(isToolWindowDetached("problems")).toBe(true);
    expect(within(document.querySelector("[data-panel-subtabs]") as HTMLElement).getAllByRole("tab")).toHaveLength(2);

    // Ungroup the remaining pair dissolves the docked sub-tab bar.
    act(() => ungroupToolWindow("terminal"));
    expect(document.querySelector("[data-panel-subtabs]")).toBeNull();
  });

  it("attaches multiple panels into a detached floating panel as sub-tabs and re-attaches all", () => {
    render(<ToolWindowLayout editor={<div data-testid="editor" />} />);
    act(() => detachToolWindow("agents"));
    act(() => attachToolWindowToPanel("terminal", "agents"));

    const floating = document.querySelector('[data-floating-panel="agents"]') as HTMLElement;
    expect(floating).toBeTruthy();
    const tabs = within(floating).getAllByRole("tab");
    expect(tabs.map((t) => t.getAttribute("data-panel-subtab"))).toEqual(["agents", "terminal"]);
    expect(isToolWindowVisible("terminal")).toBe(true);

    // Switch back to Agents inside the floating panel.
    fireEvent.click(tabs[0]!);
    expect(isToolWindowVisible("agents")).toBe(true);
    expect(isToolWindowVisible("terminal")).toBe(false);

    // Hide All / Restore All includes detached floating panels.
    act(() => hideAllToolWindows());
    expect(isToolWindowVisible("agents")).toBe(false);
    act(() => hideAllToolWindows());
    expect(isToolWindowVisible("agents")).toBe(true);

    // Attach all floating panels back to the workbench.
    act(() => attachAllDetachedToolWindows());
    expect(isToolWindowDetached("agents")).toBe(false);
    expect(isToolWindowDetached("terminal")).toBe(false);
    expect(document.querySelector("[data-floating-panel]")).toBeNull();
  });

  it("renders a dedicated Panels menu grouped by mutual-exclusion slots without Hide All", async () => {
    render(
      <>
        <PanelsButton />
        <ToolWindowLayout editor={<div data-testid="editor" />} />
      </>,
    );

    // Initially Project is visible (default left), Terminal is hidden.
    expect(isToolWindowVisible("project")).toBe(true);
    expect(isToolWindowVisible("terminal")).toBe(false);

    // Open the Panels menu: Bottom Left has 2 mutually exclusive panels (Problems & Terminal).
    fireEvent.click(screen.getByRole("button", { name: "Panels" }));
    const menu = await screen.findByRole("menu", { name: "Panels" });
    expect(within(menu).getByText("Bottom Left (Exclusive)")).toBeInTheDocument();
    expect(within(menu).queryByText("Hide All Panels")).toBeNull();
    expect(within(menu).queryByText("Restore All Panels")).toBeNull();

    const projectItem = within(menu).getByRole("menuitemcheckbox", { name: /Project/ });
    const terminalItem = within(menu).getByRole("menuitemcheckbox", { name: /Terminal/ });
    expect(projectItem).toHaveAttribute("aria-checked", "true");
    expect(terminalItem).toHaveAttribute("aria-checked", "false");

    fireEvent.click(terminalItem);
    expect(isToolWindowVisible("terminal")).toBe(true);

    // Detach Agents: popover stays open and immediately shows "Floating (Independent)" with live checkbox toggle.
    act(() => detachToolWindow("agents"));
    expect(isToolWindowVisible("agents")).toBe(true);

    expect(within(menu).getByText("Floating (Independent)")).toBeInTheDocument();
    const agentsItem = within(menu).getByRole("menuitemcheckbox", { name: /Agents/ });
    expect(agentsItem).toHaveAttribute("aria-checked", "true");
    fireEvent.click(agentsItem);
    expect(isToolWindowVisible("agents")).toBe(false);

    fireEvent.click(within(menu).getByRole("menuitemcheckbox", { name: /Agents/ }));
    expect(isToolWindowVisible("agents")).toBe(true);

    // Also verify explicit attachToolWindow to a specific slot.
    act(() => attachToolWindow("agents", "left-split"));
    expect(isToolWindowDetached("agents")).toBe(false);
    expect(useToolWindowLayout.getState().visible["left-split"]).toBe("agents");
  });

  it("highlights a target panel header on drag-over and attaches as a sub-tab on drop", () => {
    render(<ToolWindowLayout editor={<div data-testid="editor" />} />);
    act(() => showToolWindow("terminal", true));
    act(() => detachToolWindow("agents"));

    const targetHeader = document.querySelector('[data-panel-drop-header="terminal"]') as HTMLElement;
    const floatingHeader = document.querySelector('[data-floating-panel="agents"] [data-panel-drop-header="agents"]') as HTMLElement;
    expect(targetHeader).toBeTruthy();
    expect(floatingHeader).toBeTruthy();

    // Stub target header bounds so jsdom hit-testing sees the pointer inside it.
    targetHeader.getBoundingClientRect = () =>
      ({ left: 100, top: 200, right: 500, bottom: 236, width: 400, height: 36, x: 100, y: 200, toJSON: () => ({}) });

    fireEvent.pointerDown(floatingHeader, { button: 0, buttons: 1, clientX: 20, clientY: 20, pointerId: 1 });
    fireEvent.pointerMove(window, { button: 0, buttons: 1, clientX: 220, clientY: 215, pointerId: 1 });

    // Target header displays drop highlight & "Attach as tab" hint.
    expect(targetHeader).toHaveAttribute("data-panel-drop-target");
    expect(within(targetHeader).getByText("Attach as tab")).toBeInTheDocument();

    // Release merges Agents into Terminal as sub-tabs.
    fireEvent.pointerUp(window, { button: 0, buttons: 0, clientX: 220, clientY: 215, pointerId: 1 });

    expect(isToolWindowDetached("agents")).toBe(false);
    expect(isToolWindowVisible("agents")).toBe(true);
    const subtabs = document.querySelector("[data-panel-subtabs]") as HTMLElement;
    expect(subtabs).toBeTruthy();
    expect(
      within(subtabs)
        .getAllByRole("tab")
        .map((t) => t.getAttribute("data-panel-subtab")),
    ).toEqual(["terminal", "agents"]);
  });

  it("treats Editor as a panel: can attach panels to Center as sub-tabs, detach Editor, and attach Editor to side slots", () => {
    render(<ToolWindowLayout editor={<div data-testid="editor">File Editor</div>} />);
    expect(isPanelInCenter(EDITOR_PANEL_ID)).toBe(true);
    expect(screen.getByTestId("editor")).toBeVisible();

    // Attach Agents into Center alongside Editor -> Center shows sub-tabs ["editor", "agents"].
    act(() => attachToolWindowToCenter("agents"));
    expect(isPanelInCenter("agents")).toBe(true);
    const center = document.querySelector("[data-center-panel]") as HTMLElement;
    const tabs = within(center).getAllByRole("tab");
    expect(tabs.map((t) => t.getAttribute("data-panel-subtab"))).toEqual([EDITOR_PANEL_ID, "agents"]);
    expect(within(center).getByTestId("panel-content-agents")).toBeVisible();

    // Switch back to Editor sub-tab in Center.
    fireEvent.click(tabs[0]!);
    expect(screen.getByTestId("editor")).toBeVisible();

    // Detach Editor into its own floating panel.
    act(() => detachToolWindow(EDITOR_PANEL_ID));
    expect(isToolWindowDetached(EDITOR_PANEL_ID)).toBe(true);
    const floatEditor = document.querySelector(`[data-floating-panel="${EDITOR_PANEL_ID}"]`) as HTMLElement;
    expect(floatEditor).toBeTruthy();
    expect(within(floatEditor).getByTestId("editor")).toBeVisible();

    // Attach Editor into a side panel (Terminal at bottom) as a sub-tab.
    act(() => showToolWindow("terminal", true));
    act(() => attachToolWindowToPanel(EDITOR_PANEL_ID, "terminal"));
    expect(isToolWindowDetached(EDITOR_PANEL_ID)).toBe(false);
    expect(useToolWindowLayout.getState().visible.bottom).toBe(EDITOR_PANEL_ID);
    const bottomSlot = document.querySelector('[data-slot="bottom"]') as HTMLElement;
    expect(within(bottomSlot).getByTestId("editor")).toBeVisible();

    // Attach Editor back to Center (default home for Editor).
    act(() => attachToolWindow(EDITOR_PANEL_ID));
    expect(isPanelInCenter(EDITOR_PANEL_ID)).toBe(true);
    expect(within(document.querySelector("[data-center-panel]") as HTMLElement).getByTestId("editor")).toBeVisible();
  });

  it("splits the center core area into independent Center Top and Center Bottom regions with separate sub-tabs, divider, persistence, and Panels menu groups", async () => {
    render(
      <>
        <PanelsButton />
        <ToolWindowLayout editor={<div data-testid="editor">File Editor</div>} />
      </>,
    );

    // Initially only Center Top is rendered (no Center Bottom pane or divider).
    expect(document.querySelector('[data-center-region="center"]')).toBeTruthy();
    expect(document.querySelector('[data-center-region="center-bottom"]')).toBeNull();
    expect(screen.queryByRole("separator", { name: "Resize center panels" })).toBeNull();

    // Place Terminal into Center Bottom -> both Center Top (Editor) and Center Bottom (Terminal) render simultaneously.
    act(() => attachToolWindowToCenter("terminal", "center-bottom"));
    expect(centerRegionOf(EDITOR_PANEL_ID)).toBe("center");
    expect(centerRegionOf("terminal")).toBe("center-bottom");
    expect(isToolWindowVisible(EDITOR_PANEL_ID)).toBe(true);
    expect(isToolWindowVisible("terminal")).toBe(true);

    const topPane = document.querySelector('[data-center-region="center"]') as HTMLElement;
    const bottomPane = document.querySelector('[data-center-region="center-bottom"]') as HTMLElement;
    expect(topPane).toBeTruthy();
    expect(bottomPane).toBeTruthy();
    expect(screen.getByRole("separator", { name: "Resize center panels" })).toBeInTheDocument();
    expect(within(topPane).getByTestId("editor")).toBeVisible();
    expect(within(bottomPane).getByTestId("panel-content-terminal")).toBeVisible();

    // Attach Problems onto Terminal -> joins Center Bottom sub-tabs without disturbing Center Top.
    act(() => attachToolWindowToPanel("problems", "terminal"));
    expect(centerRegionOf("problems")).toBe("center-bottom");
    expect(within(topPane).getByTestId("editor")).toBeVisible();
    const bottomTabs = within(bottomPane).getAllByRole("tab");
    expect(bottomTabs.map((t) => t.getAttribute("data-panel-subtab"))).toEqual(["terminal", "problems"]);
    expect(within(bottomPane).getByTestId("panel-content-problems")).toBeVisible();

    // Update split ratio and verify persistence across reload.
    act(() => setCenterSplit(0.4));
    expect(useToolWindowLayout.getState().centerSplit).toBe(0.4);
    act(() => loadToolWindowLayout("/proj"));
    expect(useToolWindowLayout.getState().centerSplit).toBe(0.4);
    expect(useToolWindowLayout.getState().centerBottom.tabs).toEqual(["terminal", "problems"]);
    expect(useToolWindowLayout.getState().centerBottom.active).toBe("problems");

    // Panels menu lists all 8 regions in canonical order, with Center Top and Center Bottom (Exclusive) separated.
    fireEvent.click(screen.getByRole("button", { name: "Panels" }));
    const menu = await screen.findByRole("menu", { name: "Panels" });
    const headers = [...menu.querySelectorAll('[role="presentation"]')].map((el) => el.textContent).filter(Boolean);
    expect(headers).toEqual([
      "Left Top",
      "Left Bottom",
      "Center Top",
      "Center Bottom (Exclusive)",
      "Right Top",
      "Right Bottom",
      "Bottom Left",
      "Bottom Right",
    ]);
  });

  it("shows a Center Bottom drop zone while dragging a floating panel when Center Bottom is empty, and drops into it", () => {
    render(<ToolWindowLayout editor={<div data-testid="editor">File Editor</div>} />);
    act(() => detachToolWindow("agents"));

    const floatingHeader = document.querySelector(
      '[data-floating-panel="agents"] [data-panel-drop-header="agents"]',
    ) as HTMLElement;
    expect(document.querySelector('[data-panel-drop-header="region:center-bottom"]')).toBeNull();

    // Begin dragging the floating panel -> empty Center Bottom drop zone appears.
    fireEvent.pointerDown(floatingHeader, { button: 0, buttons: 1, clientX: 20, clientY: 20, pointerId: 1 });
    fireEvent.pointerMove(window, { button: 0, buttons: 1, clientX: 60, clientY: 60, pointerId: 1 });

    const dropZone = document.querySelector('[data-panel-drop-header="region:center-bottom"]') as HTMLElement;
    expect(dropZone).toBeTruthy();

    // Stub drop zone bounds and move pointer into it.
    dropZone.getBoundingClientRect = () =>
      ({ left: 200, top: 400, right: 800, bottom: 600, width: 600, height: 200, x: 200, y: 400, toJSON: () => ({}) });
    fireEvent.pointerMove(window, { button: 0, buttons: 1, clientX: 400, clientY: 500, pointerId: 1 });
    expect(dropZone).toHaveAttribute("data-panel-drop-target");
    expect(within(dropZone).getByText("Drop into Center Bottom")).toBeInTheDocument();

    // Release drops Agents into Center Bottom.
    fireEvent.pointerUp(window, { button: 0, buttons: 0, clientX: 400, clientY: 500, pointerId: 1 });
    expect(isToolWindowDetached("agents")).toBe(false);
    expect(centerRegionOf("agents")).toBe("center-bottom");
    expect(document.querySelector('[data-center-region="center-bottom"]')).toBeTruthy();
  });

  it("allows dragging panel items between region groups inside the Panels control menu", async () => {
    render(
      <>
        <PanelsButton />
        <ToolWindowLayout editor={<div data-testid="editor">File Editor</div>} />
      </>,
    );

    fireEvent.click(screen.getByRole("button", { name: "Panels" }));
    const menu = await screen.findByRole("menu", { name: "Panels" });
    const terminalItem = menu.querySelector('[data-panel-menu-item="terminal"]') as HTMLElement;
    const centerBottomGroup = menu.querySelector('[data-panels-drop-region="center-bottom"]') as HTMLElement;
    expect(terminalItem).toBeTruthy();
    expect(centerBottomGroup).toBeTruthy();

    // Stub Center Bottom group bounds for jsdom hit-testing.
    centerBottomGroup.getBoundingClientRect = () =>
      ({ left: 100, top: 300, right: 340, bottom: 360, width: 240, height: 60, x: 100, y: 300, toJSON: () => ({}) });

    fireEvent.pointerDown(terminalItem, { button: 0, buttons: 1, clientX: 150, clientY: 120, pointerId: 1 });
    fireEvent.pointerMove(window, { button: 0, buttons: 1, clientX: 180, clientY: 330, pointerId: 1 });
    expect(centerBottomGroup).toHaveAttribute("data-drop-active");

    fireEvent.pointerUp(window, { button: 0, buttons: 0, clientX: 180, clientY: 330, pointerId: 1 });
    expect(centerRegionOf("terminal")).toBe("center-bottom");
  });
});
