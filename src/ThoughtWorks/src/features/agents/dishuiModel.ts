/** ACP conversation data → the shapes of the dishui AI components (pure, no React). */
import type { AgentPermissionOption, AgentStatus, AgentToolStatus } from "@/bindings";
import type { AgentRunStatus, AgentStatus as AiStatus, ThinkingStep } from "dishui/ai";

/** Tool call status: the ACP and dishui vocabularies share their names. */
export const toolStatus = (s: AgentToolStatus): AiStatus => s;

/** Plan entry status (`pending`, `in_progress`, `completed`). */
export function planStatus(s: string): AiStatus {
  if (s === "completed") return "completed";
  if (s === "in_progress") return "running";
  return "pending";
}

/**
 * A thought as reasoning steps, one per paragraph; while the agent still writes it
 * (`live`) the last paragraph is the running step the collapsed header shows.
 */
export function thoughtSteps(text: string, live: boolean): ThinkingStep[] {
  const paragraphs = text
    .split(/\n\s*\n/)
    .map((p) => p.trim())
    .filter(Boolean);
  return paragraphs.map((p, i) => ({
    id: String(i),
    kind: "reasoning",
    title: p,
    status: live && i === paragraphs.length - 1 ? "running" : "completed",
  }));
}

export interface PermissionChoices {
  /** Options picked in the card and sent with Approve (every allowing option, then rejecting ones). */
  choices: AgentPermissionOption[];
  /** The one-click Reject: `reject_once`, else any rejecting option; `null` cancels the request. */
  reject: AgentPermissionOption | null;
  /** Preselected: allow once, else the first choice. */
  initial: string | undefined;
}

const isReject = (o: AgentPermissionOption) => o.kind.startsWith("reject");

export function permissionChoices(options: AgentPermissionOption[]): PermissionChoices {
  const reject = options.find((o) => o.kind === "reject_once") ?? options.find(isReject) ?? null;
  // Reject is its own button; other rejecting options (reject always) stay pickable.
  const choices = [...options.filter((o) => !isReject(o)), ...options.filter((o) => isReject(o) && o !== reject)];
  const initial = (choices.find((o) => o.kind === "allow_once") ?? choices[0])?.id;
  return { choices, reject, initial };
}

/** What an ACP option kind does, under its agent-given name. */
export function permissionHint(kind: string): string | undefined {
  switch (kind) {
    case "allow_once":
      return "Only this time";
    case "allow_always":
      return "Don't ask again for this";
    case "reject_always":
      return "Always refuse this";
    default:
      return undefined;
  }
}

/** A task on an `AgentRunCard`. */
export function runStatus(s: AgentStatus): AgentRunStatus {
  switch (s) {
    case "starting":
      return "queued";
    case "running":
      return "running";
    case "needsInput":
      return "waiting";
    case "failed":
    case "limited":
      return "failed";
    case "ready":
    case "archived":
      return "done";
  }
}
