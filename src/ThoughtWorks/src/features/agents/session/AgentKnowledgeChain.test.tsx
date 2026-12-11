import type { AgentEntry, AgentTask } from "@/bindings";
import { fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import {
  AgentKnowledgeChainButton,
  AgentKnowledgeChainDialog,
  ProcessKnowledgeBadges,
  TurnKnowledgeStrip,
} from "./AgentKnowledgeChain";
import { extractSessionKnowledge } from "./knowledgeTrace";

vi.mock("@/platform/actions", () => ({
  executeAction: vi.fn().mockResolvedValue(undefined),
}));

vi.mock("../ThoughtMemoryExplorer", () => ({
  ThoughtMemoryExplorerDialog: ({ open }: { open: boolean }) =>
    open ? <div data-testid="memory-explorer-dialog">Memory Explorer</div> : null,
}));

const MOCK_TASK: AgentTask = {
  id: "task-1",
  provider: "claude",
  title: "Analyze physics architecture",
  cwd: "/repo/demo",
  projectRoot: "/repo/demo",
  isolation: "local",
  branch: null,
  status: "ready",
  model: "claude-sonnet",
  config: [],
  commands: [],
  queue: [],
  background: [],
  mcpOverrides: {},
  skillOverrides: {},
  capabilities: null,
  createdMs: 1000,
  updatedMs: 5000,
  usage: null,
  error: null,
} as unknown as AgentTask;

const SAMPLE_ENTRIES: AgentEntry[] = [
  {
    type: "user",
    text: "How does floor collision work?",
    attachments: [],
    images: [],
    steered: false,
    sentMs: 1000,
    doneMs: 4000,
  },
  {
    type: "tool",
    id: "tool-mem-1",
    title: "mcp__thoughtworks__memory_search",
    kind: "search",
    status: "completed",
    output: JSON.stringify({
      intent: "diagnostic",
      weightL1: 1.4,
      weightL2: 1.18,
      weightL3: 0.9,
      items: [
        {
          key: "floor-top-y-invariant",
          tier: "l2",
          confidence: 0.91,
          evidenceCount: 3,
          projectKey: "demo",
          projectName: "ToyTown",
          content: "Building ground floor colliders align at FLOOR_TOP_Y = 0.15m.",
          tags: ["physics"],
        },
      ],
    }),
    command: null,
    locations: [],
    diffs: [],
    images: [],
    startedMs: null,
    endedMs: null,
  },
  {
    type: "tool",
    id: "tool-read-1",
    title: "read_file /repo/demo/src/physics.ts",
    kind: "read",
    status: "completed",
    output: "export const FLOOR_TOP_Y = 0.15;",
    command: null,
    locations: ["/repo/demo/src/physics.ts"],
    diffs: [],
    images: [],
    startedMs: 1500,
    endedMs: 1620,
  },
  {
    type: "tool",
    id: "tool-wiki-1",
    title: "mcp__thoughtworks__wiki_read",
    kind: "read",
    status: "completed",
    output: JSON.stringify({
      id: "w-floor",
      spaceId: "project",
      title: "Building Interiors Physics",
      kind: "concept",
      summary: "All 14 architecture styles include a solid floor collider.",
    }),
    command: null,
    locations: [],
    diffs: [],
    images: [],
    startedMs: null,
    endedMs: null,
  },
  {
    type: "agent",
    text: "Ground floor colliders sit at y = 0.15m across all 14 styles.",
  },
];

describe("AgentKnowledgeChain UI", () => {
  it("renders Memory & Wiki counts on the composer trigger button", () => {
    const trace = extractSessionKnowledge(SAMPLE_ENTRIES);
    const onOpen = vi.fn();
    render(<AgentKnowledgeChainButton trace={trace} onOpen={onOpen} />);

    expect(screen.getByText("Inference Chain")).toBeTruthy();
    expect(screen.getByText("M 1")).toBeTruthy();
    expect(screen.getByText("W 1")).toBeTruthy();

    fireEvent.click(screen.getByRole("button"));
    expect(onOpen).toHaveBeenCalledWith(null);
  });

  it("renders clickable Memory and Wiki provenance chips in TurnKnowledgeStrip", () => {
    const trace = extractSessionKnowledge(SAMPLE_ENTRIES);
    const turn0 = trace.byTurn.get(0)!;
    const onInspect = vi.fn();
    render(<TurnKnowledgeStrip summary={turn0} onInspect={onInspect} />);

    expect(screen.getByText("L2")).toBeTruthy();
    expect(screen.getByText("floor-top-y-invariant")).toBeTruthy();
    expect(screen.getByText("Building Interiors Physics")).toBeTruthy();

    fireEvent.click(screen.getByText("floor-top-y-invariant"));
    expect(onInspect).toHaveBeenCalledWith(turn0.memories[0]!.nodeId);
  });

  it("renders folded ProcessKnowledgeBadges and stops click propagation", () => {
    const trace = extractSessionKnowledge(SAMPLE_ENTRIES);
    const parentClick = vi.fn();
    const onInspect = vi.fn();
    render(
      <div onClick={parentClick}>
        <ProcessKnowledgeBadges summaries={trace.byTurn.get(0)!.tools} onInspect={onInspect} />
      </div>,
    );

    fireEvent.click(screen.getByText("Wiki"));
    expect(onInspect).toHaveBeenCalledWith(trace.wikiPages[0]!.nodeId);
    expect(parentClick).not.toHaveBeenCalled();
  });

  it("opens in Execution Trace view showing chronological tools/memory/wiki and switches to Knowledge Lineage", () => {
    const trace = extractSessionKnowledge(SAMPLE_ENTRIES);
    const onClose = vi.fn();
    const onJumpToTurn = vi.fn();
    render(
      <AgentKnowledgeChainDialog
        open
        onClose={onClose}
        task={MOCK_TASK}
        entries={SAMPLE_ENTRIES}
        initialNodeId={trace.memories[0]!.nodeId}
        onJumpToTurn={onJumpToTurn}
      />,
    );

    expect(screen.getByText("Agent Knowledge Inference Chain")).toBeTruthy();
    // Default Execution Trace swimlanes + chronological tool call
    expect(screen.getByText("Turn & Reply")).toBeTruthy();
    expect(screen.getByText("Shared Memory")).toBeTruthy();
    expect(screen.getByText("Tools & Agents")).toBeTruthy();
    expect(screen.getByText("read_file src/physics.ts")).toBeTruthy();
    expect(screen.getAllByText("floor-top-y-invariant").length).toBeGreaterThan(0);

    // Interactive viewport controls: Zoom In / Reset / Fit to View
    expect(screen.getByRole("button", { name: "Reset zoom (100%)" })).toHaveTextContent("100%");
    fireEvent.click(screen.getByRole("button", { name: "Zoom in" }));
    expect(screen.getByRole("button", { name: "Reset zoom (100%)" })).toHaveTextContent("125%");
    fireEvent.click(screen.getByRole("button", { name: "Reset zoom (100%)" }));
    expect(screen.getByRole("button", { name: "Reset zoom (100%)" })).toHaveTextContent("100%");
    expect(screen.getByRole("button", { name: "Fit" })).toBeTruthy();

    // Switch to 4-column Knowledge Lineage view
    fireEvent.click(screen.getByRole("tab", { name: /Knowledge Lineage/i }));
    expect(screen.getByText("User Turns")).toBeTruthy();
    expect(screen.getByText("Agent Outcomes")).toBeTruthy();
    expect(screen.getAllByText("LLM Wiki").length).toBeGreaterThanOrEqual(2);

    fireEvent.click(screen.getByRole("button", { name: /Jump to T1/i }));
    expect(onJumpToTurn).toHaveBeenCalledWith(0);
    expect(onClose).toHaveBeenCalled();
  });

  it("shows floating full-text overlay when clicking Execution Trace or Knowledge Lineage cards", () => {
    const longContent =
      "## Floor Invariant\n\nAlways place **interior floor surfaces** so their **top face** aligns with `y = 0`.\n\n" +
      "Additional full detail marker: UNTRUNCATED_TAIL_TOKEN_98765.";
    const entries: AgentEntry[] = [
      SAMPLE_ENTRIES[0]!,
      {
        type: "tool",
        id: "t-mem-long",
        title: "memory_search",
        kind: "read",
        status: "completed",
        locations: [],
        command: null,
        output: JSON.stringify({
          intent: "architecture",
          memories: [
            {
              key: "floor-top-y-invariant",
              tier: "l2",
              confidence: 0.91,
              evidenceCount: 3,
              content: longContent,
              generalizability: "3D Rapier physics interiors",
            },
          ],
        }),
        diffs: [],
        startedMs: 1000,
        endedMs: 1050,
      },
      SAMPLE_ENTRIES[4]!,
    ];

    render(
      <AgentKnowledgeChainDialog
        open
        onClose={() => {}}
        task={MOCK_TASK}
        entries={entries}
      />,
    );

    // Click the Execution Trace memory card -> floating full-text card appears with untruncated content.
    const traceCard = screen.getByRole("option", { name: /floor-top-y-invariant/i });
    fireEvent.click(traceCard);
    const floating = screen.getByTestId("trace-floating-fulltext");
    expect(floating).toHaveTextContent("UNTRUNCATED_TAIL_TOKEN_98765");
    expect(Array.from(floating.querySelectorAll("strong")).map((el) => el.textContent)).toContain(
      "interior floor surfaces",
    );

    // Close via close button
    fireEvent.click(screen.getByRole("button", { name: "Close full text" }));
    expect(screen.queryByTestId("trace-floating-fulltext")).toBeNull();

    // Switch to Knowledge Lineage and click the memory node -> floating full-text card appears too
    fireEvent.click(screen.getByRole("tab", { name: /Knowledge Lineage/i }));
    const lineageCard = screen.getByRole("option", { name: /floor-top-y-invariant/i });
    fireEvent.click(lineageCard);
    expect(screen.getByTestId("trace-floating-fulltext")).toHaveTextContent("UNTRUNCATED_TAIL_TOKEN_98765");
  });
});
