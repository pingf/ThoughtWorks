import { persistentState } from "@/platform/persistentState";

export type AgentGroup = "working" | "idle";

export interface AgentGroupOrder {
  working: string[];
  idle: string[];
}

export const AGENT_GROUP_ORDER_KEY = "thoughtworks.agentGroupOrder.v1";

export function loadAgentGroupOrder(): AgentGroupOrder {
  try {
    const raw = persistentState.getItem(AGENT_GROUP_ORDER_KEY);
    if (!raw) return { working: [], idle: [] };
    const parsed = JSON.parse(raw) as unknown;
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return { working: [], idle: [] };
    const rec = parsed as Record<string, unknown>;
    const toIds = (v: unknown) => (Array.isArray(v) ? v.filter((x): x is string => typeof x === "string" && !!x) : []);
    return { working: toIds(rec.working), idle: toIds(rec.idle) };
  } catch {
    return { working: [], idle: [] };
  }
}

export function saveAgentGroupOrder(order: AgentGroupOrder): void {
  try {
    persistentState.setItem(AGENT_GROUP_ORDER_KEY, JSON.stringify(order));
  } catch {
    /* ignore storage failures */
  }
}

export function reorderWithinGroup(
  ids: readonly string[],
  draggedId: string,
  targetId: string,
  position: "before" | "after",
): string[] {
  if (draggedId === targetId || !ids.includes(draggedId) || !ids.includes(targetId)) {
    return [...ids];
  }
  const rest = ids.filter((id) => id !== draggedId);
  const targetIdx = rest.indexOf(targetId);
  if (targetIdx === -1) return [...ids];
  const insertAt = position === "before" ? targetIdx : targetIdx + 1;
  rest.splice(insertAt, 0, draggedId);
  return rest;
}

/**
 * Promotes `agentId` to the very front of both `working` and `idle` group orders so that
 * triggering an agent immediately places it at the top of `Working` and keeps it at the
 * top of `Idle` once execution finishes.
 */
export function promoteAgentToFront(order: AgentGroupOrder, agentId: string): AgentGroupOrder {
  if (!agentId) return order;
  const nextWorking = [agentId, ...order.working.filter((id) => id !== agentId)];
  const nextIdle = [agentId, ...order.idle.filter((id) => id !== agentId)];
  if (
    order.working[0] === agentId &&
    order.idle[0] === agentId &&
    nextWorking.length === order.working.length &&
    nextIdle.length === order.idle.length
  ) {
    return order;
  }
  return { working: nextWorking, idle: nextIdle };
}

/** Persists promotion of `agentId` to the front of both groups (for runs triggered while MultiAgentView is unmounted). */
export function promoteAgentInSavedOrder(agentId: string): void {
  if (!agentId) return;
  const current = loadAgentGroupOrder();
  const next = promoteAgentToFront(current, agentId);
  if (next !== current) saveAgentGroupOrder(next);
}
