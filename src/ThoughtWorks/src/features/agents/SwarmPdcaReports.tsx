import { presentableDiff } from "@codemirror/merge";
import { Checkbox, Icon } from "dishui/host";
import { useMemo, useState, type ReactNode } from "react";
import type { AgentSwarm, SwarmPdcaRound, SwarmPdcaState } from "@/bindings";
import { formatMessage, useTx } from "@/platform/i18n";
import { formatDuration } from "./conversation";
import styles from "./SwarmPdcaReports.module.css";

const HOUR = 3_600_000;
const formatCount = (n: number) => n.toLocaleString();

function Metric({
  label,
  value,
  max,
  format = formatCount,
}: {
  label: string;
  value: number | null;
  max?: number | null;
  format?: (value: number) => string;
}) {
  return (
    <div>
      <div className={styles.metric}>
        <span>{label}</span>
        <strong>
          {value == null ? "—" : format(value)}
          {max != null && ` / ${format(max)}`}
        </strong>
      </div>
      {max != null && value != null && <progress aria-label={label} value={value} max={max} />}
    </div>
  );
}

export function SwarmPdcaReports({ pdca, state }: Pick<AgentSwarm, "pdca" | "state">) {
  const tx = useTx();
  if (!pdca) return null;
  const { config, rounds, phase, exitReason } = pdca;
  const phases = {
    plan: tx("P · Plan"),
    do: tx("D · Execution"),
    check: tx("C · Verification"),
    act: tx("A · Improvements"),
    finished: tx("Completed"),
  };
  const outcomes = {
    maxRounds: tx("Round limit reached"),
    maxTokens: tx("Token limit reached"),
    maxHours: tx("Time limit reached"),
    completed: tx("Completed"),
  };
  const status = exitReason
    ? outcomes[exitReason]
    : !config.enabled
      ? tx("Disabled")
      : state === "stopped"
        ? tx("Stopped")
        : phases[phase];
  return (
    <section className={styles.reports} aria-label={tx("PDCA reports")}>
      <header className={styles.heading}>
        <h3>{tx("PDCA reports")}</h3>
        <span className={styles.badge} role="status">
          {status}
        </span>
      </header>
      <div className={styles.metrics}>
        <Metric label={tx("Rounds")} value={pdca.round} max={config.maxRounds} />
        <Metric label={tx("Tokens")} value={pdca.tokens} max={config.maxTokens} />
        <Metric
          label={tx("Wall time")}
          value={pdca.elapsedMs}
          max={config.maxHours == null ? null : config.maxHours * HOUR}
          format={formatDuration}
        />
      </div>
      {pdca.tokensIncomplete && (
        <div className={styles.warning}>
          {tx("Incomplete token count")}
          {config.enabled &&
            phase !== "finished" &&
            config.maxTokens != null &&
            config.maxHours == null &&
            config.maxRounds == null &&
            ` · ${tx("Missing usage can delay the token limit. Set a round or time limit as a fallback.")}`}
        </div>
      )}
      {!rounds.length && <p>{tx("No round reports yet.")}</p>}
      {rounds
        .map((report, index) => {
          const interrupted = report.exitReason && !report.decision;
          // In a partial round the first missing submission identifies the interrupted phase.
          const missing = !report.plan ? "plan" : !report.execution ? "do" : !report.verification ? "check" : "act";
          const outcome = interrupted
            ? formatMessage(tx("Interrupted during {phase}"), { phase: phases[missing] })
            : report.exitReason
              ? outcomes[report.exitReason]
              : report.decision === "continue"
                ? tx("Coordinator requested another round")
                : phases[phase];
          return (
            <RoundReport
              key={report.round}
              report={report}
              previous={rounds[index - 1]}
              outcome={outcome}
              phases={phases}
            />
          );
        })
        .reverse()}
    </section>
  );
}

