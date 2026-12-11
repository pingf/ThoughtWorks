import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import type { AgentProvider, AgentTask, DispatchLogEntry, DispatchedTask, DispatchedWindow } from "@/bindings";
import { commands } from "@/platform/ipc";
import { persistentState } from "@/platform/persistentState";
import { useProject } from "@/platform/project";
import { dragSession } from "@/ui";
import { provideEditorService } from "@/workbench/contributions";
import { EDITOR_PANEL_ID, useToolWindowLayout } from "@/workbench/toolwindows/store";
import { openPathLink } from "./Markdown";
import { AGENT_CARD_DRAG, MultiAgentView, promoteAgentToFront, reorderWithinGroup } from "./MultiAgentView";
import { useAgents } from "./store";

function makeProvider(id: string, name: string): AgentProvider {
  return {
    id,
    name,
    installed: true,
    commandOverridden: false,
    source: { kind: "builtin" },
  } as unknown as AgentProvider;
}

function makeTask(id: string, provider: string, title: string, status: AgentTask["status"]): AgentTask {
  return {
    id,
    provider,
    title,
    status,
    createdMs: 1_700_000_000_000,
    updatedMs: 1_700_000_000_000,
    model: null,
    error: null,
  } as unknown as AgentTask;
}

describe("MultiAgentView search & category drag-and-drop", () => {
  const originalAgents = useAgents.getState();
  const originalProject = useProject.getState();

  beforeEach(() => {
    persistentState.removeItem("thoughtworks.agentGroupOrder.v1");
    persistentState.removeItem("thoughtworks.agentAliases.v1");
    useProject.setState({ project: { root: "/repo", trusted: true } as never });
    useAgents.setState({
      loaded: true,
      providers: [
        makeProvider("claude", "Claude Code"),
        makeProvider("codex", "Codex"),
        makeProvider("cursor", "Cursor"),
        makeProvider("kiro", "Kiro"),
      ],
      tasks: new Map([
        ["t1", makeTask("t1", "claude", "Refactor auth module", "running")],
        ["t2", makeTask("t2", "codex", "Fix gateway tests", "running")],
        ["t3", makeTask("t3", "cursor", "Audit CSS tokens", "ready")],
        ["t4", makeTask("t4", "kiro", "Draft release notes", "ready")],
      ]),
      docked: null,
      unread: new Set(),
    });
  });

  afterEach(() => {
    cleanup();
    useAgents.setState(originalAgents);
    useProject.setState(originalProject);
    persistentState.removeItem("thoughtworks.agentGroupOrder.v1");
  });

  it("reorders IDs cleanly within a group", () => {
    expect(reorderWithinGroup(["a", "b", "c"], "c", "a", "before")).toEqual(["c", "a", "b"]);
    expect(reorderWithinGroup(["a", "b", "c"], "a", "b", "after")).toEqual(["b", "a", "c"]);
    expect(reorderWithinGroup(["a", "b", "c"], "x", "a", "before")).toEqual(["a", "b", "c"]);
  });

  it("filters Working and Idle agents by agent name or session title", () => {
    render(<MultiAgentView />);
    const search = screen.getByLabelText("Search agents or sessions");

    // Match by session title in Working group
    fireEvent.change(search, { target: { value: "gateway" } });
    const workingGroup = screen.getByTestId("agent-group-working");
    expect(within(workingGroup).getByText("Codex")).toBeVisible();
    expect(within(workingGroup).queryByText("Claude Code")).toBeNull();
    expect(screen.queryByTestId("agent-group-idle")).toBeNull();

    // Match by agent name in Idle group
    fireEvent.change(search, { target: { value: "kiro" } });
    expect(screen.queryByTestId("agent-group-working")).toBeNull();
    const idleGroup = screen.getByTestId("agent-group-idle");
    expect(within(idleGroup).getByText("Kiro")).toBeVisible();
    expect(within(idleGroup).queryByText("Cursor")).toBeNull();

    // No matches shows empty state and clear button restores both groups
    fireEvent.change(search, { target: { value: "nonexistent-xyz" } });
    expect(screen.getByText("No matching agents or sessions")).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "Clear search" }));
    expect(screen.getByTestId("agent-group-working")).toBeVisible();
    expect(screen.getByTestId("agent-group-idle")).toBeVisible();
  });

  it("supports drag-and-drop reordering within Working and Idle independently, rejecting cross-group drops", () => {
    render(<MultiAgentView />);
    const getIds = (testId: string) =>
      [...screen.getByTestId(testId).querySelectorAll<HTMLElement>("[data-agent-id]")].map((el) => el.dataset.agentId);

    expect(getIds("agent-group-working")).toEqual(["claude", "codex"]);
    expect(getIds("agent-group-idle")).toEqual(["cursor", "kiro"]);

    const claudeCard = document.querySelector<HTMLElement>('[data-agent-id="claude"]')!;
    const cursorCard = document.querySelector<HTMLElement>('[data-agent-id="cursor"]')!;
    const rect = (top: number, height: number): DOMRect => ({
      top,
      bottom: top + height,
      height,
      left: 0,
      right: 200,
      width: 200,
      x: 0,
      y: top,
      toJSON: () => ({}),
    });
    vi.spyOn(claudeCard, "getBoundingClientRect").mockReturnValue(rect(0, 100));
    vi.spyOn(cursorCard, "getBoundingClientRect").mockReturnValue(rect(200, 100));

    const prevElementFromPoint = document.elementFromPoint;
    const elementFromPoint = vi.fn<(x: number, y: number) => Element | null>();
    document.elementFromPoint = elementFromPoint;

    try {
      // Drag codex before claude inside Working
      elementFromPoint.mockReturnValue(claudeCard);
      const workingDrag = dragSession({
        type: AGENT_CARD_DRAG,
        payload: JSON.stringify({ group: "working", id: "codex" }),
      });
      act(() => {
        expect(workingDrag.move(50, 10)).toBe(true);
        expect(workingDrag.drop(50, 10)).toBe(true);
      });

      expect(getIds("agent-group-working")).toEqual(["codex", "claude"]);
      expect(getIds("agent-group-idle")).toEqual(["cursor", "kiro"]);

      // Drag kiro before cursor inside Idle
      elementFromPoint.mockReturnValue(cursorCard);
      const idleDrag = dragSession({
        type: AGENT_CARD_DRAG,
        payload: JSON.stringify({ group: "idle", id: "kiro" }),
      });
      act(() => {
        expect(idleDrag.move(50, 210)).toBe(true);
        expect(idleDrag.drop(50, 210)).toBe(true);
      });

      expect(getIds("agent-group-idle")).toEqual(["kiro", "cursor"]);

      // Cross-group drag (Working codex -> Idle cursor) must be rejected and NOT change either group
      elementFromPoint.mockReturnValue(cursorCard);
      const crossDrag = dragSession({
        type: AGENT_CARD_DRAG,
        payload: JSON.stringify({ group: "working", id: "codex" }),
      });
      act(() => {
        expect(crossDrag.move(50, 210)).toBe(false);
        expect(crossDrag.drop(50, 210)).toBe(false);
      });

      expect(getIds("agent-group-working")).toEqual(["codex", "claude"]);
      expect(getIds("agent-group-idle")).toEqual(["kiro", "cursor"]);

      // Order is persisted in persistentState
      const saved = JSON.parse(persistentState.getItem("thoughtworks.agentGroupOrder.v1") ?? "{}");
      expect(saved).toEqual({ working: ["codex", "claude"], idle: ["kiro", "cursor"] });
    } finally {
      document.elementFromPoint = prevElementFromPoint;
    }
  });

  it("compresses the agent header into two rows (name+status+age on row 1, sessions+actions on row 2)", () => {
    render(<MultiAgentView />);
    const claudeCard = document.querySelector<HTMLElement>('[data-agent-id="claude"]')!;
    const headerRow = claudeCard.children[0] as HTMLElement;
    const actionRow = claudeCard.children[1] as HTMLElement;

    expect(within(headerRow).getByText("Claude Code")).toBeVisible();
    expect(within(headerRow).getByText("Working")).toBeVisible();
    expect(within(headerRow).queryByRole("button", { name: "New session with this agent" })).toBeNull();
    expect(within(headerRow).queryByRole("button", { name: "Memory Explorer" })).toBeNull();

    expect(within(actionRow).getByText("1 running · 1 sessions")).toBeVisible();
    expect(within(actionRow).getByRole("button", { name: "Clear agent sessions & context" })).toBeVisible();
    expect(within(actionRow).getByRole("button", { name: "Rename agent" })).toBeVisible();
    expect(within(actionRow).getByRole("button", { name: "Send instruction" })).toBeVisible();
    expect(within(actionRow).getByRole("button", { name: "New session with this agent" })).toBeVisible();
    expect(within(actionRow).queryByRole("button", { name: "Memory Explorer" })).toBeNull();
    // Third child is the session list directly (no separate 3rd header row)
    expect(within(claudeCard.children[2] as HTMLElement).getByText("Refactor auth module")).toBeVisible();
  });

  it("promotes a triggered agent to the top of Working while running and keeps it at the top of Idle once finished", () => {
    expect(promoteAgentToFront({ working: ["claude", "codex"], idle: ["cursor", "kiro"] }, "kiro")).toEqual({
      working: ["kiro", "claude", "codex"],
      idle: ["kiro", "cursor"],
    });

    render(<MultiAgentView />);
    const getIds = (testId: string) =>
      [...screen.getByTestId(testId).querySelectorAll<HTMLElement>("[data-agent-id]")].map((el) => el.dataset.agentId);

    expect(getIds("agent-group-working")).toEqual(["claude", "codex"]);
    expect(getIds("agent-group-idle")).toEqual(["cursor", "kiro"]);

    // Trigger kiro (previously last in Idle) -> moves to index 0 of Working
    act(() => {
      const next = new Map(useAgents.getState().tasks);
      next.set("t4", { ...makeTask("t4", "kiro", "Draft release notes", "running"), updatedMs: 1_700_000_005_000 });
      useAgents.setState({ tasks: next });
    });

    expect(getIds("agent-group-working")).toEqual(["kiro", "claude", "codex"]);
    expect(getIds("agent-group-idle")).toEqual(["cursor"]);

    // kiro finishes -> moves back to Idle at index 0 (ahead of cursor)
    act(() => {
      const next = new Map(useAgents.getState().tasks);
      next.set("t4", { ...makeTask("t4", "kiro", "Draft release notes", "ready"), updatedMs: 1_700_000_010_000 });
      useAgents.setState({ tasks: next });
    });

    expect(getIds("agent-group-working")).toEqual(["claude", "codex"]);
    expect(getIds("agent-group-idle")).toEqual(["kiro", "cursor"]);
  });
});

