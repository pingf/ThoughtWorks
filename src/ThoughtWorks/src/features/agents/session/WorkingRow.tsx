import { useEffect, useRef, useState } from "react";
import type { AgentEntry, AgentRetry, AgentTask } from "@/bindings";
import { useTx } from "@/platform/i18n";
import { LoadingState } from "dishui/ai";
import styles from "../Session.module.css";
import { retryParts } from "../composerModel";
import { formatDuration } from "../conversation";
import { isWaitingForNetwork, subagentWorking, type SubagentEntry } from "../model";
import { asksInCard } from "../permission";
import { commandProgram } from "../shellCommand";
import { toolRun } from "../timeline";
import {
  ACTIVITY_STATUS,
  REMOTE_STALL_MS,
  activitySignature,
  compactRetryError,
  diagnoseWorkingState,
  latestTurnTimestamp,
} from "../workingStatus";
import { useNow, type UserEntry } from "./shared";

/** The agent lost its API connection (or was refused) and retries on its own. */
function Retrying({ retry }: { retry: AgentRetry }) {
  const tx = useTx();
  const now = useNow(1000);
  const { attempt, wait } = retryParts(retry, now);
  const reason = compactRetryError(retry.error);
  const base =
    wait > 0
      ? tx`API request failed, retrying in ${wait}s (attempt ${attempt})`
      : tx`API request failed, retrying (attempt ${attempt})`;
  return (
    <span className={styles.retrying} title={retry.error ?? undefined}>
      {reason ? `${base} · ${reason}` : base}
    </span>
  );
}

export function Elapsed({ since }: { since: number }) {
  const now = useNow(1000);
  return <span className={styles.muted}>{formatDuration(now - since)}</span>;
}

/**
 * Tracks the last wall-clock timestamp when streaming output changed in `turn`.
 * Seeds from the turn's latest valid timestamp (so returning to an already-stalled tab shows
 * the true silent duration) and bumps to `Date.now()` whenever a new chunk or entry arrives.
 */
function useLastActivityMs(
  scopeKey: string,
  turn: readonly AgentEntry[],
  fallbackMs: number | null | undefined,
): number | null {
  const sig = activitySignature(turn);
  const prevRef = useRef<{ scopeKey: string; sig: string } | null>(null);
  const [lastActivityMs, setLastActivityMs] = useState<number | null>(() => {
    const now = Date.now();
    return latestTurnTimestamp(turn, fallbackMs, now) ?? now;
  });

  useEffect(() => {
    const prev = prevRef.current;
    const now = Date.now();
    if (!prev || prev.scopeKey !== scopeKey) {
      prevRef.current = { scopeKey, sig };
      setLastActivityMs(latestTurnTimestamp(turn, fallbackMs, now) ?? now);
      return;
    }
    if (prev.sig !== sig) {
      prevRef.current = { scopeKey, sig };
      setLastActivityMs(now);
    }
  }, [scopeKey, sig, turn, fallbackMs]);

  return lastActivityMs;
}

/**
 * The end of the conversation while the agent works on it: what it is doing (starting, working,
 * executing a specific tool, retrying the API, or stalled waiting on the remote model) and for how long.
 * Hidden while it waits for an approval, which says so itself.
 */
export function WorkingRow({
  task,
  entries,
  subagent,
}: {
  task: AgentTask;
  entries: AgentEntry[] | null;
  subagent: SubagentEntry | null;
}) {
  const tx = useTx();
  if (subagent) {
    if (!subagentWorking(subagent.status)) return null;
    const subTurn = entries ?? [];
    return (
      <LoadingState
        className={styles.working}
        size="sm"
        label={
          subagent.status === "needsInput" ? (
            tx("Waiting for your answer…")
          ) : (
            <WorkingLabel
              scopeKey={`sub:${task.id}:${subagent.id}`}
              turn={subTurn}
              fallbackMs={subagent.startedMs}
            />
          )
        }
        showElapsed={subagent.startedMs != null}
        startedAt={subagent.startedMs ?? undefined}
      />
    );
  }
  if (task.status !== "running" && task.status !== "starting") return null;
  if (entries?.some((e) => e.type === "permission" && !e.chosen && !asksInCard(e))) return null;
  const userAt = entries?.findLastIndex((e) => e.type === "user") ?? -1;
  const lastUser = userAt >= 0 ? (entries![userAt] as UserEntry) : undefined;
  const turn = entries?.slice(userAt + 1) ?? [];
  const scopeKey = `task:${task.id}:${userAt}:${task.status}`;
  return (
    <LoadingState
      className={styles.working}
      size="sm"
      label={
        isWaitingForNetwork(task) ? (
          <span className={styles.retrying}>{tx("Waiting for network connection…")}</span>
        ) : task.retry ? (
          <Retrying retry={task.retry} />
        ) : task.status === "starting" ? (
          <StartingLabel scopeKey={scopeKey} startedMs={lastUser?.sentMs ?? task.updatedMs} />
        ) : (
          <WorkingLabel scopeKey={scopeKey} turn={turn} fallbackMs={lastUser?.sentMs ?? task.updatedMs} />
        )
      }
      showElapsed={lastUser?.sentMs != null && !lastUser.doneMs}
      startedAt={lastUser?.sentMs ?? undefined}
    />
  );
}

function StartingLabel({ scopeKey, startedMs }: { scopeKey: string; startedMs: number | null | undefined }) {
  const tx = useTx();
  const now = useNow(1000);
  const since = useLastActivityMs(scopeKey, [], startedMs);
  const silentMs = since != null ? Math.max(0, now - since) : 0;
  if (silentMs >= REMOTE_STALL_MS) {
    const silent = formatDuration(silentMs);
    return (
      <span className={styles.stalled}>
        {tx`Starting the agent… · No response for ${silent} (click Stop to interrupt)`}
      </span>
    );
  }
  return tx("Starting the agent…");
}

/** What the agent is doing, distinguishing active local tools from remote model silence. */
function WorkingLabel({
  scopeKey,
  turn,
  fallbackMs,
}: {
  scopeKey: string;
  turn: AgentEntry[];
  fallbackMs: number | null | undefined;
}) {
  const tx = useTx();
  const now = useNow(1000);
  const lastActivityMs = useLastActivityMs(scopeKey, turn, fallbackMs);
  const diag = diagnoseWorkingState(turn, lastActivityMs, now);
  switch (diag.kind) {
    case "tool_running": {
      const elapsed = formatDuration(diag.elapsedMs);
      return (
        <span className={styles.toolBusy}>
          {tx`Running tool "${diag.toolName}" (${elapsed})…`}
        </span>
      );
    }
    case "subagent_running": {
      const elapsed = formatDuration(diag.elapsedMs);
      return (
        <span className={styles.toolBusy}>
          {tx`Running subagent "${diag.title}" (${elapsed})…`}
        </span>
      );
    }
    case "remote_stalled": {
      const stage = tx(ACTIVITY_STATUS[diag.activity]);
      const silent = formatDuration(diag.silentMs);
      return (
        <span className={styles.stalled}>
          {tx`${stage} · No response from remote model for ${silent} (stream may be stalled — click Stop to retry)`}
        </span>
      );
    }
    case "normal": {
      const entry = turn.at(-1);
      if (diag.activity === "running" && entry?.type === "tool") {
        const command = entry.command || toolRun(entry).command;
        const program = command && commandProgram(command);
        if (program) return tx("Running {program}…").replace("{program}", program);
      }
      return tx(ACTIVITY_STATUS[diag.activity]);
    }
  }
}
