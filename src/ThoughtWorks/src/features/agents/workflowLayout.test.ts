import { describe, expect, it } from "vitest";
import type { WorkflowGraph } from "@/bindings";
import {
  computeWorkflowStats,
  contractSummaryLabel,
  edgeConditionLabel,
  layoutWorkflowGraph,
  waitConditionLabel,
} from "./workflowLayout";

function sampleGraph(): WorkflowGraph {
  return {
    id: "wf-1",
    ownerTaskId: "task-1",
    ownerWindow: "main",
    title: "API + UI Delivery",
    goal: "Ship endpoint and frontend",
    status: "running",
    requireApproval: false,
    createdMs: 1000,
    updatedMs: 2000,
    startedMs: 1000,
    endedMs: null,
    events: [],
    nodes: [
      {
        id: "spec",
        title: "Design Contract",
        description: null,
        kind: "agent",
        provider: "claude",
        window: null,
        model: null,
        isolation: "local",
        prompt: "Design API",
        waitCondition: { type: "all" },
        returnContract: {
          format: "json",
          requiredFields: ["status", "schema"],
          schema: null,
          maxChars: 2000,
          instructions: null,
          strict: true,
        },
        maxRetries: 1,
        timeoutSecs: null,
        status: "completed",
        attempt: 1,
        taskId: "w-1",
        resolvedWindow: "main",
        startedMs: 1000,
        endedMs: 5000,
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
        id: "backend",
        title: "Backend Impl",
        description: null,
        kind: "agent",
        provider: "codex",
        window: null,
        model: null,
        isolation: "worktree",
        prompt: "Implement backend",
        waitCondition: { type: "all" },
        returnContract: null,
        maxRetries: 1,
        timeoutSecs: null,
        status: "running",
        attempt: 1,
        taskId: "w-2",
        resolvedWindow: "main",
        startedMs: 5000,
        endedMs: null,
        inputPayloads: { api: '{"status":"ok"}' },
        output: null,
        returnValidation: null,
        error: null,
        feedback: [],
      },
      {
        id: "frontend",
        title: "Frontend Impl",
        description: null,
        kind: "agent",
        provider: "antigravity",
        window: null,
        model: null,
        isolation: "worktree",
        prompt: "Implement UI",
        waitCondition: { type: "all" },
        returnContract: null,
        maxRetries: 1,
        timeoutSecs: null,
        status: "completed",
        attempt: 1,
        taskId: "w-3",
        resolvedWindow: "main",
        startedMs: 5000,
        endedMs: 9000,
        inputPayloads: { api: '{"status":"ok"}' },
        output: "UI done",
        returnValidation: null,
        error: null,
        feedback: [],
      },
      {
        id: "gate",
        title: "QA Gate",
        description: null,
        kind: "feedbackGate",
        provider: null,
        window: null,
        model: null,
        isolation: "local",
        prompt: "Review integration",
        waitCondition: { type: "quorum", count: 2 },
        returnContract: null,
        maxRetries: 1,
        timeoutSecs: null,
        status: "waitingFeedback",
        attempt: 1,
        taskId: null,
        resolvedWindow: null,
        startedMs: 9000,
        endedMs: null,
        inputPayloads: {},
        output: null,
        returnValidation: null,
        error: null,
        feedback: [
          {
            id: "fb-1",
            nodeId: "gate",
            source: "worker",
            author: "risks",
            kind: "comment",
            message: "Double-check error status codes",
            createdMs: 9100,
          },
        ],
      },
    ],
    edges: [
      {
        id: "e1",
        from: "spec",
        to: "backend",
        label: "API schema",
        dataKey: "api",
        extractField: "schema",
        condition: { type: "onSuccess" },
        isFeedbackEdge: false,
        state: "transferred",
        lastPayloadPreview: "{}",
      },
      {
        id: "e2",
        from: "spec",
        to: "frontend",
        label: "API schema",
        dataKey: "api",
        extractField: "schema",
        condition: { type: "onSuccess" },
        isFeedbackEdge: false,
        state: "transferred",
        lastPayloadPreview: "{}",
      },
      {
        id: "e3",
        from: "backend",
        to: "gate",
        label: null,
        dataKey: "backend",
        extractField: null,
        condition: { type: "onSuccess" },
        isFeedbackEdge: false,
        state: "idle",
        lastPayloadPreview: null,
      },
      {
        id: "e4",
        from: "frontend",
        to: "gate",
        label: null,
        dataKey: "frontend",
        extractField: null,
        condition: { type: "onSuccess" },
        isFeedbackEdge: false,
        state: "satisfied",
        lastPayloadPreview: null,
      },
      {
        id: "e5",
        from: "gate",
        to: "backend",
        label: "Rework",
        dataKey: null,
        extractField: null,
        condition: { type: "onFeedbackRejected" },
        isFeedbackEdge: true,
        state: "idle",
        lastPayloadPreview: null,
      },
    ],
  };
}

describe("workflowLayout", () => {
  it("computes topological columns and separates feedback loopback edges", () => {
    const graph = sampleGraph();
    const layout = layoutWorkflowGraph(graph);
    const byId = new Map(layout.nodes.map((n) => [n.node.id, n]));

    expect(byId.get("spec")?.rank).toBe(0);
    expect(byId.get("backend")?.rank).toBe(1);
    expect(byId.get("frontend")?.rank).toBe(1);
    expect(byId.get("gate")?.rank).toBe(2);
    expect(byId.get("backend")!.x).toBeGreaterThan(byId.get("spec")!.x);
    expect(byId.get("gate")!.x).toBeGreaterThan(byId.get("backend")!.x);

    const feedbackEdge = layout.edges.find((e) => e.edge.id === "e5");
    expect(feedbackEdge?.isFeedback).toBe(true);
    expect(feedbackEdge?.path).toMatch(/^M /);
  });

  it("summarizes workflow stats, wait conditions, edge conditions, and return contracts", () => {
    const graph = sampleGraph();
    const stats = computeWorkflowStats(graph);
    expect(stats).toEqual({
      total: 4,
      completed: 2,
      running: 1,
      waitingFeedback: 1,
      failed: 0,
      skipped: 0,
      feedbackCount: 1,
      invalidContracts: 0,
    });
    expect(waitConditionLabel({ type: "quorum", count: 2 })).toBe("QUORUM 2");
    expect(waitConditionLabel({ type: "allSettled" })).toBe("ALL SETTLED");
    expect(edgeConditionLabel({ type: "fieldEquals", field: "status", value: "ok" })).toBe("status=ok");
    expect(contractSummaryLabel(graph.nodes[0]?.returnContract)).toBe("JSON · 2f · ≤2000c · strict");
  });
});
