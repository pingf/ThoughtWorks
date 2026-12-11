import { useEffect, useState } from "react";
import clsx from "clsx";
import { Button, Icon, IconButton, Select, Spinner, type SelectOption } from "dishui/host";
import { useTx } from "@/platform/i18n";
import { T } from "@/ui";
import { limitLabel } from "./composerModel";
import { UsageBadge } from "./UsageBadge";
import {
  authenticateAgent,
  loadAuthStatus,
  logoutAgent,
  refreshAgentLimits,
  useAgents,
} from "./store";
import type { AgentLimit } from "@/bindings";
import styles from "./AntigravityStatusBar.module.css";

const EMPTY_LIMITS: AgentLimit[] = [];

interface QuotaGroup {
  id: string;
  title: string;
  buckets: { limit: AgentLimit; label: string }[];
}

function groupAntigravityLimits(limits: readonly AgentLimit[]): QuotaGroup[] {
  const gemini: { limit: AgentLimit; label: string }[] = [];
  const thirdParty: { limit: AgentLimit; label: string }[] = [];
  const other: { limit: AgentLimit; label: string }[] = [];

  for (const limit of limits) {
    switch (limit.window) {
      case "antigravity_gemini_weekly":
        gemini.push({ limit, label: "Weekly Limit Remaining" });
        break;
      case "antigravity_gemini_5h":
        gemini.push({ limit, label: "Five Hour Limit Remaining" });
        break;
      case "antigravity_3p_weekly":
        thirdParty.push({ limit, label: "Weekly Limit Remaining" });
        break;
      case "antigravity_3p_5h":
        thirdParty.push({ limit, label: "Five Hour Limit Remaining" });
        break;
      default:
        other.push({ limit, label: limit.window });
        break;
    }
  }

  const order = (a: { limit: AgentLimit }, b: { limit: AgentLimit }) => {
    const aw = a.limit.window.includes("weekly") ? 0 : 1;
    const bw = b.limit.window.includes("weekly") ? 0 : 1;
    return aw - bw;
  };
  gemini.sort(order);
  thirdParty.sort(order);

  const groups: QuotaGroup[] = [];
  if (gemini.length) groups.push({ id: "gemini", title: "Gemini Models", buckets: gemini });
  if (thirdParty.length) groups.push({ id: "3p", title: "Claude and GPT Models", buckets: thirdParty });
  if (other.length) groups.push({ id: "other", title: "Other Quotas", buckets: other });
  return groups;
}

function formatRefreshCountdown(resetsMs: number | null | undefined, now: number, remainingPct: number): string {
  if (resetsMs == null || remainingPct >= 99.99) return "Quota available";
  const diffMs = Math.max(0, resetsMs - now);
  const totalMinutes = Math.round(diffMs / 60_000);
  if (totalMinutes <= 0) return "Quota available";
  const hours = Math.floor(totalMinutes / 60);
  const mins = totalMinutes % 60;
  if (hours > 0) return `Refreshes in ${hours}h ${mins}m`;
  return `Refreshes in ${mins}m`;
}

export function AntigravityQuotaDetails({
  limits,
  now,
  className,
}: {
  limits: readonly AgentLimit[];
  now: number;
  className?: string;
}) {
  const tx = useTx();
  if (!limits.length) return null;
  return (
    <div className={clsx(styles.details, className)} aria-label={tx("Detailed usage limits")}>
      {groupAntigravityLimits(limits).map((group) => (
        <div key={group.id} className={styles.group}>
          <div className={styles.groupTitle}>{group.title}</div>
          {group.buckets.map(({ limit, label }) => {
            const remaining = Math.max(0, Math.min(100, 100 - (limit.usedPercent ?? 0)));
            const tone = remaining <= 10 ? styles.progressLow : remaining <= 25 ? styles.progressWarn : undefined;
            return (
              <div key={limit.window} className={styles.bucket}>
                <div className={styles.bucketHead}>
                  <span className={styles.bucketLabel}>{label}</span>
                  <span className={styles.bucketPct}>{remaining.toFixed(2)}%</span>
                </div>
                <div className={styles.progressTrack}>
                  <span className={clsx(styles.progressFill, tone)} style={{ width: `${remaining}%` }} />
                </div>
                <span className={styles.bucketReset}>{formatRefreshCountdown(limit.resetsMs, now, remaining)}</span>
              </div>
            );
          })}
        </div>
      ))}
    </div>
  );
}

