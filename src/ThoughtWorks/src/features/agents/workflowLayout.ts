/**
 * Pure topological DAG layout, edge path geometry, and human-readable formatters
 * for ThoughtWorker's execution dataflow graph visualizer.
 */
import type {
  AgentReturnContract,
  EdgeCondition,
  WaitCondition,
  WorkflowEdge,
  WorkflowGraph,
  WorkflowNode,
} from "@/bindings";

export const NODE_WIDTH = 228;
export const NODE_HEIGHT = 112;
export const COL_GAP = 86;
export const ROW_GAP = 34;
export const PAD_X = 32;
export const PAD_Y = 36;

export interface PositionedNode {
  node: WorkflowNode;
  rank: number;
  row: number;
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface PositionedEdge {
  edge: WorkflowEdge;
  path: string;
  labelX: number;
  labelY: number;
  isFeedback: boolean;
}

export interface WorkflowGraphLayout {
  nodes: PositionedNode[];
  edges: PositionedEdge[];
  width: number;
  height: number;
}

export interface WorkflowStats {
  total: number;
  completed: number;
  running: number;
  waitingFeedback: number;
  failed: number;
  skipped: number;
  feedbackCount: number;
  invalidContracts: number;
}

export function computeWorkflowStats(graph: WorkflowGraph): WorkflowStats {
  let completed = 0;
  let running = 0;
  let waitingFeedback = 0;
  let failed = 0;
  let skipped = 0;
  let feedbackCount = 0;
  let invalidContracts = 0;

  for (const node of graph.nodes) {
    feedbackCount += (node.feedback ?? []).length;
    if (node.returnValidation && !node.returnValidation.valid) {
      invalidContracts += 1;
    }
    switch (node.status) {
      case "completed":
        completed += 1;
        break;
      case "running":
        running += 1;
        break;
      case "waitingFeedback":
        waitingFeedback += 1;
        break;
      case "failed":
        failed += 1;
        break;
      case "skipped":
      case "cancelled":
        skipped += 1;
        break;
      default:
        break;
    }
  }

  return {
    total: graph.nodes.length,
    completed,
    running,
    waitingFeedback,
    failed,
    skipped,
    feedbackCount,
    invalidContracts,
  };
}

/**
 * Deterministic left-to-right layered topological layout (longest-path rank assignment
 * on forward edges, vertically centered columns, smooth cubic Bezier connectors, and
 * elevated loopback curves for feedback/rework edges).
 */
export function layoutWorkflowGraph(graph: WorkflowGraph): WorkflowGraphLayout {
  if (graph.nodes.length === 0) {
    return { nodes: [], edges: [], width: 400, height: 200 };
  }

  const nodeIds = new Set(graph.nodes.map((n) => n.id));
  const forwardEdges = graph.edges.filter((e) => !e.isFeedbackEdge && nodeIds.has(e.from) && nodeIds.has(e.to));

  const indegree = new Map<string, number>();
  const outgoing = new Map<string, string[]>();
  const rank = new Map<string, number>();

  for (const n of graph.nodes) {
    indegree.set(n.id, 0);
    outgoing.set(n.id, []);
    rank.set(n.id, 0);
  }
  for (const e of forwardEdges) {
    indegree.set(e.to, (indegree.get(e.to) ?? 0) + 1);
    outgoing.get(e.from)?.push(e.to);
  }

  const queue: string[] = [];
  for (const n of graph.nodes) {
    if ((indegree.get(n.id) ?? 0) === 0) queue.push(n.id);
  }
  let visited = 0;
  while (queue.length > 0) {
    const id = queue.shift()!;
    visited += 1;
    const curRank = rank.get(id) ?? 0;
    for (const next of outgoing.get(id) ?? []) {
      rank.set(next, Math.max(rank.get(next) ?? 0, curRank + 1));
      const deg = (indegree.get(next) ?? 1) - 1;
      indegree.set(next, deg);
      if (deg === 0) queue.push(next);
    }
  }
  // Fallback if an unexpected cycle ever exists in persisted data: keep deterministic rank order.
  if (visited < graph.nodes.length) {
    graph.nodes.forEach((n, idx) => {
      if ((indegree.get(n.id) ?? 0) > 0) rank.set(n.id, idx);
    });
  }

  const columns = new Map<number, WorkflowNode[]>();
  let maxRank = 0;
  for (const n of graph.nodes) {
    const r = rank.get(n.id) ?? 0;
    maxRank = Math.max(maxRank, r);
    const list = columns.get(r) ?? [];
    list.push(n);
    columns.set(r, list);
  }

  const maxRows = Math.max(1, ...[...columns.values()].map((c) => c.length));
  const hasFeedbackEdges = graph.edges.some((e) => e.isFeedbackEdge);
  const topPad = hasFeedbackEdges ? PAD_Y + 26 : PAD_Y;
  const contentHeight = maxRows * NODE_HEIGHT + (maxRows - 1) * ROW_GAP;

  const posById = new Map<string, PositionedNode>();
  const positionedNodes: PositionedNode[] = [];

  for (let col = 0; col <= maxRank; col++) {
    const colNodes = columns.get(col) ?? [];
    const colHeight = colNodes.length * NODE_HEIGHT + Math.max(0, colNodes.length - 1) * ROW_GAP;
    const yOffset = topPad + (contentHeight - colHeight) / 2;
    colNodes.forEach((node, row) => {
      const x = PAD_X + col * (NODE_WIDTH + COL_GAP);
      const y = yOffset + row * (NODE_HEIGHT + ROW_GAP);
      const item: PositionedNode = {
        node,
        rank: col,
        row,
        x,
        y,
        width: NODE_WIDTH,
        height: NODE_HEIGHT,
      };
      posById.set(node.id, item);
      positionedNodes.push(item);
    });
  }

  const positionedEdges: PositionedEdge[] = [];
  let feedbackIdx = 0;
  for (const edge of graph.edges) {
    const src = posById.get(edge.from);
    const dst = posById.get(edge.to);
    if (!src || !dst) continue;

    if (edge.isFeedbackEdge || dst.x <= src.x) {
      const archOffset = 34 + feedbackIdx * 18;
      feedbackIdx += 1;
      const sx = src.x + src.width * 0.5;
      const sy = src.y;
      const tx = dst.x + dst.width * 0.5;
      const ty = dst.y;
      const topY = Math.min(sy, ty) - archOffset;
      const path = `M ${sx} ${sy} C ${sx} ${topY}, ${tx} ${topY}, ${tx} ${ty}`;
      positionedEdges.push({
        edge,
        path,
        labelX: (sx + tx) / 2,
        labelY: topY + 6,
        isFeedback: true,
      });
    } else {
      const sx = src.x + src.width;
      const sy = src.y + src.height / 2;
      const tx = dst.x;
      const ty = dst.y + dst.height / 2;
      const dx = Math.max(40, (tx - sx) * 0.5);
      const path = `M ${sx} ${sy} C ${sx + dx} ${sy}, ${tx - dx} ${ty}, ${tx} ${ty}`;
      positionedEdges.push({
        edge,
        path,
        labelX: (sx + tx) / 2,
        labelY: (sy + ty) / 2 - 8,
        isFeedback: false,
      });
    }
  }

  const width = PAD_X * 2 + (maxRank + 1) * NODE_WIDTH + maxRank * COL_GAP;
  const height = topPad + contentHeight + PAD_Y;
  return { nodes: positionedNodes, edges: positionedEdges, width, height };
}

export function waitConditionLabel(wait: WaitCondition | null | undefined): string {
  if (!wait) return "ALL";
  switch (wait.type) {
    case "all":
      return "ALL";
    case "any":
      return "ANY";
    case "quorum":
      return `QUORUM ${wait.count}`;
    case "allSettled":
      return "ALL SETTLED";
    case "feedbackApproved":
      return "APPROVAL";
  }
}

export function edgeConditionLabel(cond: EdgeCondition | null | undefined): string | null {
  if (!cond) return null;
  switch (cond.type) {
    case "onSuccess":
      return null;
    case "onFailure":
      return "on failure";
    case "always":
      return "always";
    case "onFeedbackApproved":
      return "approved";
    case "onFeedbackRejected":
      return "rework";
    case "fieldEquals":
      return `${cond.field}=${cond.value}`;
  }
}

export function contractSummaryLabel(contract: AgentReturnContract | null | undefined): string | null {
  if (!contract) return null;
  const parts: string[] = [];
  if (contract.format === "json") parts.push("JSON");
  else if (contract.format === "markdownSections") parts.push("Markdown");
  else if (contract.format === "summaryOnly") parts.push("Summary");
  const fields = contract.requiredFields ?? [];
  if (fields.length > 0) {
    parts.push(`${fields.length}f`);
  }
  if (contract.maxChars && contract.maxChars > 0) {
    parts.push(`≤${contract.maxChars}c`);
  }
  if (contract.strict) {
    parts.push("strict");
  }
  return parts.length > 0 ? parts.join(" · ") : null;
}

export function formatNodeDuration(startedMs: number | null | undefined, endedMs: number | null | undefined, nowMs: number): string | null {
  if (!startedMs) return null;
  const end = endedMs ?? nowMs;
  const secs = Math.max(0, Math.round((end - startedMs) / 1000));
  if (secs < 60) return `${secs}s`;
  const mins = Math.floor(secs / 60);
  const rem = secs % 60;
  return `${mins}m ${rem}s`;
}
