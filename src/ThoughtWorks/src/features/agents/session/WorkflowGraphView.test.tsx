import { describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { WorkflowGraph } from "@/bindings";
import { WorkflowGraphDock } from "./WorkflowGraphView";

const mockControl = vi.fn();
const mockSubmitFeedback = vi.fn();

vi.mock("@/platform/ipc", async (importOriginal) => {
  const real = await importOriginal<typeof import("@/platform/ipc")>();
  return {
    ...real,
    commands: {
      ...real.commands,
      agentWorkflowControl: (...args: unknown[]) => mockControl(...args),
      agentWorkflowSubmitFeedback: (...args: unknown[]) => mockSubmitFeedback(...args),
    },
  };
});

function waitingGraph(): WorkflowGraph {
  return {
    id: "wf-test",
    ownerTaskId: "task-tw",
    ownerWindow: "main",
    title: "Release Pipeline",
    goal: "Build and review",
    status: "waitingFeedback",
    requireApproval: false,
    createdMs: 1000,
    updatedMs: 2000,
    startedMs: 1000,
    endedMs: null,
    events: [],
    nodes: [
      {
        id: "build",
        title: "Build Service",
        description: null,
        kind: "agent",
        provider: "claude",
        window: null,
        model: null,
        isolation: "worktree",
        prompt: "Build service",
        waitCondition: { type: "all" },
        returnContract: {
          format: "json",
          requiredFields: ["status"],
          schema: null,
          maxChars: 1000,
          instructions: null,
          strict: true,
        },
        maxRetries: 1,
        timeoutSecs: null,
        status: "completed",
        attempt: 1,
        taskId: "worker-1",
        resolvedWindow: "main",
        startedMs: 1000,
        endedMs: 2000,
        inputPayloads: {},
        output: '{"status":"ok"}',
        returnValidation: {
          valid: true,
          format: "json",
          missingFields: [],
          truncated: false,
          warnings: [],
          extractedJson: '{"status":"ok"}',
        },
        error: null,
        feedback: [],
      },
      {
        id: "review",
        title: "Human Review Gate",
        description: null,
        kind: "feedbackGate",
        provider: null,
        window: null,
        model: null,
        isolation: "local",
        prompt: "Approve build",
        waitCondition: { type: "feedbackApproved" },
        returnContract: null,
        maxRetries: 1,
        timeoutSecs: null,
        status: "waitingFeedback",
        attempt: 1,
        taskId: null,
        resolvedWindow: null,
        startedMs: 2000,
        endedMs: null,
        inputPayloads: { build: '{"status":"ok"}' },
        output: null,
        returnValidation: null,
        error: null,
        feedback: [],
      },
    ],
    edges: [
      {
        id: "e1",
        from: "build",
        to: "review",
        label: "Build result",
        dataKey: "build",
        extractField: null,
        condition: { type: "onSuccess" },
        isFeedbackEdge: false,
        state: "transferred",
        lastPayloadPreview: '{"status":"ok"}',
      },
    ],
  };
}

describe("WorkflowGraphDock", () => {
  it("renders nodes, auto-focuses waiting feedback gate, and submits approval feedback", async () => {
    const graph = waitingGraph();
    mockSubmitFeedback.mockResolvedValue({
      status: "ok",
      data: { ...graph, status: "completed" },
    });

    render(<WorkflowGraphDock graphs={[graph]} onOpenDialog={() => undefined} />);

    expect(screen.getByTestId("workflow-graph-dock")).toBeTruthy();
    expect(screen.getByTestId("workflow-node-build")).toBeTruthy();
    expect(screen.getByTestId("workflow-node-review")).toBeTruthy();

    // Auto-selects the waitingFeedback node inspector
    await waitFor(() => {
      expect(screen.getByTestId("workflow-node-inspector")).toBeTruthy();
    });

    fireEvent.click(screen.getByRole("button", { name: "Approve" }));

    await waitFor(() => {
      expect(mockSubmitFeedback).toHaveBeenCalledWith(
        "wf-test",
        "review",
        "approve",
        "Approved",
        false,
      );
    });
  });
});