describe("openPathLink switches Center tab to Editor", () => {
  const originalLayout = useToolWindowLayout.getState();

  afterEach(() => {
    useToolWindowLayout.setState(originalLayout);
  });

  it("activates the Editor tab when Agents is currently active in Center", async () => {
    const openFile = vi.fn(async () => {});
    const focus = vi.fn();
    provideEditorService({ openFile, focus } as never);

    useToolWindowLayout.setState({
      ...originalLayout,
      center: { tabs: ["agents", EDITOR_PANEL_ID], active: "agents" },
    });

    openPathLink({ path: "/repo/src/app.ts", line: 12, col: 4 });

    expect(useToolWindowLayout.getState().center.active).toBe(EDITOR_PANEL_ID);
    expect(openFile).toHaveBeenCalledWith("/repo/src/app.ts", {
      selection: { line: 12, col: 4 },
      focus: true,
      preview: false,
    });
  });
});

describe("MultiAgentView cross-window dispatcher coordination", () => {
  const originalAgents = useAgents.getState();
  const originalProject = useProject.getState();

  beforeEach(() => {
    useProject.setState({ project: { root: "/workspace/frontend", trusted: true } as never });
    useAgents.setState({
      loaded: true,
      providers: [makeProvider("thought-agent", "ThoughtWorker"), makeProvider("claude", "Claude Code")],
      tasks: new Map([["fe-1", makeTask("fe-1", "claude", "Update UI form", "running")]]),
      docked: null,
      unread: new Set(),
    });
  });

  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
    useAgents.setState(originalAgents);
    useProject.setState(originalProject);
  });

  it("displays open windows, remote window agents, dispatch log, and dispatches instructions across windows", async () => {
    const windows: DispatchedWindow[] = [
      {
        window: "main",
        projectName: "frontend",
        projectRoot: "/workspace/frontend",
        current: true,
        trusted: true,
        light: false,
        activeTasks: 1,
        busyTasks: 1,
        installedProviders: 2,
      },
      {
        window: "project-2",
        projectName: "backend",
        projectRoot: "/workspace/backend",
        current: false,
        trusted: true,
        light: false,
        activeTasks: 1,
        busyTasks: 0,
        installedProviders: 2,
      },
    ];
    const allTasks: DispatchedTask[] = [
      {
        window: "main",
        projectName: "frontend",
        projectRoot: "/workspace/frontend",
        current: true,
        task: makeTask("fe-1", "claude", "Update UI form", "running"),
      },
      {
        window: "project-2",
        projectName: "backend",
        projectRoot: "/workspace/backend",
        current: false,
        task: makeTask("be-1", "claude", "Expose /api/profile", "ready"),
      },
    ];
    const logEntries: DispatchLogEntry[] = [
      {
        id: "log-1",
        kind: "relay",
        fromWindow: "main",
        fromProject: "frontend",
        fromTaskId: "fe-1",
        fromLabel: "ThoughtWorker",
        toWindow: "project-2",
        toProject: "backend",
        toTaskId: "be-1",
        toLabel: "Expose /api/profile (claude)",
        preview: "Please include avatarUrl in the response",
        atMs: Date.now(),
      },
    ];

    vi.spyOn(commands, "agentDispatcherWindows").mockResolvedValue({ status: "ok", data: windows });
    vi.spyOn(commands, "agentDispatcherTasks").mockResolvedValue({ status: "ok", data: allTasks as never });
    vi.spyOn(commands, "agentDispatcherLog").mockResolvedValue({ status: "ok", data: logEntries });
    const dispatchSpy = vi.spyOn(commands, "agentDispatcherDispatch").mockResolvedValue({ status: "ok", data: null });

    render(<MultiAgentView />);

    // Cross-window dispatcher bar renders both windows
    const strip = await screen.findByTestId("cross-window-dispatcher");
    expect(within(strip).getByText("frontend")).toBeVisible();
    expect(within(strip).getByText("backend")).toBeVisible();

    // Remote window agent is shown and supports inline cross-window dispatch
    const remoteSection = await screen.findByTestId("cross-window-agents");
    expect(within(remoteSection).getByText("Expose /api/profile")).toBeVisible();
    fireEvent.click(within(remoteSection).getByRole("button", { name: "Dispatch instruction" }));

    const input = within(remoteSection).getByPlaceholderText("Send instruction to this remote session…");
    fireEvent.change(input, { target: { value: "Add pagination params" } });
    fireEvent.click(within(remoteSection).getByRole("button", { name: "Send" }));

    await waitFor(() => {
      expect(dispatchSpy).toHaveBeenCalledWith(
        "project-2",
        "be-1",
        { text: "Add pagination params", files: [], images: [] },
        false,
      );
    });

    // Coordination log shows ThoughtWorker's cross-window relay
    const logSection = await screen.findByTestId("dispatcher-log");
    expect(within(logSection).getByText("Please include avatarUrl in the response")).toBeVisible();
  });
});
