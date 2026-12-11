/** The label of the row under a conversation while the agent works: what the turn's latest output says it is doing. */
import type { AgentEntry } from "@/bindings";
import { subagentWorking } from "./model";

/** What the agent can be doing, as the status tells it; `working` covers the rest. */
export type Activity =
  | "working"
  | "thinking"
  | "writing"
  | "reading"
  | "editing"
  | "deleting"
  | "moving"
  | "searching"
  | "running"
  | "fetching"
  | "subagent";

/** The status of each activity. */
export const ACTIVITY_STATUS: Record<Activity, string> = {
  working: "Working…",
  thinking: "Thinking…",
  writing: "Writing…",
  reading: "Reading…",
  editing: "Editing…",
  deleting: "Deleting…",
  moving: "Moving files…",
  searching: "Searching…",
  running: "Running a command…",
  fetching: "Fetching…",
  subagent: "Running a subagent…",
};

const TOOL_ACTIVITY: Record<string, Activity> = {
  read: "reading",
  edit: "editing",
  delete: "deleting",
  move: "moving",
  search: "searching",
  execute: "running",
  fetch: "fetching",
  think: "thinking",
};

/** Silence threshold (ms) before flagging a remote model stream as potentially stalled. */
export const REMOTE_STALL_MS = 45_000;
/** Elapsed threshold (ms) before surfacing the specific active tool or subagent name. */
export const LONG_TOOL_MS = 10_000;
/** Wall-clock sanity bound (24h) so synthetic unit-test timestamps (e.g. `0` or `1000`) never trigger false stalls. */
const MAX_RECENT_AGE_MS = 24 * 60 * 60 * 1000;

export type WorkingDiagnosis =
  | { kind: "normal"; activity: Activity }
  | { kind: "tool_running"; activity: Activity; toolName: string; elapsedMs: number }
  | { kind: "subagent_running"; title: string; elapsedMs: number }
  | { kind: "remote_stalled"; activity: Activity; silentMs: number };

/** What the turn's latest entry says the agent is doing; null before it reports anything. */
export function activityOf(turn: readonly AgentEntry[]): Activity | null {
  const last = turn.at(-1);
  if (!last) return null;
  switch (last.type) {
    case "thought":
      return "thinking";
    case "agent":
      return "writing";
    case "tool":
      return last.status === "pending" || last.status === "running"
        ? (TOOL_ACTIVITY[last.kind] ?? "working")
        : "working";
    case "subagent":
      return subagentWorking(last.status) ? "subagent" : "working";
    default:
      return "working";
  }
}

/** Lightweight fingerprint of the turn's streaming state; changes whenever new output arrives. */
export function activitySignature(turn: readonly AgentEntry[]): string {
  const last = turn.at(-1);
  if (!last) return "0";
  switch (last.type) {
    case "thought":
    case "agent":
      return `${turn.length}:${last.type}:${last.text.length}`;
    case "tool":
      return `${turn.length}:tool:${last.id}:${last.status}:${last.output?.length ?? 0}:${last.diffs.length}`;
    case "subagent":
      return `${turn.length}:subagent:${last.id}:${last.status}:${last.tools}:${last.activity ?? ""}:${last.reply?.length ?? 0}`;
    default:
      return `${turn.length}:${last.type}`;
  }
}

/** Returns the most recent plausible wall-clock timestamp in `turn` (or `fallbackMs`), ignoring synthetic epoch fixtures. */
export function latestTurnTimestamp(
  turn: readonly AgentEntry[],
  fallbackMs: number | null | undefined,
  now: number,
): number | null {
  let latest: number | null = null;
  const consider = (ts: number | null | undefined) => {
    if (ts == null || !Number.isFinite(ts) || ts <= 0) return;
    if (ts > now + 60_000 || now - ts > MAX_RECENT_AGE_MS) return;
    if (latest == null || ts > latest) latest = ts;
  };
  consider(fallbackMs);
  for (let i = turn.length - 1; i >= 0; i--) {
    const e = turn[i]!;
    if (e.type === "tool") {
      consider(e.endedMs);
      consider(e.startedMs);
    } else if (e.type === "thought") {
      consider(e.startedMs);
    } else if (e.type === "subagent") {
      consider(e.endedMs);
      consider(e.startedMs);
    } else if (e.type === "user") {
      consider(e.doneMs);
      consider(e.sentMs);
    }
  }
  return latest;
}

function truncateLabel(raw: string, max = 48): string {
  const clean = raw.replace(/\s+/g, " ").trim();
  if (clean.length <= max) return clean;
  return `${clean.slice(0, max - 1)}…`;
}

/**
 * Classifies why a running turn is taking time:
 * - active local/MCP tool occupying time (`tool_running`)
 * - active subagent occupying time (`subagent_running`)
 * - waiting on remote model stream with prolonged silence (`remote_stalled`)
 * - normal active progress (`normal`)
 */
export function diagnoseWorkingState(
  turn: readonly AgentEntry[],
  lastActivityMs: number | null,
  now: number,
): WorkingDiagnosis {
  const activity = activityOf(turn) ?? "working";

  // 1. Check for any currently running/pending tool call in this turn.
  for (let i = turn.length - 1; i >= 0; i--) {
    const entry = turn[i]!;
    if (entry.type === "tool" && (entry.status === "pending" || entry.status === "running")) {
      const started =
        entry.startedMs != null && entry.startedMs > 0 && now - entry.startedMs <= MAX_RECENT_AGE_MS
          ? entry.startedMs
          : lastActivityMs;
      const elapsedMs = started != null ? Math.max(0, now - started) : 0;
      if (elapsedMs >= LONG_TOOL_MS) {
        return {
          kind: "tool_running",
          activity: TOOL_ACTIVITY[entry.kind] ?? "working",
          toolName: truncateLabel(entry.title || entry.kind || "tool"),
          elapsedMs,
        };
      }
      return { kind: "normal", activity: TOOL_ACTIVITY[entry.kind] ?? activity };
    }
  }

  // 2. Check for an active subagent in this turn.
  for (let i = turn.length - 1; i >= 0; i--) {
    const entry = turn[i]!;
    if (entry.type === "subagent" && subagentWorking(entry.status)) {
      const started =
        entry.startedMs != null && entry.startedMs > 0 && now - entry.startedMs <= MAX_RECENT_AGE_MS
          ? entry.startedMs
          : lastActivityMs;
      const elapsedMs = started != null ? Math.max(0, now - started) : 0;
      if (elapsedMs >= LONG_TOOL_MS) {
        return {
          kind: "subagent_running",
          title: truncateLabel(entry.title || entry.description || "subagent"),
          elapsedMs,
        };
      }
      return { kind: "normal", activity: "subagent" };
    }
  }

  // 3. No active local tool/subagent: we are waiting on the remote model stream.
  if (lastActivityMs != null) {
    const silentMs = Math.max(0, now - lastActivityMs);
    if (silentMs >= REMOTE_STALL_MS) {
      return { kind: "remote_stalled", activity, silentMs };
    }
  }

  return { kind: "normal", activity };
}

/** Extracts a short inline summary from a retry error string (e.g. `EOF`, `503 Service Unavailable`). */
export function compactRetryError(error: string | null | undefined): string | null {
  if (!error) return null;
  const trimmed = error.replace(/\s+/g, " ").trim();
  if (!trimmed) return null;
  const afterQuote = trimmed.lastIndexOf('": ');
  const core = afterQuote >= 0 ? trimmed.slice(afterQuote + 3).trim() : trimmed;
  return truncateLabel(core || trimmed, 60);
}
