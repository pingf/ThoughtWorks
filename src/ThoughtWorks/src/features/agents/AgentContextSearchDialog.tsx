/**
 * Cross-Window Vectorized Agent Context Quick-Switch Dialog (Cmd+Shift+A / Ctrl+Shift+A).
 *
 * Searches unified multi-agent conversation inputs & outputs stored and vectorized in DuckDB
 * across all projects, displays project / agent / session / timestamp / snippet metadata,
 * switches windows automatically when selecting a session from another project, and lets users
 * inspect or tune per-agent automatic storage quotas.
 */
import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent as ReactKeyboardEvent,
  type ReactNode,
} from "react";
import clsx from "clsx";
import { Button, Dialog, EmptyState, Icon, IconButton, Input, Spinner } from "dishui/host";
import type { AgentContextHit, AgentContextStats, AgentQuotaUsage } from "@/bindings";
import { call, commands } from "@/platform/ipc";
import { T } from "@/platform/i18n/T";
import { useTx } from "@/platform/i18n";
import { persistentState } from "@/platform/persistentState";
import { useProject } from "@/platform/project";
import { showError } from "@/workbench/messages";
import { age, providerIcon } from "./model";
import { confirmClearAgent, hideContextSearch, openTask, useAgents } from "./store";
import styles from "./AgentContextSearchDialog.module.css";

const AGENT_ALIASES_KEY = "thoughtworks.agentAliases.v1";

type ScopeFilter = "all" | "current";
type RoleFilter = "" | "user" | "assistant" | "tool";

function loadAgentAliases(): Record<string, string> {
  try {
    const raw = persistentState.getItem(AGENT_ALIASES_KEY);
    if (!raw) return {};
    const parsed = JSON.parse(raw) as unknown;
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return {};
    const out: Record<string, string> = {};
    for (const [k, v] of Object.entries(parsed as Record<string, unknown>)) {
      if (typeof v === "string" && v.trim()) out[k] = v.trim();
    }
    return out;
  } catch {
    return {};
  }
}