function RoundReport({
  report,
  previous,
  outcome,
  phases,
}: {
  report: SwarmPdcaRound;
  previous?: SwarmPdcaRound;
  outcome: string;
  phases: Record<SwarmPdcaState["phase"], string>;
}) {
  const tx = useTx();
  const [open, setOpen] = useState(false);
  const [compare, setCompare] = useState(false);
  const roundLabel = (round: number) => formatMessage(tx("Round {round}"), { round });
  const { round, tokens, tokensIncomplete, decision, memoryId, memoryError } = report;
  const stage = (label: string, field: "plan" | "execution" | "verification" | "improvement") => (
    <div>
      <h4>{label}</h4>
      {compare && previous && (field === "plan" || field === "improvement") ? (
        <Comparison previous={previous} report={report} field={field} />
      ) : (
        <Evidence text={report[field]} />
      )}
    </div>
  );
  return (
    <div className={styles.round}>
      <button type="button" className={styles.summary} aria-expanded={open} onClick={() => setOpen(!open)}>
        <strong>
          <Icon name={open ? "chevron-down" : "chevron-right"} size={12} />
          {roundLabel(round)}
        </strong>
        <span>{outcome}</span>
        {memoryError && <span className={styles.warning}>{tx("Project memory write failed")}</span>}
        <span className={styles.usage}>
          {report.elapsedMs == null ? "—" : formatDuration(report.elapsedMs)} · {tx("Tokens")} {tokens.toLocaleString()}
          {tokensIncomplete && ` · ${tx("Incomplete token count")}`}
        </span>
      </button>
      {open && (
        <div className={styles.detail}>
          <div className={styles.meta}>
            <span>
              {report.startedMs == null ? "—" : new Date(report.startedMs).toLocaleString()}
              {report.endedMs != null && ` – ${new Date(report.endedMs).toLocaleString()}`}
            </span>
            {previous && (
              <Checkbox
                checked={compare}
                onChange={setCompare}
                label={formatMessage(tx("Compare with round {round}"), { round: previous.round })}
              />
            )}
          </div>
          {previous?.feedback && (
            <div>
              <h4>{formatMessage(tx("Feedback from round {round}"), { round: previous.round })}</h4>
              <Evidence text={previous.feedback} />
            </div>
          )}
          {stage(phases.plan, "plan")}
          {stage(phases.do, "execution")}
          {stage(phases.check, "verification")}
          {stage(phases.act, "improvement")}
          {decision && (
            <>
              <div>
                <h4>{tx("Conclusion")}</h4>
                <Evidence text={report.conclusion} />
                <strong>
                  {decision === "finish"
                    ? tx("Coordinator chose to finish")
                    : tx("Coordinator requested another round")}
                </strong>
              </div>
              {report.feedback && (
                <div>
                  <h4>{tx("Replanning feedback")}</h4>
                  <Evidence text={report.feedback} />
                </div>
              )}
              {memoryId ? (
                <div>
                  {tx("Saved to project memory")} · <code>{memoryId}</code>
                </div>
              ) : (
                <div className={memoryError ? styles.warning : styles.meta}>
                  {memoryError ? <Evidence text={memoryError} /> : tx("Project memory unconfirmed")}
                  {memoryError && (
                    <div>
                      {tx("Ask the coordinator to retry")} ·{" "}
                      <code>{`swarm({"action":"pdca","round":${round},"retryMemory":true})`}</code>
                    </div>
                  )}
                </div>
              )}
            </>
          )}
        </div>
      )}
    </div>
  );
}

function Evidence({ text }: { text: string }) {
  const tx = useTx();
  return text ? <div className={styles.text}>{text}</div> : <span className={styles.meta}>{tx("Not submitted")}</span>;
}

function Comparison({
  previous,
  report,
  field,
}: {
  previous: SwarmPdcaRound;
  report: SwarmPdcaRound;
  field: "plan" | "improvement";
}) {
  const tx = useTx();
  const before = previous[field];
  const after = report[field];
  // Never interpret an outstanding stage as the deletion of the previous submission.
  const changes = useMemo(
    () => (before && after ? presentableDiff(before, after, { timeout: 30 }) : []),
    [before, after],
  );
  if (before && before === after)
    return (
      <>
        <small>{tx("No changes")}</small>
        <Evidence text={before} />
      </>
    );
  function column(side: "A" | "B", row: SwarmPdcaRound) {
    const content = row[field];
    const Mark = side === "A" ? "del" : "ins";
    const parts: ReactNode[] = [];
    let cursor = 0;
    for (const change of changes) {
      const from = change[`from${side}`];
      const to = change[`to${side}`];
      if (from === to) continue;
      parts.push(content.slice(cursor, from), <Mark key={from}>{content.slice(from, to)}</Mark>);
      cursor = to;
    }
    return (
      <div>
        <small>{formatMessage(tx("Round {round}"), { round: row.round })}</small>
        {changes.length ? (
          <div className={styles.text}>
            {parts}
            {content.slice(cursor)}
          </div>
        ) : (
          <Evidence text={content} />
        )}
      </div>
    );
  }
  return (
    <div className={styles.compare}>
      {column("A", previous)}
      {column("B", report)}
    </div>
  );
}
