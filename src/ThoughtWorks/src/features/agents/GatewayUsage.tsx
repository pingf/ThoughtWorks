import { useCallback, useState } from "react";
import type { GatewayConfig, UsageQuery } from "@/bindings";
import { formatMessage, useTx } from "@/platform/i18n";
import { Badge, Button, Input, Select } from "dishui/host";
import { money, type GatewayBackend } from "./gateway";
import { GatewayError, GatewayLoading } from "./GatewayCommon";
import { useGatewayResource } from "./gatewayState";
import styles from "./Gateway.module.css";

const PAGE_SIZE = 25;
const count = (value: number | null) => (value == null ? "Unknown" : value.toLocaleString());

export function GatewayUsage({ config, backend }: { config: Required<GatewayConfig>; backend: GatewayBackend }) {
  const tx = useTx();
  const [since, setSince] = useState("");
  const [until, setUntil] = useState("");
  const [providerId, setProviderId] = useState("");
  const [agentId, setAgentId] = useState("");
  const [limit, setLimit] = useState("100");
  const [query, setQuery] = useState<UsageQuery>({ limit: 100 });
  const [validation, setValidation] = useState<string | null>(null);
  const [page, setPage] = useState(0);
  const usage = useGatewayResource(
    useCallback(async () => ({ query, report: await backend.usage(query) }), [backend, query]),
  );
  const report = usage.data?.report;
  const applied = usage.data?.query;
  const filtered = applied?.sinceMs != null || applied?.untilMs != null || !!(applied?.providerId || applied?.agentId);
  const pages = Math.max(1, Math.ceil((report?.records.length ?? 0) / PAGE_SIZE));
  const currentPage = Math.min(page, pages - 1);
  const records = report?.records.slice(currentPage * PAGE_SIZE, (currentPage + 1) * PAGE_SIZE) ?? [];
  const knownProviders = config.providers.map((p) => ({ value: p.id, label: p.name }));
  const missingProviders = [...new Set([providerId, ...(report?.records.map((r) => r.providerId) ?? [])])].filter(
    (id) => id && !config.providers.some((p) => p.id === id),
  );
  const apply = () => {
    const sinceMs = since ? new Date(since).getTime() : null;
    const untilMs = until ? new Date(until).getTime() : null;
    if ((sinceMs !== null && !Number.isFinite(sinceMs)) || (untilMs !== null && !Number.isFinite(untilMs))) {
      setValidation("Enter valid local dates and times.");
      return;
    }
    if (sinceMs !== null && untilMs !== null && sinceMs > untilMs) {
      setValidation("Since must be before or equal to Until.");
      return;
    }
    setValidation(null);
    setPage(0);
    setQuery({
      sinceMs,
      untilMs,
      providerId: providerId || null,
      agentId: agentId.trim() || null,
      limit: Number(limit),
    });
  };
  const reset = () => {
    setSince("");
    setUntil("");
    setProviderId("");
    setAgentId("");
    setLimit("100");
    setValidation(null);
    setPage(0);
    setQuery({ limit: 100 });
  };
  return (
    <div className={styles.section}>
      <div className={styles.sectionHeading}>
        <div>
          <h3>Usage</h3>
          <p className={styles.hint}>
            Totals cover all matching requests; the record limit applies to the latest attempts. Prices and costs are in
            USD.
          </p>
        </div>
        <Button
          variant="secondary"
          size="small"
          disabled={usage.loading}
          onClick={() => void usage.reload().catch(() => {})}
        >
          Refresh usage
        </Button>
      </div>
      <form
        className={styles.filters}
        onSubmit={(e) => {
          e.preventDefault();
          apply();
        }}
      >
        <label className={styles.field}>
          Since (local time)
          <Input aria-label="Since" type="datetime-local" value={since} onChange={(e) => setSince(e.target.value)} />
        </label>
        <label className={styles.field}>
          Until (local time)
          <Input aria-label="Until" type="datetime-local" value={until} onChange={(e) => setUntil(e.target.value)} />
        </label>
        <div className={styles.field}>
          <span>Provider</span>
          <Select
            aria-label="Usage provider"
            value={providerId}
            onChange={setProviderId}
            options={[
              { value: "", label: "All providers" },
              ...knownProviders,
              ...missingProviders.map((id) => ({
                value: id,
                label: formatMessage(tx("{id} (not configured)"), { id }),
              })),
            ]}
          />
        </div>
        <label className={styles.field}>
          Agent ID
          <Input
            aria-label="Usage agent ID"
            mono
            placeholder="All agents"
            value={agentId}
            onChange={(e) => setAgentId(e.target.value)}
          />
        </label>
        <div className={styles.field}>
          <span>Record limit</span>
          <Select
            aria-label="Record limit"
            value={limit}
            onChange={setLimit}
            options={["100", "500", "1000"].map((value) => ({ value, label: value }))}
          />
        </div>
        <div className={styles.actions}>
          <Button type="submit" variant="secondary" size="small">
            Apply filters
          </Button>
          <Button variant="secondary" size="small" onClick={reset}>
            Reset filters
          </Button>
        </div>
      </form>
      {validation && (
        <p className={styles.error} role="alert">
          {validation}
        </p>
      )}
      {usage.loading && !report && <GatewayLoading label="Loading usage…" />}
      {usage.loading && report && (
        <p className={styles.hint} role="status">
          Refreshing usage; showing the previous results and filters.
        </p>
      )}
      <GatewayError
        error={usage.error}
        label={report ? "Could not refresh usage; showing stale results" : "Could not load usage"}
        retry={() => void usage.reload().catch(() => {})}
        pending={usage.loading}
      />
      {report && (
        <>
          <p className={styles.hint} aria-label="Applied usage filters">
            Showing: {applied?.sinceMs != null ? new Date(applied.sinceMs).toLocaleString() : "Any start time"} →{" "}
            {applied?.untilMs != null ? new Date(applied.untilMs).toLocaleString() : "Any end time"}
            {" · "}
            {applied?.providerId
              ? (config.providers.find((p) => p.id === applied.providerId)?.name ?? applied.providerId)
              : "All providers"}
            {" · "}
            {applied?.agentId || "All agents"}
          </p>
          <dl className={styles.metrics}>
            <div>
              <dt>Requests</dt>
              <dd>{count(report.summary.requests)}</dd>
            </div>
            <div>
              <dt>Attempts</dt>
              <dd>{count(report.summary.attempts)}</dd>
            </div>
            <div>
              <dt>Failed requests</dt>
              <dd>{count(report.summary.failures)}</dd>
            </div>
            <div>
              <dt>Input / output tokens</dt>
              <dd>
                {count(report.summary.inputTokens)} / {count(report.summary.outputTokens)}
              </dd>
            </div>
            <div>
              <dt>Cache read / write tokens</dt>
              <dd>
                {count(report.summary.cacheReadTokens)} / {count(report.summary.cacheWriteTokens)}
              </dd>
            </div>
            <div>
              <dt>{report.summary.unpricedAttempts > 0 ? "Known estimated cost (partial)" : "Estimated cost"}</dt>
              <dd>{money(report.summary.estimatedCost)}</dd>
            </div>
          </dl>
          {report.summary.unpricedAttempts > 0 && (
            <div className={styles.warning} role="status">
              <Badge tone="warning">Incomplete cost</Badge>
              <span>
                {count(report.summary.unpricedAttempts)} attempts have unknown cost and are excluded from the known
                estimate.
              </span>
            </div>
          )}
          {report.records.length === 0 ? (
            <div className={styles.empty}>
              <p>
                {filtered
                  ? "No usage matches these filters."
                  : "No requests recorded yet. Bind an agent to an enabled route and start the gateway."}
              </p>
              <Button variant="secondary" onClick={filtered ? reset : () => void usage.reload().catch(() => {})}>
                {filtered ? "Clear filters" : "Refresh usage records"}
              </Button>
            </div>
          ) : (
            <>
              <div className={styles.tableScroll} tabIndex={0} role="region" aria-label="Usage records">
                <table className={styles.table}>
                  <caption className={styles.srOnly}>Gateway attempts, tokens and estimated costs</caption>
                  <thead>
                    <tr>
                      <th className={styles.number}>Time</th>
                      <th>Agent / provider / model</th>
                      <th>Status</th>
                      <th className={styles.number}>Input / output</th>
                      <th className={styles.number}>Cache read / write</th>
                      <th className={styles.number}>Latency</th>
                      <th className={styles.number}>Cost (USD)</th>
                    </tr>
                  </thead>
                  <tbody>
                    {records.map((record) => (
                      <tr key={record.id}>
                        <td className={styles.number}>
                          <time dateTime={new Date(record.timeMs).toISOString()}>
                            {new Date(record.timeMs).toLocaleString()}
                          </time>
                        </td>
                        <td>
                          <div className={styles.cellStack}>
                            <span>{record.agentId ?? "External client"}</span>
                            <span>
                              {config.providers.find((p) => p.id === record.providerId)?.name ?? record.providerId}
                            </span>
                            <code>{record.model}</code>
                          </div>
                        </td>
                        <td>
                          <div className={styles.cellStack}>
                            <Badge tone={record.success ? "success" : "warning"}>
                              {record.success ? "Succeeded" : "Failed"} · {record.status}
                            </Badge>
                            <span className={styles.hint}>
                              {record.finalAttempt ? "Final attempt" : "Intermediate attempt"}
                            </span>
                            <details>
                              <summary>Details</summary>
                              <div className={styles.recordDetails}>
                                <span>
                                  Request: <code>{record.requestId}</code>
                                </span>
                                <span>
                                  Route: <code>{record.routeId ?? "None"}</code>
                                </span>
                                <span>
                                  Requested model: <code>{record.requestedModel}</code>
                                </span>
                                {record.error && <span className={styles.error}>{record.error}</span>}
                              </div>
                            </details>
                          </div>
                        </td>
                        <td className={styles.number}>
                          {count(record.inputTokens)} / {count(record.outputTokens)}
                        </td>
                        <td className={styles.number}>
                          {count(record.cacheReadTokens)} / {count(record.cacheWriteTokens)}
                        </td>
                        <td className={styles.number}>{count(record.latencyMs)} ms</td>
                        <td className={styles.number}>{money(record.estimatedCost)}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
              <div className={styles.row}>
                <p className={styles.hint}>
                  {report.records.length} loaded records · Page {currentPage + 1} of {pages}
                  {report.records.length >= (applied?.limit ?? 100)
                    ? " · Record limit reached; narrow the dates or increase the limit."
                    : ""}
                </p>
                <div className={styles.actions}>
                  <Button
                    variant="secondary"
                    size="small"
                    disabled={currentPage === 0}
                    onClick={() => setPage(currentPage - 1)}
                  >
                    Previous page
                  </Button>
                  <Button
                    variant="secondary"
                    size="small"
                    disabled={currentPage + 1 >= pages}
                    onClick={() => setPage(currentPage + 1)}
                  >
                    Next page
                  </Button>
                </div>
              </div>
            </>
          )}
        </>
      )}
    </div>
  );
}
