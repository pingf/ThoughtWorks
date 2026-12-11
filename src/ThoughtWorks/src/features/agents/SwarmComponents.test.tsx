import { useRef } from "react";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { AgentSwarm, AgentTask, ReturnValidationResult, SwarmMember, SwarmPost, ThoughtDispatchPolicy } from "@/bindings";
import { HomeEditor } from "./HomeEditor";
import { SessionComposer } from "./session/SessionComposer";
import { SwarmGraph } from "./SwarmGraph";
import { SwarmOverview } from "./SwarmOverview";
import { SwarmEditor } from "./SwarmPanel";
import { SwarmToggle } from "./SwarmToggle";
import { resetSwarms, useSwarms, type SwarmMode } from "./swarm";
import type { SwarmPostKind } from "./swarmBoard";
import { updateDraft, useAgents } from "./store";

type ExtSwarm = AgentSwarm & { mode?: SwarmMode; policy?: ThoughtDispatchPolicy | null };
type ExtMember = SwarmMember & { window?: string | null; projectName?: string | null };
type ExtPost = SwarmPost & { kind?: SwarmPostKind | null; validation?: ReturnValidationResult | null };

const samplePolicy: ThoughtDispatchPolicy = {
  agents: [
    { providerId: "claude", enabled: true, model: null, isolation: null, roleHint: "Architect", returnContract: null },
    { providerId: "codex", enabled: true, model: "gpt-5", isolation: null, roleHint: null, returnContract: null },
  ],
  defaultReturnContract: {
    format: "json",
    requiredFields: ["status", "summary"],
    schema: null,
    maxChars: 2000,
    instructions: "Return concise JSON only.",
    strict: true,
  },
  requirePlanApproval: false,
};

const sampleMembers: ExtMember[] = [
  { name: "coordinator", task: "t-coord", provider: "claude", model: "opus-4" },
  { name: "api", task: "t-api", provider: "codex", model: "gpt-5", briefSeq: 1, machineLabel: "Build Box" },
  { name: "api-helper", task: "t-helper", provider: "claude", parent: "api", briefSeq: 2, window: "win-b", projectName: "Core" },
];

const sampleSwarm: ExtSwarm = {
  id: "swarm-1",
  title: "Ship Swarm v2",
  coordinator: "t-coord",
  projectRoot: "/repo",
  state: "running",
  mode: "conductor",
  policy: samplePolicy,
  createdMs: 1000,
  head: 3,
  members: sampleMembers,
};

const samplePosts: ExtPost[] = [
  { seq: 1, author: "coordinator", mentions: ["api"], text: "@api implement backend", timeMs: 1000 },
  {
    seq: 2,
    author: "api",
    mentions: ["api-helper"],
    text: "@api-helper [report] check schema",
    timeMs: 2000,
    kind: "report",
    validation: {
      valid: false,
      format: "json",
      missingFields: ["summary"],
      warnings: ["Missing required summary field"],
    },
  },
  {
    seq: 3,
    author: "thoughtworks",
    mentions: [],
    text: "[warning] api return contract missing summary",
    timeMs: 3000,
  },
];

const sampleTasks = new Map<string, AgentTask>([
  ["t-coord", { id: "t-coord", status: "ready", model: "opus-4" } as AgentTask],
  ["t-api", { id: "t-api", status: "running", model: "gpt-5" } as AgentTask],
  ["t-helper", { id: "t-helper", status: "ready", model: "sonnet-4" } as AgentTask],
]);