function formatBytes(bytes: number | null | undefined): string {
  if (bytes == null || !Number.isFinite(bytes) || bytes <= 0) return "0 B";
  if (bytes < 1024) return `${Math.round(bytes)} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
}

function formatTimestamp(ms: number | null | undefined): string {
  if (!ms || !Number.isFinite(ms)) return "—";
  const d = new Date(ms);
  const pad = (n: number) => String(n).padStart(2, "0");
  const now = new Date();
  const sameYear = d.getFullYear() === now.getFullYear();
  const datePart = sameYear
    ? `${pad(d.getMonth() + 1)}-${pad(d.getDate())}`
    : `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
  return `${datePart} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

function renderHighlighted(text: string, ranges: ReadonlyArray<readonly [number, number]>): ReactNode {
  if (!text) return null;
  if (!ranges.length) return text;
  const chars = [...text];
  const merged: Array<[number, number]> = [];
  for (const [rawStart, rawEnd] of ranges) {
    const start = Math.max(0, Math.min(rawStart, chars.length));
    const end = Math.max(start, Math.min(rawEnd, chars.length));
    if (start >= end) continue;
    const prev = merged[merged.length - 1];
    if (prev && start <= prev[1]) {
      prev[1] = Math.max(prev[1], end);
    } else {
      merged.push([start, end]);
    }
  }
  if (!merged.length) return text;
  const nodes: ReactNode[] = [];
  let cursor = 0;
  for (const [start, end] of merged) {
    if (start > cursor) nodes.push(chars.slice(cursor, start).join(""));
    nodes.push(
      <mark key={`${start}-${end}`} className={styles.highlight}>
        {chars.slice(start, end).join("")}
      </mark>,
    );
    cursor = end;
  }
  if (cursor < chars.length) nodes.push(chars.slice(cursor).join(""));
  return nodes;
}

function statusDotClass(status: string): string | undefined {
  switch (status) {
    case "running":
    case "starting":
      return styles.statusRunning;
    case "ready":
      return styles.statusReady;
    case "needsInput":
    case "limited":
      return styles.statusWarning;
    case "failed":
      return styles.statusFailed;
    default:
      return undefined;
  }
}

export function AgentContextSearchDialog({ open, onClose }: { open: boolean; onClose: () => void }) {
  const tx = useTx();
  const providers = useAgents((s) => s.providers);
  const currentProject = useProject((s) => s.project);
  const aliases = useMemo(() => (open ? loadAgentAliases() : {}), [open]);

  const [query, setQuery] = useState("");
  const [scope, setScope] = useState<ScopeFilter>("all");
  const [role, setRole] = useState<RoleFilter>("");
  const [providerFilter, setProviderFilter] = useState<string>("");
  const [hits, setHits] = useState<AgentContextHit[]>([]);
  const [stats, setStats] = useState<AgentContextStats | null>(null);
  const [loading, setLoading] = useState(false);
  const [switching, setSwitching] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [selectedIndex, setSelectedIndex] = useState(0);

  const [quotaOpen, setQuotaOpen] = useState(false);
  const [editingProvider, setEditingProvider] = useState<string | null>(null);
  const [editMb, setEditMb] = useState("16");
  const [editChunks, setEditChunks] = useState("8000");
  const [savingQuota, setSavingQuota] = useState(false);

  const inputRef = useRef<HTMLInputElement | null>(null);
  const listRef = useRef<HTMLDivElement | null>(null);
  const searchSeq = useRef(0);

  const providerName = useCallback(
    (id: string) => {
      if (aliases[id]) return aliases[id];
      const matched = providers.find((p) => p.id === id);
      if (matched) return matched.name;
      if (id === "thought-agent") return "ThoughtWorker";
      return id;
    },
    [aliases, providers],
  );

  const availableProviders = useMemo(() => {
    const ids = new Set<string>();
    for (const p of providers) ids.add(p.id);
    for (const a of stats?.agents ?? []) ids.add(a.provider);
    for (const h of hits) ids.add(h.provider);
    return [...ids].sort((a, b) => providerName(a).localeCompare(providerName(b)));
  }, [providers, stats, hits, providerName]);

  const fetchStats = useCallback(async () => {
    try {
      const next = await call(commands.agentContextStats());
      setStats(next);
    } catch {
      /* non-fatal */
    }
  }, []);

  const runSearch = useCallback(
    async (q: string, sc: ScopeFilter, pf: string, rf: RoleFilter) => {
      const seq = ++searchSeq.current;
      setLoading(true);
      setError(null);
      try {
        const res = await call(
          commands.agentContextSearch(
            q,
            pf || null,
            sc === "current" ? "current" : "all",
            rf || null,
            40,
          ),
        );
        if (searchSeq.current !== seq) return;
        setHits(res);
        setSelectedIndex(0);
      } catch (e) {
        if (searchSeq.current !== seq) return;
        setError(e instanceof Error ? e.message : String(e));
      } finally {
        if (searchSeq.current === seq) setLoading(false);
      }
    },
    [],
  );

  useEffect(() => {
    if (!open) return;
    let alive = true;
    void call(commands.agentContextStats())
      .then((next) => {
        if (alive) setStats(next);
      })
      .catch(() => {
        /* non-fatal */
      });
    const timer = window.setTimeout(() => inputRef.current?.focus(), 20);
    return () => {
      alive = false;
      window.clearTimeout(timer);
    };
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const delay = query.trim() ? 90 : 0;
    const timer = window.setTimeout(() => {
      void runSearch(query, scope, providerFilter, role);
    }, delay);
    return () => window.clearTimeout(timer);
  }, [open, query, scope, providerFilter, role, runSearch]);

  // Keep keyboard-selected row scrolled into view.
  useEffect(() => {
    if (!open) return;
    const el = listRef.current?.querySelector<HTMLElement>(`[data-hit-index="${selectedIndex}"]`);
    el?.scrollIntoView({ block: "nearest" });
  }, [open, selectedIndex, hits.length]);

  const activateHit = useCallback(
    async (hit: AgentContextHit) => {
      if (switching) return;
      setSwitching(true);
      try {
        if (hit.currentWindow) {
          onClose();
          openTask(hit.taskId);
          return;
        }
        await call(commands.windowFocusAgentSession(hit.projectRoot, hit.taskId));
        onClose();
      } catch (e) {
        void showError(tx("Switch Agent Session"), e instanceof Error ? e.message : String(e));
      } finally {
        setSwitching(false);
      }
    },
    [onClose, switching, tx],
  );

  const handleKeyDown = (e: ReactKeyboardEvent) => {
    if (e.key === "ArrowDown") {
      e.preventDefault();
      setSelectedIndex((idx) => (hits.length ? (idx + 1) % hits.length : 0));
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      setSelectedIndex((idx) => (hits.length ? (idx - 1 + hits.length) % hits.length : 0));
    } else if (e.key === "Enter" && !e.shiftKey) {
      const target = hits[selectedIndex];
      if (target) {
        e.preventDefault();
        void activateHit(target);
      }
    }
  };

  const startEditQuota = (agent: AgentQuotaUsage) => {
    setEditingProvider(agent.provider);
    const maxBytes = agent.maxBytes ?? stats?.defaultMaxBytes ?? 16 * 1024 * 1024;
    setEditMb(String(Math.max(0.1, Number((maxBytes / (1024 * 1024)).toFixed(2)))));
    setEditChunks(String(agent.maxChunks));
  };

  const saveQuota = async (provider: string) => {
    const mb = Number(editMb);
    const chunks = Number(editChunks);
    if (!Number.isFinite(mb) || mb <= 0 || !Number.isFinite(chunks) || chunks < 20) {
      setError(tx("Enter a valid storage quota (at least 0.06 MB and 20 chunks)."));
      return;
    }
    setSavingQuota(true);
    setError(null);
    try {
      await call(commands.agentContextSetQuota(provider, Math.round(mb * 1024 * 1024), Math.round(chunks)));
      setEditingProvider(null);
      await fetchStats();
      await runSearch(query, scope, providerFilter, role);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setSavingQuota(false);
    }
  };

  const roleLabel = (r: string) => {
    switch (r) {
      case "user":
        return tx("Input");
      case "assistant":
        return tx("Output");
      case "tool":
        return tx("Tool");
      case "thought":
        return tx("Thought");
      default:
        return tx("Session");
    }
  };

  if (!open) return null;

  return (
    <Dialog
      open
      onClose={onClose}
      title={tx("Agent Context Search & Quick Switch")}
      width={760}
      buttons={[]}
    >
      <div className={styles.dialogBody} onKeyDown={handleKeyDown}>
        <div className={styles.searchBar}>
          <span className={styles.searchIcon} aria-hidden>
            {loading || switching ? <Spinner size={14} /> : <Icon name="search" size={14} />}
          </span>
          <input
            ref={inputRef}
            type="text"
            className={styles.searchInput}
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder={tx("Vector search agent inputs, outputs, sessions across all projects…")}
            aria-label={tx("Search agent context across projects")}
          />
          {query && (
            <IconButton
              icon="close"
              size="small"
              aria-label={tx("Clear search")}
              onClick={() => {
                setQuery("");
                inputRef.current?.focus();
              }}
            />
          )}
          <span
            className={clsx(styles.enginePill, stats?.neuralModel && styles.enginePillNeural)}
            title={
              stats?.neuralModel
                ? `${tx("Neural + DuckDB Vector")}: ${stats.neuralModel}`
                : tx("DuckDB Built-in Vector Index")
            }
          >
            <Icon name="database" size={11} />
            {stats?.neuralModel ? <T>Neural + Vector</T> : <T>DuckDB Vector</T>}
          </span>
        </div>

        <div className={styles.filterRow}>
          <div className={styles.filterGroup}>
            <button
              type="button"
              className={clsx(styles.pill, scope === "all" && styles.pillActive)}
              onClick={() => setScope("all")}
            >
              <T>All Projects</T>
            </button>
            <button
              type="button"
              className={clsx(styles.pill, scope === "current" && styles.pillActive)}
              disabled={!currentProject}
              onClick={() => setScope("current")}
            >
              <T>Current Project</T>
            </button>
            <button
              type="button"
              className={clsx(styles.pill, role === "" && styles.pillActive)}
              onClick={() => setRole("")}
            >
              <T>All Context</T>
            </button>
            <button
              type="button"
              className={clsx(styles.pill, role === "user" && styles.pillActive)}
              onClick={() => setRole("user")}
            >
              <T>Input</T>
            </button>
            <button
              type="button"
              className={clsx(styles.pill, role === "assistant" && styles.pillActive)}
              onClick={() => setRole("assistant")}
            >
              <T>Output</T>
            </button>
            <button
              type="button"
              className={clsx(styles.pill, role === "tool" && styles.pillActive)}
              onClick={() => setRole("tool")}
            >
              <T>Tool</T>
            </button>
          </div>

          <select
            className={styles.providerSelect}
            aria-label={tx("Filter by agent")}
            value={providerFilter}
            onChange={(e) => setProviderFilter(e.target.value)}
          >
            <option value="">{tx("All Agents")}</option>
            {availableProviders.map((id) => (
              <option key={id} value={id}>
                {providerName(id)}
              </option>
            ))}
          </select>
        </div>

        {error && <div className={styles.errorBanner}>{error}</div>}

        <div ref={listRef} className={styles.results} role="listbox" aria-label={tx("Matching agent sessions")}>
          {hits.length === 0 && !loading ? (
            <EmptyState
              icon="search"
              title={query.trim() ? tx("No matching agent context") : tx("No indexed agent sessions yet")}
            >
              {query.trim()
                ? tx("Try a different semantic keyword, switch to All Projects, or clear role filters.")
                : tx("Active agent inputs and outputs are vectorized automatically in DuckDB; archived and deleted sessions are cleared.")}
            </EmptyState>
          ) : (
            hits.map((hit, idx) => {
              const selected = idx === selectedIndex;
              const ts = hit.matchedMs ?? hit.updatedMs ?? hit.createdMs ?? 0;
              const vScore = hit.vectorScore ?? 0;
              const pct = vScore > 0 ? Math.round(vScore * 100) : null;
              const matchLabel = hit.via.neural
                ? pct
                  ? `${tx("Neural")} ${pct}%`
                  : tx("Neural")
                : hit.via.vector
                  ? pct
                    ? `${tx("Vector")} ${pct}%`
                    : tx("Vector")
                  : hit.via.lexical
                    ? tx("Text")
                    : hit.via.fuzzy
                      ? tx("Title")
                      : null;

              const switchLabel = hit.currentWindow
                ? tx("Open Session")
                : hit.windowOpen
                  ? tx("Switch Window")
                  : tx("Open Project");

              return (
                <button
                  key={`${hit.projectKey}::${hit.taskId}`}
                  type="button"
                  role="option"
                  aria-selected={selected}
                  data-hit-index={idx}
                  className={clsx(styles.hitCard, selected && styles.hitCardSelected)}
                  onMouseEnter={() => setSelectedIndex(idx)}
                  onClick={() => void activateHit(hit)}
                >
                  <div className={styles.metaRow}>
                    <div className={styles.metaLeft}>
                      <span className={styles.projectBadge} title={hit.projectRoot}>
                        <Icon name="folder" size={11} />
                        {hit.projectName}
                      </span>
                      <span
                        className={clsx(
                          styles.windowTag,
                          hit.currentWindow
                            ? styles.windowTagCurrent
                            : hit.windowOpen
                              ? styles.windowTagOpen
                              : styles.windowTagClosed,
                        )}
                      >
                        {hit.currentWindow ? (
                          <T>Current Window</T>
                        ) : hit.windowOpen ? (
                          <T>Open Window</T>
                        ) : (
                          <T>Closed Project</T>
                        )}
                      </span>
                      <span className={styles.agentBadge}>
                        <Icon name={providerIcon(hit.provider)} size={12} />
                        <span>{providerName(hit.provider)}</span>
                      </span>
                      {hit.model && <span className={styles.modelTag}>{hit.model}</span>}
                    </div>
                    <span className={styles.timeText} title={formatTimestamp(ts)}>
                      {formatTimestamp(ts)} · {age(ts)}
                    </span>
                  </div>

                  <div className={styles.titleRow}>
                    <div className={styles.titleLeft}>
                      <span className={clsx(styles.statusDot, statusDotClass(hit.status))} aria-hidden />
                      <span className={styles.sessionTitle}>{hit.title}</span>
                    </div>
                    <span className={styles.switchHint}>
                      {switchLabel}
                      <Icon name="arrow-right" size={11} />
                    </span>
                  </div>

                  <div className={styles.snippetRow}>
                    <div className={styles.snippetLeft}>
                      <span
                        className={clsx(
                          styles.roleBadge,
                          hit.matchedRole === "user" && styles.roleUser,
                          hit.matchedRole === "assistant" && styles.roleAssistant,
                        )}
                      >
                        {roleLabel(hit.matchedRole)}
                      </span>
                      <span className={styles.snippetText}>
                        {renderHighlighted(hit.snippet, hit.highlights)}
                      </span>
                    </div>
                    {matchLabel && <span className={styles.scoreBadge}>{matchLabel}</span>}
                  </div>
                </button>
              );
            })
          )}
        </div>

        {quotaOpen && stats && (
          <div className={styles.quotaDrawer} data-testid="agent-context-quotas">
            <div className={styles.quotaHeader}>
              <span className={styles.quotaNote}>
                <T>
                  Each agent enforces its own DuckDB storage cap automatically; archived and deleted sessions are purged.
                </T>
              </span>
            </div>
            {stats.agents.length === 0 ? (
              <span className={styles.quotaNote}>
                <T>No active agent context stored yet.</T>
              </span>
            ) : (
              <div className={styles.quotaList}>
                {stats.agents.map((agent) => {
                  const pct = Math.min(100, Math.round((agent.usageRatio ?? 0) * 100));
                  const editing = editingProvider === agent.provider;
                  return (
                    <div key={agent.provider} className={styles.quotaItem}>
                      <div className={styles.quotaItemTop}>
                        <span className={styles.quotaProvider}>
                          <Icon name={providerIcon(agent.provider)} size={12} />
                          {providerName(agent.provider)}
                        </span>
                        <span className={styles.quotaMetrics}>
                          <span>
                            {agent.sessionCount} {tx("sessions")} · {agent.chunkCount}/{agent.maxChunks}{" "}
                            {tx("chunks")}
                          </span>
                          <span>
                            {formatBytes(agent.usedBytes)} / {formatBytes(agent.maxBytes)} ({pct}%)
                          </span>
                          {!editing && (
                            <>
                              <Button size="small" onClick={() => startEditQuota(agent)}>
                                <T>Quota</T>
                              </Button>
                              <Button
                                size="small"
                                variant="destructive"
                                onClick={() => {
                                  void confirmClearAgent(agent.provider, providerName(agent.provider), {
                                    allProjects: true,
                                  }).then((res) => {
                                    if (res) {
                                      void fetchStats();
                                      setHits((prev) => prev.filter((h) => h.provider !== agent.provider));
                                    }
                                  });
                                }}
                              >
                                <T>Clear</T>
                              </Button>
                            </>
                          )}
                        </span>
                      </div>
                      <div className={styles.progressTrack}>
                        <div
                          className={clsx(
                            styles.progressFill,
                            pct >= 90 ? styles.progressHigh : pct >= 75 ? styles.progressWarn : undefined,
                          )}
                          style={{ width: `${Math.max(pct, agent.chunkCount > 0 ? 2 : 0)}%` }}
                        />
                      </div>
                      {editing && (
                        <div className={styles.quotaEditRow}>
                          <span>
                            <T>Max MB</T>:
                          </span>
                          <Input
                            className={styles.quotaNumInput}
                            value={editMb}
                            onChange={(e) => setEditMb(e.target.value)}
                            aria-label={tx("Max storage in MB")}
                          />
                          <span>
                            <T>Max chunks</T>:
                          </span>
                          <Input
                            className={styles.quotaNumInput}
                            value={editChunks}
                            onChange={(e) => setEditChunks(e.target.value)}
                            aria-label={tx("Max context chunks")}
                          />
                          <Button
                            size="small"
                            variant="primary"
                            disabled={savingQuota}
                            onClick={() => void saveQuota(agent.provider)}
                          >
                            <T>Save</T>
                          </Button>
                          <Button size="small" onClick={() => setEditingProvider(null)}>
                            <T>Cancel</T>
                          </Button>
                        </div>
                      )}
                    </div>
                  );
                })}
              </div>
            )}
          </div>
        )}

        <div className={styles.footer}>
          <div className={styles.hints}>
            <span>
              <span className={styles.kbd}>↑↓</span>
              <T>Navigate</T>
            </span>
            <span>
              <span className={styles.kbd}>↵</span>
              <T>Switch</T>
            </span>
            <span>
              <span className={styles.kbd}>Esc</span>
              <T>Close</T>
            </span>
          </div>
          <button
            type="button"
            className={clsx(styles.quotaToggle, quotaOpen && styles.quotaToggleActive)}
            onClick={() => {
              setQuotaOpen((v) => !v);
              void fetchStats();
            }}
          >
            <Icon name="database" size={12} />
            {stats ? (
              <span>
                {stats.totalSessions} {tx("sessions")} · {formatBytes(stats.totalBytes)} ·{" "}
                <T>Quotas</T>
              </span>
            ) : (
              <T>Storage Quotas</T>
            )}
          </button>
        </div>
      </div>
    </Dialog>
  );
}

export function AgentContextSearchOverlay() {
  const open = useAgents((s) => s.contextSearchOpen);
  return <AgentContextSearchDialog open={open} onClose={hideContextSearch} />;
}
