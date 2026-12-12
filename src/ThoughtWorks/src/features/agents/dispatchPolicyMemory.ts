/** Remembers each swarm coordinator's last dispatchable-agents policy across tasks and restarts. */
import type { ThoughtDispatchPolicy } from "@/bindings";
import { persistentState } from "@/platform/persistentState";

export const DISPATCH_POLICY_MEMORY_KEY = "thoughtworks.agents.dispatchPolicy.v1";

type PolicyMap = Record<string, ThoughtDispatchPolicy>;

function readAll(): PolicyMap {
  try {
    const raw = persistentState.getItem(DISPATCH_POLICY_MEMORY_KEY);
    if (!raw) return {};
    const parsed = JSON.parse(raw) as unknown;
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return {};
    const out: PolicyMap = {};
    for (const [id, value] of Object.entries(parsed as Record<string, unknown>)) {
      if (value && typeof value === "object" && Array.isArray((value as ThoughtDispatchPolicy).agents)) {
        out[id] = value as ThoughtDispatchPolicy;
      }
    }
    return out;
  } catch {
    return {};
  }
}

export function isDispatchPolicyEmpty(policy: ThoughtDispatchPolicy | null | undefined): boolean {
  if (!policy) return true;
  const c = policy.defaultReturnContract;
  const emptyContract =
    !c ||
    ((c.format ?? "freeform") === "freeform" &&
      (c.requiredFields ?? []).length === 0 &&
      !c.schema?.trim() &&
      !(c.maxChars && c.maxChars > 0) &&
      !c.instructions?.trim() &&
      !c.strict);
  return (policy.agents ?? []).length === 0 && emptyContract && !policy.requirePlanApproval;
}

/** The policy `coordinatorId` last used, or `null` when it never customised one. */
export function loadRememberedDispatchPolicy(coordinatorId: string): ThoughtDispatchPolicy | null {
  if (!coordinatorId) return null;
  return readAll()[coordinatorId] ?? null;
}

/** Stores `policy` for `coordinatorId`; an empty policy forgets it so the default (all installed) applies. */
export function rememberDispatchPolicy(coordinatorId: string, policy: ThoughtDispatchPolicy): void {
  if (!coordinatorId) return;
  const all = readAll();
  if (isDispatchPolicyEmpty(policy)) {
    if (!(coordinatorId in all)) return;
    delete all[coordinatorId];
  } else {
    all[coordinatorId] = policy;
  }
  try {
    if (Object.keys(all).length === 0) persistentState.removeItem(DISPATCH_POLICY_MEMORY_KEY);
    else persistentState.setItem(DISPATCH_POLICY_MEMORY_KEY, JSON.stringify(all));
  } catch {
    /* ignore storage failures */
  }
}