describe("Swarm UI components", () => {
  beforeEach(() => {
    resetSwarms();
    useAgents.setState({
      loaded: true,
      tasks: sampleTasks,
      providers: [
        { id: "claude", name: "Claude Code", installed: true, config: [] } as never,
        { id: "codex", name: "Codex", installed: true, config: [] } as never,
      ],
    });
  });

  afterEach(() => {
    cleanup();
    resetSwarms();
  });

  it("SwarmGraph defaults to flow view, renders cards/validation dot, and dispatches node & edge clicks", () => {
    const onOpenMember = vi.fn();
    const onThread = vi.fn();
    const onJump = vi.fn();

    render(
      <SwarmGraph
        swarm={sampleSwarm}
        posts={samplePosts}
        tasks={sampleTasks}
        onOpenMember={onOpenMember}
        onThread={onThread}
        onJump={onJump}
      />,
    );

    expect(screen.getByTestId("swarm-flow-graph")).toBeTruthy();
    expect(screen.getByTestId("swarm-flow-node-coordinator")).toBeTruthy();
    expect(screen.getByTestId("swarm-flow-node-api").getAttribute("data-status")).toBe("working");
    expect(screen.getByTestId("swarm-flow-invalid-api")).toBeTruthy();

    fireEvent.click(screen.getByTestId("swarm-flow-node-api-helper"));
    expect(onOpenMember).toHaveBeenCalledWith(expect.objectContaining({ name: "api-helper" }));

    fireEvent.click(screen.getByTestId("swarm-flow-edge-2"));
    expect(onJump).toHaveBeenCalledWith(2);

    // Can still switch to Mentions and Hive views.
    fireEvent.click(screen.getByRole("button", { name: "Mentions" }));
    expect(screen.queryByTestId("swarm-flow-graph")).toBeNull();
    expect(screen.getByTestId("swarm-mentions-viewport")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Hive" }));
    expect(screen.getByTestId("swarm-hive-viewport")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Flow" }));
    expect(screen.getByTestId("swarm-flow-graph")).toBeTruthy();
  });

  it("SwarmGraph supports arbitrary canvas panning, wide zooming, and Flow node dragging", () => {
    const onOpenMember = vi.fn();
    render(
      <SwarmGraph
        swarm={sampleSwarm}
        posts={samplePosts}
        tasks={sampleTasks}
        onOpenMember={onOpenMember}
        onThread={vi.fn()}
        onJump={vi.fn()}
      />,
    );

    const viewport = screen.getByTestId("swarm-flow-viewport");
    const stage = screen.getByTestId("swarm-flow-viewport-stage");

    const parseTranslate = (transform: string) => {
      const m = /translate\(([-\d.]+)px,\s*([-\d.]+)px\)/.exec(transform);
      return m ? { x: Number(m[1]), y: Number(m[2]) } : { x: 0, y: 0 };
    };

    // Drag canvas freely to pan.
    const startPos = parseTranslate(stage.style.transform);
    fireEvent.pointerDown(viewport, { button: 0, pointerId: 1, clientX: 100, clientY: 100 });
    fireEvent.pointerMove(viewport, { pointerId: 1, clientX: 240, clientY: 165 });
    fireEvent.pointerUp(viewport, { pointerId: 1, clientX: 240, clientY: 165 });
    const afterPanPos = parseTranslate(stage.style.transform);
    expect(afterPanPos.x).toBeCloseTo(startPos.x + 140, 1);
    expect(afterPanPos.y).toBeCloseTo(startPos.y + 65, 1);

    // Zoom out past the old 60% floor and zoom in past the old 150% ceiling.
    const zoomOut = screen.getByRole("button", { name: "Zoom Out" });
    const zoomIn = screen.getByRole("button", { name: "Zoom In" });
    const actualSize = screen.getByRole("button", { name: "Actual Size" });

    for (let i = 0; i < 6; i++) fireEvent.click(zoomOut);
    expect(Number.parseInt(actualSize.textContent ?? "100", 10)).toBeLessThan(50);

    fireEvent.click(actualSize);
    expect(actualSize.textContent).toBe("100%");

    for (let i = 0; i < 4; i++) fireEvent.click(zoomIn);
    expect(Number.parseInt(actualSize.textContent ?? "100", 10)).toBeGreaterThan(200);

    // Ctrl+wheel zooms at cursor; plain wheel pans freely.
    fireEvent.click(actualSize);
    fireEvent.wheel(viewport, { deltaY: -200, ctrlKey: true, clientX: 120, clientY: 80 });
    expect(Number.parseInt(actualSize.textContent ?? "100", 10)).toBeGreaterThan(100);

    const beforePan = stage.style.transform;
    fireEvent.wheel(viewport, { deltaX: 50, deltaY: -30 });
    expect(stage.style.transform).not.toBe(beforePan);

    // Drag a Flow node card: moves the card, suppresses click, and reveals Apply Layout reset.
    fireEvent.click(actualSize);
    const apiNode = screen.getByTestId("swarm-flow-node-api");
    const initialLeft = Number.parseFloat(apiNode.style.left);
    const initialTop = Number.parseFloat(apiNode.style.top);

    fireEvent.pointerDown(apiNode, { button: 0, pointerId: 2, clientX: 50, clientY: 50 });
    fireEvent.pointerMove(apiNode, { pointerId: 2, clientX: 170, clientY: 130 });
    fireEvent.pointerUp(apiNode, { pointerId: 2, clientX: 170, clientY: 130 });
    fireEvent.click(apiNode);

    expect(onOpenMember).not.toHaveBeenCalled();
    expect(Number.parseFloat(apiNode.style.left)).toBeCloseTo(initialLeft + 120, 1);
    expect(Number.parseFloat(apiNode.style.top)).toBeCloseTo(initialTop + 80, 1);

    // Resetting layout restores the node to its hierarchy coordinates.
    fireEvent.click(screen.getByRole("button", { name: "Apply Layout" }));
    expect(Number.parseFloat(apiNode.style.left)).toBeCloseTo(initialLeft, 1);
    expect(Number.parseFloat(apiNode.style.top)).toBeCloseTo(initialTop, 1);
  });

  it("SwarmFlow card preserves center summary and suppresses duplicate done pill after completion", () => {
    const doneSwarm: ExtSwarm = {
      ...sampleSwarm,
      state: "done",
      members: [
        { name: "coordinator", task: "t-coord", provider: "claude", model: "opus-4" },
        {
          name: "model-profile",
          task: "t-mp",
          provider: "codex",
          model: "gpt-5",
          briefSeq: 1,
          owns: "P2a: core/supernova-types/src/model_profile.rs",
        },
      ],
    };
    const donePosts: ExtPost[] = [
      { seq: 1, author: "coordinator", mentions: ["model-profile"], text: "@model-profile implement P2a", timeMs: 1000 },
      { seq: 2, author: "model-profile", mentions: ["coordinator"], text: "[done] finished model profile", timeMs: 2000, kind: "done" },
    ];
    const doneTasks = new Map<string, AgentTask>([
      ["t-coord", { id: "t-coord", status: "ready", model: "opus-4" } as AgentTask],
      ["t-mp", { id: "t-mp", status: "ready", model: "gpt-5" } as AgentTask],
    ]);

    render(
      <SwarmGraph
        swarm={doneSwarm}
        posts={donePosts}
        tasks={doneTasks}
        onOpenMember={vi.fn()}
        onThread={vi.fn()}
        onJump={vi.fn()}
      />,
    );

    const mpNode = screen.getByTestId("swarm-flow-node-model-profile");
    expect(mpNode.getAttribute("data-status")).toBe("done");
    // Center summary stays visible after completion.
    expect(screen.getByTestId("swarm-flow-summary-model-profile").textContent).toBe(
      "P2a: core/supernova-types/src/model_profile.rs",
    );
    // Only a single "Done" badge appears (no redundant lowercase "done" pill).
    expect(mpNode.textContent?.match(/done/gi)).toEqual(["Done"]);
  });

  it("SwarmOverview renders mode badge, read-only allowlist picker, and default return contract", () => {
    render(
      <SwarmOverview
        swarm={sampleSwarm}
        posts={samplePosts}
        onJump={vi.fn()}
        thread={null}
        onThread={vi.fn()}
      />,
    );

    expect(screen.getByTestId("swarm-mode-badge").textContent).toContain("Conductor");
    expect(screen.getByTestId("swarm-allowlist-readonly")).toBeTruthy();
    expect(screen.getByTestId("dispatchable-agents-trigger")).toBeTruthy();
    expect(screen.getByTestId("swarm-return-contract-badge").textContent).toContain("JSON");
    expect(screen.getByText(/status, summary/)).toBeTruthy();
  });

  it("SwarmToggle renders icon-only and reveals mode selector when active", () => {
    const onChange = vi.fn();
    const { rerender } = render(<SwarmToggle on={false} onChange={onChange} />);
    const toggleBtn = screen.getByRole("button", { name: "Swarm" });
    expect(toggleBtn.textContent?.trim()).toBe("");
    expect(toggleBtn.getAttribute("aria-pressed")).toBe("false");
    expect(screen.queryByTestId("swarm-mode-select")).toBeNull();

    rerender(<SwarmToggle on={true} onChange={onChange} />);
    expect(screen.getByRole("button", { name: "Swarm" }).textContent?.trim()).toBe("");
    expect(screen.getByRole("button", { name: "Swarm" }).getAttribute("aria-pressed")).toBe("true");
    expect(screen.getByTestId("swarm-mode-select")).toBeTruthy();

    // showMode={false} hides the inline mode selector so the icon button can sit in Composer's leading slot.
    rerender(<SwarmToggle on={true} showMode={false} onChange={onChange} />);
    expect(screen.queryByTestId("swarm-mode-select")).toBeNull();

    const onModeChange = vi.fn();
    rerender(<SwarmToggle on={true} onChange={onChange} mode="blackboard" onModeChange={onModeChange} />);
    expect(screen.getByTestId("swarm-mode-select")).toBeTruthy();
    expect(useSwarms.getState().draftMode).toBeNull();

    // Locked-on keeps the toggle button disabled once workers exist while still allowing mode switching.
    rerender(
      <SwarmToggle
        on={true}
        lockedOn={true}
        lockedTip="Swarm already has members."
        onChange={onChange}
        mode="conductor"
        onModeChange={onModeChange}
      />,
    );
    expect(screen.getByRole("button", { name: "Swarm" })).toBeDisabled();
    expect(screen.getByTestId("swarm-mode-select")).toBeTruthy();
  });

  it("HomeEditor places icon-only Swarm button before '+' and gates Agents picker on Swarm mode for all agents", () => {
    useAgents.setState({
      providers: [
        { id: "thought-agent", name: "ThoughtWorker", installed: true, config: [], source: { kind: "builtin" } } as never,
        { id: "claude", name: "Claude Code", installed: true, config: [], source: { kind: "builtin" } } as never,
        { id: "codex", name: "Codex", installed: true, config: [], source: { kind: "builtin" } } as never,
      ],
    });
    updateDraft({ provider: "thought-agent", swarm: false, compareTargets: [] });

    render(<HomeEditor />);

    const swarmBtn = screen.getByTestId("swarm-toggle");
    const addBtn = screen.getByRole("button", { name: "Add Context" });
    expect(swarmBtn.textContent?.trim()).toBe("");
    expect(swarmBtn.compareDocumentPosition(addBtn) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();

    // Even for ThoughtWorker, Agents picker and Swarm mode are hidden while Swarm is off.
    expect(screen.queryByTestId("dispatchable-agents-trigger")).toBeNull();
    expect(screen.queryByTestId("swarm-mode-select")).toBeNull();

    // Enabling Swarm reveals both Swarm mode and Agents picker.
    fireEvent.click(swarmBtn);
    expect(screen.getByTestId("swarm-mode-select")).toBeTruthy();
    expect(screen.getByTestId("dispatchable-agents-trigger")).toBeTruthy();

    // Switching to another agent (Claude Code) keeps Agents picker available while Swarm is on.
    updateDraft({ provider: "claude" });
    expect(screen.getByTestId("swarm-mode-select")).toBeTruthy();
    expect(screen.getByTestId("dispatchable-agents-trigger")).toBeTruthy();

    // Turning Swarm off hides Agents picker and Swarm mode again.
    fireEvent.click(screen.getByTestId("swarm-toggle"));
    expect(screen.queryByTestId("dispatchable-agents-trigger")).toBeNull();
    expect(screen.queryByTestId("swarm-mode-select")).toBeNull();
  });

  it("SessionComposer places icon-only Swarm button before '+' and shows Agents picker only in Swarm mode for all agents", () => {
    useAgents.setState({
      providers: [
        { id: "thought-agent", name: "ThoughtWorker", installed: true, config: [], source: { kind: "builtin" } } as never,
        { id: "claude", name: "Claude Code", installed: true, config: [], source: { kind: "builtin" } } as never,
        { id: "codex", name: "Codex", installed: true, config: [], source: { kind: "builtin" } } as never,
      ],
    });

    const baseTask = (overrides: Partial<AgentTask>): AgentTask =>
      ({
        id: "t-session-1",
        title: "Test task",
        provider: "thought-agent",
        model: null,
        status: "ready",
        isolation: "local",
        cwd: "/repo",
        projectRoot: "/repo",
        branch: null,
        base: null,
        createdMs: 1000,
        updatedMs: 1000,
        config: [],
        commands: [],
        queue: [],
        background: [],
        mcpOverrides: {},
        skillOverrides: {},
        memoryOverrides: null,
        dispatchPolicy: null,
        remote: null,
        swarm: null,
        ...overrides,
      }) as AgentTask;

    function SessionHarness({ task }: { task: AgentTask }) {
      const rootRef = useRef<HTMLDivElement>(null);
      return (
        <div ref={rootRef}>
          <SessionComposer
            task={task}
            focusRequest={0}
            focusRoot={rootRef}
            entries={[]}
            changes={[]}
            commits={[]}
            onOpenChanges={vi.fn()}
            onOpenSubagent={vi.fn()}
          />
        </div>
      );
    }

    // ThoughtWorker without Swarm: icon-only Swarm button precedes '+', Agents picker is hidden.
    const { rerender } = render(<SessionHarness task={baseTask({ provider: "thought-agent", swarm: null })} />);
    const swarmBtn = screen.getByTestId("swarm-toggle");
    const addBtn = screen.getByRole("button", { name: "Add Context" });
    expect(swarmBtn.textContent?.trim()).toBe("");
    expect(swarmBtn.compareDocumentPosition(addBtn) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(screen.queryByTestId("dispatchable-agents-trigger")).toBeNull();
    expect(screen.queryByTestId("swarm-mode-select")).toBeNull();

    // Non-ThoughtWorker (Claude Code) without Swarm: Agents picker is hidden.
    rerender(<SessionHarness task={baseTask({ provider: "claude", swarm: null })} />);
    expect(screen.queryByTestId("dispatchable-agents-trigger")).toBeNull();
    expect(screen.queryByTestId("swarm-mode-select")).toBeNull();

    // Non-ThoughtWorker (Claude Code) with Swarm enabled: both Swarm mode and Agents picker appear.
    useSwarms.setState({ swarms: new Map([[sampleSwarm.id, sampleSwarm]]) });
    rerender(
      <SessionHarness
        task={baseTask({
          provider: "claude",
          swarm: { swarmId: sampleSwarm.id, member: "coordinator" },
        })}
      />,
    );
    expect(screen.getByTestId("swarm-mode-select")).toBeTruthy();
    expect(screen.getByTestId("dispatchable-agents-trigger")).toBeTruthy();

    // ThoughtWorker with Swarm enabled: both Swarm mode and Agents picker appear.
    rerender(
      <SessionHarness
        task={baseTask({
          provider: "thought-agent",
          swarm: { swarmId: sampleSwarm.id, member: "coordinator" },
        })}
      />,
    );
    expect(screen.getByTestId("swarm-mode-select")).toBeTruthy();
    expect(screen.getByTestId("dispatchable-agents-trigger")).toBeTruthy();
  });

  it("SwarmPanel board renders kind badge, validation warning box, and ThoughtWorks system author", () => {
    useSwarms.setState({
      swarms: new Map([[sampleSwarm.id, sampleSwarm]]),
      posts: new Map([[sampleSwarm.id, samplePosts]]),
    });

    render(
      <SwarmEditor
        input={{
          id: "swarm:swarm-1",
          kind: "swarm",
          title: sampleSwarm.title,
          data: { swarmId: sampleSwarm.id, member: "api" },
        } as never}
      />,
    );

    expect(screen.getByTestId("post-validation-badge-2")).toBeTruthy();
    expect(screen.getByTestId("post-validation-2").textContent).toContain("Missing fields: summary");
    expect(screen.getByText("ThoughtWorks")).toBeTruthy();
  });
});