const DEFAULT_METHODS: SelectOption[] = [
  { value: "oauth-personal", label: "Log in with Google" },
  { value: "oauth-business", label: "Log in with Gemini Enterprise" },
  { value: "gemini-api-key", label: "Gemini API key" },
  { value: "agent-platform", label: "Gemini Enterprise Agent Platform" },
];

/**
 * Native Antigravity CLI account, subscription tier, in-IDE login/logout, and live quota bar.
 * Shown in the Agent panel (HomeEditor) when Antigravity is selected and in Settings › Agents.
 */
export function AntigravityStatusBar({
  provider = "antigravity",
  compact = false,
}: {
  provider?: string;
  compact?: boolean;
}) {
  const tx = useTx();
  const status = useAgents((s) => s.authStatus.get(provider));
  const reportedLimits = useAgents((s) => s.limits.get(provider));
  const limits = reportedLimits ?? status?.limits ?? EMPTY_LIMITS;
  const busy = useAgents((s) => s.authBusy.has(provider));
  const error = useAgents((s) => s.authError.get(provider));
  const [selectedMethod, setSelectedMethod] = useState("oauth-personal");
  const [now, setNow] = useState(() => Date.now());

  useEffect(() => {
    if (!status && !busy && !error) {
      void loadAuthStatus(provider);
    }
  }, [provider, status, busy, error]);

  useEffect(() => {
    const id = setInterval(() => setNow(Date.now()), 60_000);
    return () => clearInterval(id);
  }, []);

  const methodOptions: SelectOption[] = status?.methods.length
    ? status.methods.map((m) => ({ value: m.id, label: m.name, detail: m.description ?? undefined }))
    : DEFAULT_METHODS;

  const activeMethod = methodOptions.some((m) => m.value === selectedMethod)
    ? selectedMethod
    : (methodOptions[0]?.value ?? "oauth-personal");

  return (
    <div className={clsx(styles.panel, compact && styles.compact)} data-testid="antigravity-status-bar">
      <div className={styles.header}>
        <span className={styles.identity}>
          <Icon name="agent-antigravity" size={14} />
          <span className={styles.tier}>
            {status?.tier ? status.tier : <T>Antigravity</T>}
          </span>
          {status?.version && <span className={styles.version}>v{status.version}</span>}
          {status && !status.authenticated && (
            <span className={styles.badgeSignedOut}>
              <T>Not signed in</T>
            </span>
          )}
        </span>

        <span className={styles.actions}>
          {busy ? (
            <span className={styles.busy}>
              <Spinner size={12} />
              <T>Checking…</T>
            </span>
          ) : status?.authenticated ? (
            <>
              <IconButton
                size="small"
                icon="refresh"
                title={tx("Refresh quota")}
                aria-label={tx("Refresh quota")}
                onClick={() => void refreshAgentLimits(provider)}
              />
              {status.canLogout && (
                <Button
                  size="small"
                  variant="secondary"
                  onClick={() => void logoutAgent(provider)}
                >
                  <T>Sign Out</T>
                </Button>
              )}
            </>
          ) : (
            <>
              <Select
                aria-label={tx("Sign-in method")}
                value={activeMethod}
                options={methodOptions}
                onChange={(v) => {
                  if (v) setSelectedMethod(v);
                }}
              />
              <Button
                size="small"
                onClick={() => void authenticateAgent(provider, activeMethod)}
              >
                <T>Sign In</T>
              </Button>
            </>
          )}
        </span>
      </div>

      {limits.length > 0 && (
        <>
          <div className={styles.meters} aria-label={tx("Usage limits")}>
            {limits.map((limit) => {
              const info = limitLabel(limit, now);
              return (
                <UsageBadge
                  key={limit.window}
                  percent={info.percent}
                  label={info.short}
                  title={info.detail}
                  ariaLabel={info.detail}
                />
              );
            })}
          </div>
          <AntigravityQuotaDetails limits={limits} now={now} />
        </>
      )}

      {error && <div className={styles.error}>{error}</div>}
    </div>
  );
}
