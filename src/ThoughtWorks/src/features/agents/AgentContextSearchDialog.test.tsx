// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { AgentContextHit, AgentContextStats } from "@/bindings";

const mocks = vi.hoisted(() => ({
  agentContextSearch: vi.fn(),
  agentContextStats: vi.fn(),
  agentContextSetQuota: vi.fn(),
  windowFocusAgentSession: vi.fn(),
  openTask: vi.fn(),
  showError: vi.fn(),
}));

vi.mock("@/platform/ipc", () => ({
  call: async <T,>(p: Promise<T>) => p,
  commands: {
    agentContextSearch: (...args: unknown[]) => mocks.agentContextSearch(...args),
    agentContextStats: (...args: unknown[]) => mocks.agentContextStats(...args),
    agentContextSetQuota: (...args: unknown[]) => mocks.agentContextSetQuota(...args),
    windowFocusAgentSession: (...args: unknown[]) => mocks.windowFocusAgentSession(...args),
  },
}));

vi.mock("@/workbench/messages", () => ({
  showError: (...args: unknown[]) => mocks.showError(...args),
}));

vi.mock("./store", async () => {
  const actual = await vi.importActual<typeof import("./store")>("./store");
  return {
    ...actual,
    openTask: (...args: unknown[]) => mocks.openTask(...args),
  };
});

import { AgentContextSearchDialog } from "./AgentContextSearchDialog";
import { useAgents } from "./store";

const sampleHits: AgentContextHit[] = [
  {
    projectKey: "proj-a",
    projectName: "payments-api",
    projectRoot: "/ws/payments-api",
    window: "main",
    currentWindow: true,
    windowOpen: true,
    taskId: "task-a1",
    provider: "claude-acp",
    title: "Stripe webhook retry",
    model: "claude-sonnet",
    status: "ready",
    createdMs: 1_700_000_000_000,
    updatedMs: 1_700_000_100_000,
    matchedMs: 1_700_000_090_000,
    matchedRole: "user",
    snippet: "Fix duplicate Stripe webhook retry handling in Salvo router",
    highlights: [[14, 28]],
    score: 0.91,
    vectorScore: 0.87,
    via: { neural: false, vector: true, lexical: true, fuzzy: false },
  },
  {
    projectKey: "proj-b",
    projectName: "thoughtworks-ui",
    projectRoot: "/ws/thoughtworks-ui",
    window: "project-2",
    currentWindow: false,
    windowOpen: true,
    taskId: "task-b2",
    provider: "codex",
    title: "DuckDB Vector Dialog",
    model: "gpt-5",
    status: "running",
    createdMs: 1_700_000_200_000,
    updatedMs: 1_700_000_300_000,
    matchedMs: 1_700_000_280_000,
    matchedRole: "assistant",
    snippet: "Stored vectorized context in DuckDB with cross-window switching.",
    highlights: [],
    score: 0.88,
    vectorScore: 0.82,
    via: { neural: true, vector: true, lexical: false, fuzzy: false },
  },
];

const sampleStats: AgentContextStats = {
  totalSessions: 2,
  totalChunks: 14,
  totalBytes: 24_576,
  defaultMaxBytes: 4 * 1024 * 1024,
  defaultMaxChunks: 2000,
  neuralModel: null,
  vssEnabled: true,
  ftsEnabled: true,
  agents: [
    {
      provider: "claude-acp",
      sessionCount: 1,
      chunkCount: 8,
      usedBytes: 16_384,
      maxBytes: 4 * 1024 * 1024,
      maxChunks: 2000,
      usageRatio: 0.004,
      neuralEmbeddedChunks: 0,
    },
    {
      provider: "codex",
      sessionCount: 1,
      chunkCount: 6,
      usedBytes: 8_192,
      maxBytes: 4 * 1024 * 1024,
      maxChunks: 2000,
      usageRatio: 0.002,
      neuralEmbeddedChunks: 0,
    },
  ],
};

describe("AgentContextSearchDialog", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    Element.prototype.scrollIntoView = vi.fn();
    useAgents.setState({
      providers: [
        { id: "claude-acp", name: "Claude Code" } as never,
        { id: "codex", name: "Codex" } as never,
      ],
    });
    mocks.agentContextSearch.mockResolvedValue(sampleHits);
    mocks.agentContextStats.mockResolvedValue(sampleStats);
    mocks.agentContextSetQuota.mockResolvedValue(sampleStats.agents[0]);
    mocks.windowFocusAgentSession.mockResolvedValue({ kind: "focused", label: "project-2" });
  });

  afterEach(() => {
    cleanup();
  });

  it("displays project, agent, session, timestamp, and snippet metadata", async () => {
    const onClose = vi.fn();
    render(<AgentContextSearchDialog open onClose={onClose} />);

    await waitFor(() => expect(screen.getByText("Stripe webhook retry")).toBeTruthy());
    expect(screen.getByText("payments-api")).toBeTruthy();
    expect(screen.getByText("thoughtworks-ui")).toBeTruthy();
    expect(screen.getByText("DuckDB Vector Dialog")).toBeTruthy();
    expect(screen.getAllByText("Claude Code").length).toBeGreaterThan(0);
    expect(screen.getAllByText("Codex").length).toBeGreaterThan(0);
    expect(screen.getByText("Current Window")).toBeTruthy();
    expect(screen.getByText("Open Window")).toBeTruthy();
  });

  it("opens local sessions directly and switches windows for other projects", async () => {
    const onClose = vi.fn();
    render(<AgentContextSearchDialog open onClose={onClose} />);

    await waitFor(() => expect(screen.getByText("Stripe webhook retry")).toBeTruthy());

    // Clicking a current-window hit opens task directly.
    fireEvent.click(screen.getByText("Stripe webhook retry"));
    await waitFor(() => expect(mocks.openTask).toHaveBeenCalledWith("task-a1"));
    expect(mocks.windowFocusAgentSession).not.toHaveBeenCalled();
    expect(onClose).toHaveBeenCalledTimes(1);

    // Selecting a different-project hit calls windowFocusAgentSession.
    fireEvent.click(screen.getByText("DuckDB Vector Dialog"));
    await waitFor(() =>
      expect(mocks.windowFocusAgentSession).toHaveBeenCalledWith("/ws/thoughtworks-ui", "task-b2"),
    );
  });

  it("shows per-agent storage quotas and allows updating a provider quota", async () => {
    render(<AgentContextSearchDialog open onClose={vi.fn()} />);

    await waitFor(() => expect(screen.getByText(/Quotas/)).toBeTruthy());
    fireEvent.click(screen.getByText(/Quotas/));

    await waitFor(() => expect(screen.getByTestId("agent-context-quotas")).toBeTruthy());
    const quotaButtons = screen.getAllByRole("button", { name: "Quota" });
    const clearButtons = screen.getAllByRole("button", { name: "Clear" });
    expect(clearButtons.length).toBe(quotaButtons.length);
    fireEvent.click(quotaButtons[0]!);

    const mbInput = screen.getByLabelText("Max storage in MB");
    fireEvent.change(mbInput, { target: { value: "8" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));

    await waitFor(() =>
      expect(mocks.agentContextSetQuota).toHaveBeenCalledWith("claude-acp", 8 * 1024 * 1024, 2000),
    );
  });
});
