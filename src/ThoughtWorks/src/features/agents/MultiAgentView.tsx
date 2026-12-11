/**
 * Dedicated Multi-Agent orchestration panel:
 * - Fleet view of all installed/configured agents grouped by Working vs Idle (not just active sessions)
 * - Inline rename for every agent (persisted display alias) and every session title
 * - Quick entry to Thought Agent (central planner & coordinator)
 * - Dynamic spawn / dispatch / stop / archive & inter-agent message relay
 */
import { useCallback, useEffect, useMemo, useRef, useState, type PointerEvent as ReactPointerEvent } from "react";
import { createPortal } from "react-dom";
import clsx from "clsx";
import { Button, EmptyState, Icon, IconButton, Input, SearchField, Select, Spinner } from "dishui/host";
import type {
  AgentEntry,
  AgentProvider,
  AgentStatus,
  AgentTask,
  DispatchLogEntry,
  DispatchedTask,
  DispatchedWindow,
} from "@/bindings";
import { call, commands } from "@/platform/ipc";
import { T } from "@/platform/i18n/T";
import { useTx } from "@/platform/i18n";
import { persistentState } from "@/platform/persistentState";
import { useProject } from "@/platform/project";
import { registerDropTarget, startPointerDrag } from "@/ui";
import { showError } from "@/workbench/messages";
import { THOUGHT_AGENT_PROVIDER, age, entriesKey, isBusy, providerIcon } from "./model";
import {
  loadAgentGroupOrder,
  promoteAgentToFront,
  reorderWithinGroup,
  saveAgentGroupOrder,
  type AgentGroup,
  type AgentGroupOrder,
} from "./agentGroupOrder";
import {
  archiveTask,
  confirmClearAgent,
  getAgentWorkspace,
  openHome,
  openTask,
  renameTask,
  stopTask,
  updateDraft,
  useAgents,
} from "./store";
import styles from "./MultiAgentView.module.css";

type FilterMode = "all" | "working" | "idle";

export { promoteAgentToFront, reorderWithinGroup };

const AGENT_ALIASES_KEY = "thoughtworks.agentAliases.v1";
export const AGENT_CARD_DRAG = "application/x-thoughtworks-agent-card";

function parseAgentDragPayload(raw: string): { group: AgentGroup; id: string } | null {
  try {
    const parsed = JSON.parse(raw) as unknown;
    if (!parsed || typeof parsed !== "object") return null;
    const { group, id } = parsed as { group?: unknown; id?: unknown };
    if ((group === "working" || group === "idle") && typeof id === "string" && id) {
      return { group, id };
    }
    return null;
  } catch {
    return null;
  }
}

function findCardDropTarget(
  listEl: HTMLElement,
  draggedId: string,
  clientY: number,
): { id: string; position: "before" | "after" } | null {
  const cards = [...listEl.querySelectorAll<HTMLElement>("[data-agent-id]")].filter(
    (el) => el.dataset.agentId && el.dataset.agentId !== draggedId,
  );
  if (cards.length === 0) return null;
  for (const card of cards) {
    const rect = card.getBoundingClientRect();
    const mid = rect.top + rect.height / 2;
    if (clientY < mid) {
      return { id: card.dataset.agentId!, position: "before" };
    }
  }
  const last = cards[cards.length - 1]!;
  return { id: last.dataset.agentId!, position: "after" };
}

function applySavedOrder<T extends { id: string }>(items: readonly T[], savedOrder: readonly string[]): T[] {
  if (savedOrder.length === 0) return [...items];
  const rank = new Map<string, number>();
  savedOrder.forEach((id, idx) => {
    if (!rank.has(id)) rank.set(id, idx);
  });
  return [...items].sort((a, b) => {
    const ra = rank.get(a.id);
    const rb = rank.get(b.id);
    if (ra !== undefined && rb !== undefined) return ra - rb;
    if (ra !== undefined) return -1;
    if (rb !== undefined) return 1;
    return 0;
  });
}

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

function saveAgentAliases(aliases: Record<string, string>) {
  try {
    persistentState.setItem(AGENT_ALIASES_KEY, JSON.stringify(aliases));
  } catch {
    /* ignore storage failures */
  }
}

interface RelayTargetOption {
  key: string;
  window: string | null;
  projectName: string | null;
  current: boolean;
  task: AgentTask;
}

function encodeRelayKey(window: string | null, taskId: string): string {
  return window ? `${window}::${taskId}` : taskId;
}

interface HoveredSession {
  task: AgentTask;
  rect: { left: number; right: number; top: number; bottom: number; width: number; height: number };
  summary: string | null;
}

function formatCreatedTime(ms: number | null | undefined): string {
  if (!ms || !Number.isFinite(ms)) return "—";
  const d = new Date(ms);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
}

function cleanSnippet(raw: string, maxChars = 220): string {
  const flat = raw
    .replace(/```[\s\S]*?```/g, "[code]")
    .replace(/[#>*_`~]+/g, " ")
    .replace(/\s+/g, " ")
    .trim();
  if (!flat) return "";
  return flat.length > maxChars ? `${flat.slice(0, maxChars - 1)}…` : flat;
}

function summarizeEntries(entries: AgentEntry[] | undefined): string | null {
  if (!entries || entries.length === 0) return null;
  for (let i = entries.length - 1; i >= 0; i--) {
    const e = entries[i];
    if (e?.type === "agent" && e.text.trim()) {
      const s = cleanSnippet(e.text);
      if (s) return s;
    }
  }
  for (const e of entries) {
    if (e.type === "user" && e.text.trim()) {
      const s = cleanSnippet(e.text);
      if (s) return s;
    }
  }
  return null;
}

function computeTooltipPosition(rect: HoveredSession["rect"]): { left: number; top: number } {
  const cardWidth = 300;
  const cardHeight = 148;
  const gap = 8;
  const pad = 10;
  const vw = window.innerWidth;
  const vh = window.innerHeight;

  let left = rect.right + gap;
  if (left + cardWidth + pad > vw) {
    left = rect.left - cardWidth - gap;
  }
  if (left < pad) {
    left = Math.max(pad, Math.min(rect.left, vw - cardWidth - pad));
  }
  let top = rect.top - 6;
  if (top + cardHeight + pad > vh) {
    top = Math.max(pad, vh - cardHeight - pad);
  }
  return { left, top };
}

interface AgentFleetItem {
  id: string;
  defaultName: string;
  displayName: string;
  provider: AgentProvider | null;
  tasks: AgentTask[];
  busyTasks: AgentTask[];
  working: boolean;
}

function StatusDot({ status }: { status: AgentStatus }) {
  switch (status) {
    case "running":
    case "starting":
      return <Spinner size={11} />;
    case "needsInput":
      return <Icon name="warning" size={12} className={styles.statusNeedsInput} />;
    case "ready":
      return <Icon name="check" size={12} className={styles.statusReady} />;
    case "failed":
      return <Icon name="close" size={12} className={styles.statusFailed} />;
    case "limited":
      return <Icon name="clock" size={12} className={styles.statusFailed} />;
    case "archived":
      return <Icon name="minus" size={12} className={styles.statusMuted} />;
  }
}

export function MultiAgentHeaderActions() {
  const tx = useTx();
  const trusted = useProject((s) => !!s.project?.trusted);
  return (
    <>
      <IconButton
        icon="search"
        title={tx("Search Agent Context…")}
        aria-label={tx("Search Agent Context…")}
        action="agents.contextSearch"
      />
      <IconButton icon="plus" disabled={!trusted} title={tx("New ThoughtWorker")} action="agents.newThoughtAgent" />
    </>
  );
}

export function MultiAgentView() {
  const tx = useTx();
  const loaded = useAgents((s) => s.loaded);
  const tasksMap = useAgents((s) => s.tasks);
  const providers = useAgents((s) => s.providers);
  const docked = useAgents((s) => s.docked);
  const unread = useAgents((s) => s.unread);
  const project = useProject((s) => s.project);
  const projectRoot = project?.root ?? null;
  const workspaceMembers = project?.workspace?.projects ?? [];
  const trusted = useProject((s) => !!s.project?.trusted);

  const [aliases, setAliases] = useState<Record<string, string>>(() => loadAgentAliases());
  const [groupOrder, setGroupOrder] = useState<AgentGroupOrder>(() => loadAgentGroupOrder());
  const [searchQuery, setSearchQuery] = useState("");
  const [dragState, setDragState] = useState<{ group: AgentGroup; id: string } | null>(null);
  const [dropTarget, setDropTarget] = useState<{ group: AgentGroup; id: string; position: "before" | "after" } | null>(
    null,
  );
  const swallowClickRef = useRef(false);
  const workingListRef = useRef<HTMLDivElement | null>(null);
  const idleListRef = useRef<HTMLDivElement | null>(null);
  const [editingAgentId, setEditingAgentId] = useState<string | null>(null);
  const [editingAgentName, setEditingAgentName] = useState("");

  const [editingTaskId, setEditingTaskId] = useState<string | null>(null);
  const [editingTaskTitle, setEditingTaskTitle] = useState("");

  const [filter, setFilter] = useState<FilterMode>("all");
  const [spawnOpen, setSpawnOpen] = useState(false);
  const [spawnProvider, setSpawnProvider] = useState<string>("");
  const [spawnWindow, setSpawnWindow] = useState<string>("");
  const [spawnPrompt, setSpawnPrompt] = useState("");
  const [spawning, setSpawning] = useState(false);

  // Cross-window dispatcher state (populated when multiple IDE windows are open)
  const [dispatchedWindows, setDispatchedWindows] = useState<DispatchedWindow[]>([]);
  const [dispatchedTasks, setDispatchedTasks] = useState<DispatchedTask[]>([]);
  const [dispatcherLog, setDispatcherLog] = useState<DispatchLogEntry[]>([]);

  // Target can be a task id (`task:<id>`), provider id (`provider:<id>`), or remote task (`remote:<win>::<id>`)
  const [dispatchTarget, setDispatchTarget] = useState<string | null>(null);
  const [dispatchText, setDispatchText] = useState("");
  const [dispatching, setDispatching] = useState(false);

  const [relayOpen, setRelayOpen] = useState(false);
  const [relayFrom, setRelayFrom] = useState<string>("");
  const [relayTo, setRelayTo] = useState<string>("");
  const [relayMessage, setRelayMessage] = useState("");
  const [relaying, setRelaying] = useState(false);

  const fetchDispatcherSnapshot = useCallback(async () => {
    const [wins, allTasks, log] = await Promise.all([
      call(commands.agentDispatcherWindows()),
      call(commands.agentDispatcherTasks(false)),
      call(commands.agentDispatcherLog(30)),
    ]);
    return { wins, allTasks, log };
  }, []);

  const refreshDispatcher = useCallback(async () => {
    try {
      const { wins, allTasks, log } = await fetchDispatcherSnapshot();
      setDispatchedWindows(wins);
      setDispatchedTasks(allTasks);
      setDispatcherLog(log);
    } catch {
      /* dispatcher commands unavailable in non-Tauri preview/test runs without mocks */
    }
  }, [fetchDispatcherSnapshot]);

  useEffect(() => {
    let cancelled = false;
    let lastFingerprint = "";
    const sync = () => {
      void fetchDispatcherSnapshot()
        .then(({ wins, allTasks, log }) => {
          if (cancelled) return;
          const fingerprint = JSON.stringify([
            wins.map((w) => [w.window, w.activeTasks, w.busyTasks, w.current, w.trusted]),
            allTasks.map((t) => [t.window, t.task.id, t.task.status, t.task.title, t.task.updatedMs]),
            log.length > 0 ? log[0]!.id : "",
          ]);
          if (fingerprint === lastFingerprint) return;
          lastFingerprint = fingerprint;
          setDispatchedWindows(wins);
          setDispatchedTasks(allTasks);
          setDispatcherLog(log);
        })
        .catch(() => {
          /* dispatcher commands unavailable in non-Tauri preview/test runs without mocks */
        });
    };
    sync();
    const timer = window.setInterval(() => {
      if (document.visibilityState === "visible") {
        sync();
      }
    }, 10_000);
    const onFocus = () => sync();
    window.addEventListener("focus", onFocus);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
      window.removeEventListener("focus", onFocus);
    };
  }, [fetchDispatcherSnapshot]);

  // Floating session hover preview (created time + conversation summary)
  const [hoveredSession, setHoveredSession] = useState<HoveredSession | null>(null);
  const summaryCacheRef = useRef<Map<string, string | null>>(new Map());
  const hoverTimerRef = useRef<number | null>(null);

  const clearHover = useCallback(() => {
    if (hoverTimerRef.current !== null) {
      window.clearTimeout(hoverTimerRef.current);
      hoverTimerRef.current = null;
    }
    setHoveredSession(null);
  }, []);

  useEffect(() => {
    return () => {
      if (hoverTimerRef.current !== null) {
        window.clearTimeout(hoverTimerRef.current);
      }
    };
  }, []);

  const handleSessionMouseEnter = useCallback((task: AgentTask, el: HTMLDivElement) => {
    if (hoverTimerRef.current !== null) {
      window.clearTimeout(hoverTimerRef.current);
    }
    const r = el.getBoundingClientRect();
    const rect = { left: r.left, right: r.right, top: r.top, bottom: r.bottom, width: r.width, height: r.height };
    hoverTimerRef.current = window.setTimeout(() => {
      hoverTimerRef.current = null;
      const cacheKey = `${task.id}:${task.updatedMs ?? task.createdMs ?? 0}`;
      if (summaryCacheRef.current.has(cacheKey)) {
        setHoveredSession({ task, rect, summary: summaryCacheRef.current.get(cacheKey) ?? null });
        return;
      }
      const inStore = summarizeEntries(useAgents.getState().entries.get(entriesKey(task.id, null)));
      if (inStore) {
        summaryCacheRef.current.set(cacheKey, inStore);
        setHoveredSession({ task, rect, summary: inStore });
        return;
      }
      setHoveredSession({ task, rect, summary: null });
      void call(commands.agentEntries(task.id, null))
        .then((entries) => {
          const summary = summarizeEntries(entries);
          summaryCacheRef.current.set(cacheKey, summary);
          setHoveredSession((cur) => (cur && cur.task.id === task.id ? { ...cur, summary } : cur));
        })
        .catch(() => {
          summaryCacheRef.current.set(cacheKey, null);
        });
    }, 160);
  }, []);

  const agentDisplayName = (id: string) => {
    const alias = aliases[id]?.trim();
    if (alias) return alias;
    return providers.find((p) => p.id === id)?.name ?? id;
  };

  const runnableProviders = useMemo(
    () => providers.filter((p) => p.installed || p.source.kind !== "builtin" || p.commandOverridden),
    [providers],
  );

  const effectiveSpawnProvider =
    spawnProvider && runnableProviders.some((p) => p.id === spawnProvider)
      ? spawnProvider
      : (runnableProviders.find((p) => p.id !== THOUGHT_AGENT_PROVIDER)?.id ?? runnableProviders[0]?.id ?? "");

  const activeTasks = useMemo(() => {
    const all = [...tasksMap.values()].filter((t) => t.status !== "archived");
    all.sort((a, b) => {
      const aBusy = isBusy(a.status) ? 1 : 0;
      const bBusy = isBusy(b.status) ? 1 : 0;
      if (aBusy !== bBusy) return bBusy - aBusy;
      return (b.updatedMs ?? b.createdMs ?? 0) - (a.updatedMs ?? a.createdMs ?? 0);
    });
    return all;
  }, [tasksMap]);

  const fleet = useMemo<AgentFleetItem[]>(() => {
    const tasksByProvider = new Map<string, AgentTask[]>();
    for (const t of activeTasks) {
      const list = tasksByProvider.get(t.provider);
      if (list) list.push(t);
      else tasksByProvider.set(t.provider, [t]);
    }
    const ids = new Set<string>();
    const items: AgentFleetItem[] = [];
    for (const p of runnableProviders) {
      ids.add(p.id);
      const tasks = tasksByProvider.get(p.id) ?? [];
      const busyTasks = tasks.filter((t) => isBusy(t.status));
      const alias = aliases[p.id]?.trim();
      items.push({
        id: p.id,
        defaultName: p.name,
        displayName: alias || p.name,
        provider: p,
        tasks,
        busyTasks,
        working: busyTasks.length > 0,
      });
    }
    for (const [id, tasks] of tasksByProvider) {
      if (ids.has(id)) continue;
      const busyTasks = tasks.filter((t) => isBusy(t.status));
      const alias = aliases[id]?.trim();
      items.push({
        id,
        defaultName: id,
        displayName: alias || id,
        provider: null,
        tasks,
        busyTasks,
        working: busyTasks.length > 0,
      });
    }
    items.sort((a, b) => {
      const aThought = a.id === THOUGHT_AGENT_PROVIDER ? 1 : 0;
      const bThought = b.id === THOUGHT_AGENT_PROVIDER ? 1 : 0;
      if (aThought !== bThought) return bThought - aThought;
      if (a.working !== b.working) return a.working ? -1 : 1;
      const aTs = a.tasks[0] ? (a.tasks[0].updatedMs ?? a.tasks[0].createdMs ?? 0) : 0;
      const bTs = b.tasks[0] ? (b.tasks[0].updatedMs ?? b.tasks[0].createdMs ?? 0) : 0;
      if (aTs !== bTs) return bTs - aTs;
      return a.displayName.localeCompare(b.displayName);
    });
    return items;
  }, [runnableProviders, activeTasks, aliases]);

  const promoteAgent = useCallback((agentId: string) => {
    if (!agentId) return;
    setGroupOrder((prev) => {
      const next = promoteAgentToFront(prev, agentId);
      if (next !== prev) saveAgentGroupOrder(next);
      return next;
    });
  }, []);

  useEffect(() => {
    return useAgents.subscribe((state, prevState) => {
      if (state.tasks === prevState.tasks) return;
      const newlyStarted: Array<{ provider: string; ts: number }> = [];
      for (const task of state.tasks.values()) {
        if (task.status === "archived") continue;
        const prev = prevState.tasks.get(task.id);
        if (isBusy(task.status) && (!prev || !isBusy(prev.status))) {
          newlyStarted.push({ provider: task.provider, ts: task.updatedMs ?? task.createdMs ?? 0 });
        }
      }
      if (newlyStarted.length === 0) return;
      newlyStarted.sort((a, b) => a.ts - b.ts);
      setGroupOrder((prev) => {
        let next = prev;
        for (const item of newlyStarted) {
          next = promoteAgentToFront(next, item.provider);
        }
        if (next !== prev) saveAgentGroupOrder(next);
        return next;
      });
    });
  }, []);

  const counts = useMemo(() => {
    let working = 0;
    let idle = 0;
    for (const a of fleet) {
      if (a.working) working++;
      else idle++;
    }
    return { total: fleet.length, working, idle };
  }, [fleet]);

  const orderedWorking = useMemo(
    () =>
      applySavedOrder(
        fleet.filter((a) => a.working),
        groupOrder.working,
      ),
    [fleet, groupOrder.working],
  );
  const orderedIdle = useMemo(
    () =>
      applySavedOrder(
        fleet.filter((a) => !a.working),
        groupOrder.idle,
      ),
    [fleet, groupOrder.idle],
  );

  const normalizedQuery = searchQuery.trim().toLowerCase();

  const filterAgentsByQuery = useCallback(
    (items: readonly AgentFleetItem[]): AgentFleetItem[] => {
      if (!normalizedQuery) return [...items];
      const out: AgentFleetItem[] = [];
      for (const agent of items) {
        const agentMatches =
          agent.displayName.toLowerCase().includes(normalizedQuery) ||
          agent.defaultName.toLowerCase().includes(normalizedQuery) ||
          agent.id.toLowerCase().includes(normalizedQuery);
        if (agentMatches) {
          out.push(agent);
          continue;
        }
        const matchingTasks = agent.tasks.filter(
          (t) =>
            t.title.toLowerCase().includes(normalizedQuery) || (t.model ?? "").toLowerCase().includes(normalizedQuery),
        );
        if (matchingTasks.length > 0) {
          out.push({
            ...agent,
            tasks: matchingTasks,
            busyTasks: matchingTasks.filter((t) => isBusy(t.status)),
          });
        }
      }
      return out;
    },
    [normalizedQuery],
  );

  const workingAgents = useMemo(
    () => (filter === "idle" ? [] : filterAgentsByQuery(orderedWorking)),
    [orderedWorking, filter, filterAgentsByQuery],
  );
  const idleAgents = useMemo(
    () => (filter === "working" ? [] : filterAgentsByQuery(orderedIdle)),
    [orderedIdle, filter, filterAgentsByQuery],
  );

  const handleReorderGroup = useCallback(
    (group: AgentGroup, draggedId: string, targetId: string, position: "before" | "after") => {
      const currentIds = (group === "working" ? orderedWorking : orderedIdle).map((a) => a.id);
      const nextIds = reorderWithinGroup(currentIds, draggedId, targetId, position);
      setGroupOrder((prev) => {
        const next: AgentGroupOrder = { ...prev, [group]: nextIds };
        saveAgentGroupOrder(next);
        return next;
      });
    },
    [orderedWorking, orderedIdle],
  );

  const handleReorderRef = useRef(handleReorderGroup);
  useEffect(() => {
    handleReorderRef.current = handleReorderGroup;
  }, [handleReorderGroup]);

  useEffect(() => {
    const cleanups: Array<() => void> = [];
    const registerGroup = (el: HTMLDivElement | null, group: AgentGroup) => {
      if (!el) return;
      cleanups.push(
        registerDropTarget(el, {
          accepts(type, data) {
            if (type !== AGENT_CARD_DRAG) return false;
            const parsed = parseAgentDragPayload(data.payload);
            return parsed !== null && parsed.group === group;
          },
          over(data, _x, y) {
            const parsed = parseAgentDragPayload(data.payload);
            if (!parsed || parsed.group !== group) return;
            const hit = findCardDropTarget(el, parsed.id, y);
            setDropTarget((prev) => {
              if (!hit) return prev?.group === group ? null : prev;
              if (prev && prev.group === group && prev.id === hit.id && prev.position === hit.position) return prev;
              return { group, id: hit.id, position: hit.position };
            });
          },
          leave() {
            setDropTarget((prev) => (prev?.group === group ? null : prev));
          },
          drop(data, _x, y) {
            const parsed = parseAgentDragPayload(data.payload);
            setDropTarget(null);
            if (!parsed || parsed.group !== group) return;
            const hit = findCardDropTarget(el, parsed.id, y);
            if (!hit) return;
            handleReorderRef.current(group, parsed.id, hit.id, hit.position);
          },
        }),
      );
    };
    registerGroup(workingListRef.current, "working");
    registerGroup(idleListRef.current, "idle");
    return () => {
      cleanups.forEach((fn) => fn());
    };
  }, [workingAgents.length, idleAgents.length]);

  const thoughtProviderInstalled = providers.some((p) => p.id === THOUGHT_AGENT_PROVIDER && p.installed);

  const commitAgentRename = (agentId: string, defaultName: string) => {
    const trimmed = editingAgentName.trim();
    const next = { ...aliases };
    if (!trimmed || trimmed === defaultName) {
      delete next[agentId];
    } else {
      next[agentId] = trimmed;
    }
    setAliases(next);
    saveAgentAliases(next);
    setEditingAgentId(null);
  };

  const commitTaskRename = async (taskId: string) => {
    const trimmed = editingTaskTitle.trim();
    setEditingTaskId(null);
    if (!trimmed) return;
    try {
      await renameTask(taskId, trimmed);
    } catch (e) {
      void showError(tx("Failed to rename session"), e instanceof Error ? e.message : String(e));
    }
  };

  const resolveProviderProjectRoot = (providerId: string): string | null => {
    if (!projectRoot) return null;
    if (workspaceMembers.length > 0) {
      return getAgentWorkspace(projectRoot, providerId, workspaceMembers) ?? workspaceMembers[0] ?? null;
    }
    // Single-root project: always bind strictly to the opened window's project folder.
    return null;
  };

  const handleLaunchAgent = (providerId: string) => {
    updateDraft({
      provider: providerId,
      config: {},
      projectRoot: resolveProviderProjectRoot(providerId),
    });
    openHome();
  };

  const currentDispatchedWindow = useMemo(() => dispatchedWindows.find((w) => w.current) ?? null, [dispatchedWindows]);
  const multiWindowActive = dispatchedWindows.length > 1;
  const trustedTargetWindows = useMemo(() => dispatchedWindows.filter((w) => w.trusted), [dispatchedWindows]);
  const effectiveSpawnWindow = useMemo(() => {
    if (!multiWindowActive) return "";
    if (spawnWindow && trustedTargetWindows.some((w) => w.window === spawnWindow)) return spawnWindow;
    return currentDispatchedWindow?.window ?? trustedTargetWindows[0]?.window ?? "";
  }, [multiWindowActive, spawnWindow, trustedTargetWindows, currentDispatchedWindow]);

  const remoteDispatchedTasks = useMemo(() => {
    const others = dispatchedTasks.filter((t) => !t.current && t.task.status !== "archived");
    return others.filter((item) => {
      const busy = isBusy(item.task.status);
      if (filter === "working" && !busy) return false;
      if (filter === "idle" && busy) return false;
      if (!normalizedQuery) return true;
      return (
        item.projectName.toLowerCase().includes(normalizedQuery) ||
        item.window.toLowerCase().includes(normalizedQuery) ||
        item.task.title.toLowerCase().includes(normalizedQuery) ||
        item.task.provider.toLowerCase().includes(normalizedQuery) ||
        (item.task.model ?? "").toLowerCase().includes(normalizedQuery)
      );
    });
  }, [dispatchedTasks, filter, normalizedQuery]);

  const relayCandidates = useMemo<RelayTargetOption[]>(() => {
    const currentWin = currentDispatchedWindow?.window ?? null;
    const currentProj = currentDispatchedWindow?.projectName ?? null;
    const out: RelayTargetOption[] = activeTasks.map((task) => ({
      key: encodeRelayKey(currentWin, task.id),
      window: currentWin,
      projectName: currentProj,
      current: true,
      task,
    }));
    const seen = new Set(out.map((item) => item.key));
    for (const dt of dispatchedTasks) {
      if (dt.current || dt.task.status === "archived") continue;
      const key = encodeRelayKey(dt.window, dt.task.id);
      if (seen.has(key)) continue;
      seen.add(key);
      out.push({
        key,
        window: dt.window,
        projectName: dt.projectName,
        current: false,
        task: dt.task,
      });
    }
    return out;
  }, [activeTasks, dispatchedTasks, currentDispatchedWindow]);

  const handleSpawn = async () => {
    const prompt = spawnPrompt.trim();
    if (!prompt || !effectiveSpawnProvider || spawning) return;
    setSpawning(true);
    try {
      const isRemoteTarget =
        multiWindowActive && effectiveSpawnWindow !== "" && effectiveSpawnWindow !== currentDispatchedWindow?.window;
      if (isRemoteTarget) {
        await call(
          commands.agentDispatcherSpawn(effectiveSpawnWindow, {
            provider: effectiveSpawnProvider,
            prompt: { text: prompt, files: [], images: [] },
            instructions: null,
            config: [],
            isolation: "local",
            base: null,
            projectRoot: null,
            mcpOverrides: {},
            skillOverrides: {},
          }),
        );
        setSpawnPrompt("");
        setSpawnOpen(false);
        void refreshDispatcher();
      } else {
        const task = await call(
          commands.agentCreate({
            provider: effectiveSpawnProvider,
            prompt: { text: prompt, files: [], images: [] },
            instructions: null,
            config: [],
            isolation: "local",
            base: null,
            projectRoot: resolveProviderProjectRoot(effectiveSpawnProvider),
            mcpOverrides: {},
            skillOverrides: {},
          }),
        );
        promoteAgent(effectiveSpawnProvider);
        setSpawnPrompt("");
        setSpawnOpen(false);
        openTask(task.id);
        void refreshDispatcher();
      }
    } catch (e) {
      void showError(tx("Failed to start agent"), e instanceof Error ? e.message : String(e));
    } finally {
      setSpawning(false);
    }
  };

  const handleDispatchToTask = async (taskId: string) => {
    const text = dispatchText.trim();
    if (!text || dispatching) return;
    setDispatching(true);
    try {
      const targetTask = tasksMap.get(taskId);
      await call(commands.agentPrompt(taskId, { text, files: [], images: [] }, false));
      if (targetTask) promoteAgent(targetTask.provider);
      setDispatchText("");
      setDispatchTarget(null);
      void refreshDispatcher();
    } catch (e) {
      void showError(tx("Failed to dispatch message"), e instanceof Error ? e.message : String(e));
    } finally {
      setDispatching(false);
    }
  };

  const handleDispatchToRemoteTask = async (targetWindow: string, taskId: string) => {
    const text = dispatchText.trim();
    if (!text || dispatching) return;
    setDispatching(true);
    try {
      await call(commands.agentDispatcherDispatch(targetWindow, taskId, { text, files: [], images: [] }, false));
      setDispatchText("");
      setDispatchTarget(null);
      void refreshDispatcher();
    } catch (e) {
      void showError(tx("Failed to dispatch message"), e instanceof Error ? e.message : String(e));
    } finally {
      setDispatching(false);
    }
  };

  const handleStopRemoteTask = async (targetWindow: string, taskId: string, archive: boolean) => {
    try {
      await call(commands.agentDispatcherStop(targetWindow, taskId, archive));
      void refreshDispatcher();
    } catch (e) {
      void showError(tx("Failed to stop agent"), e instanceof Error ? e.message : String(e));
    }
  };

  const handleDispatchToProvider = async (agent: AgentFleetItem) => {
    const text = dispatchText.trim();
    if (!text || dispatching) return;
    setDispatching(true);
    try {
      const existing = agent.tasks[0];
      if (existing) {
        await call(commands.agentPrompt(existing.id, { text, files: [], images: [] }, false));
        promoteAgent(agent.id);
        openTask(existing.id);
      } else {
        const task = await call(
          commands.agentCreate({
            provider: agent.id,
            prompt: { text, files: [], images: [] },
            instructions: null,
            config: [],
            isolation: "local",
            base: null,
            projectRoot: resolveProviderProjectRoot(agent.id),
            mcpOverrides: {},
            skillOverrides: {},
          }),
        );
        promoteAgent(agent.id);
        openTask(task.id);
      }
      setDispatchText("");
      setDispatchTarget(null);
      void refreshDispatcher();
    } catch (e) {
      void showError(tx("Failed to dispatch message"), e instanceof Error ? e.message : String(e));
    } finally {
      setDispatching(false);
    }
  };

  const handleCopyLastReply = async () => {
    if (!relayFrom) return;
    const src = relayCandidates.find((c) => c.key === relayFrom);
    if (!src || !src.current) return;
    try {
      const entries = await call(commands.agentEntries(src.task.id, null));
      const lastAgent = [...entries].reverse().find((e) => e.type === "agent");
      if (lastAgent && lastAgent.type === "agent" && lastAgent.text.trim()) {
        setRelayMessage(lastAgent.text.trim().slice(0, 2000));
      }
    } catch {
      /* ignore if entries unavailable */
    }
  };

  const handleRelay = async () => {
    const msg = relayMessage.trim();
    if (!relayTo || !msg || relaying) return;
    const fromOption = relayCandidates.find((c) => c.key === relayFrom) ?? null;
    const toOption = relayCandidates.find((c) => c.key === relayTo) ?? null;
    if (!toOption) return;
    const fromLabel = fromOption
      ? `${fromOption.task.title} (${agentDisplayName(fromOption.task.provider)})`
      : "ThoughtWorker";
    setRelaying(true);
    try {
      if (multiWindowActive || !toOption.current || (fromOption && !fromOption.current)) {
        const entry = await call(
          commands.agentDispatcherRelay(
            toOption.window,
            toOption.task.id,
            fromOption?.window ?? null,
            fromOption?.task.id ?? null,
            fromLabel,
            msg,
            false,
          ),
        );
        setDispatcherLog((prev) => [entry, ...prev.filter((x) => x.id !== entry.id).slice(0, 29)]);
      } else {
        const framed = `[Relayed message from ${fromLabel}]\n${msg}`;
        await call(commands.agentPrompt(toOption.task.id, { text: framed, files: [], images: [] }, false));
        promoteAgent(toOption.task.provider);
        const localEntry: DispatchLogEntry = {
          id: `${Date.now()}-${Math.random().toString(36).slice(2, 7)}`,
          kind: "relay",
          fromWindow: currentDispatchedWindow?.window ?? null,
          fromProject: currentDispatchedWindow?.projectName ?? null,
          fromTaskId: fromOption?.task.id ?? null,
          fromLabel: fromOption?.task.title ?? "ThoughtWorker",
          toWindow: currentDispatchedWindow?.window ?? "current",
          toProject: currentDispatchedWindow?.projectName ?? "",
          toTaskId: toOption.task.id,
          toLabel: toOption.task.title,
          preview: msg.slice(0, 140),
          atMs: Date.now(),
        };
        setDispatcherLog((prev) => [localEntry, ...prev.slice(0, 29)]);
      }
      setRelayMessage("");
      void refreshDispatcher();
    } catch (e) {
      void showError(tx("Failed to relay message"), e instanceof Error ? e.message : String(e));
    } finally {
      setRelaying(false);
    }
  };

  const openRelayFrom = (task: AgentTask, sourceWindow: string | null = currentDispatchedWindow?.window ?? null) => {
    const fromKey = encodeRelayKey(sourceWindow, task.id);
    setRelayOpen(true);
    setRelayFrom(fromKey);
    if (!relayTo || relayTo === fromKey) {
      const other = relayCandidates.find((c) => c.key !== fromKey);
      if (other) setRelayTo(other.key);
    }
  };

  const renderAgentCard = (agent: AgentFleetItem, group: AgentGroup) => {
    const isRenamingAgent = editingAgentId === agent.id;
    const isActiveAgent = agent.tasks.some((t) => t.id === docked);
    const hasUnread = agent.tasks.some((t) => unread.has(t.id));
    const providerDispatchKey = `provider:${agent.id}`;
    const isProviderDispatchOpen = dispatchTarget === providerDispatchKey;
    const latestTask = agent.tasks[0] ?? null;
    const isDragging = dragState?.group === group && dragState.id === agent.id;
    const isDropBefore = dropTarget?.group === group && dropTarget.id === agent.id && dropTarget.position === "before";
    const isDropAfter = dropTarget?.group === group && dropTarget.id === agent.id && dropTarget.position === "after";
    const canDrag = !isRenamingAgent && editingTaskId === null;

    const handleOpenAgent = () => {
      if (swallowClickRef.current) {
        swallowClickRef.current = false;
        return;
      }
      if (latestTask) openTask(latestTask.id);
      else handleLaunchAgent(agent.id);
    };

    const handleCardPointerDown = (e: ReactPointerEvent<HTMLDivElement>) => {
      if (!canDrag) return;
      const targetEl = e.target as HTMLElement | null;
      if (targetEl?.closest("input, textarea, select, button")) return;
      startPointerDrag(
        e,
        e.currentTarget,
        { type: AGENT_CARD_DRAG, payload: JSON.stringify({ group, id: agent.id }) },
        {
          always: true,
          onStart: () => {
            clearHover();
            setDragState({ group, id: agent.id });
          },
          onEnd: (dragged) => {
            setDragState(null);
            setDropTarget(null);
            if (dragged) {
              swallowClickRef.current = true;
              window.setTimeout(() => {
                swallowClickRef.current = false;
              }, 0);
            }
          },
        },
      );
    };

    return (
      <div
        key={agent.id}
        data-agent-group={group}
        data-agent-id={agent.id}
        onPointerDown={handleCardPointerDown}
        className={clsx(
          styles.card,
          isActiveAgent && styles.cardActive,
          agent.id === THOUGHT_AGENT_PROVIDER && styles.cardOrchestrator,
          isDragging && styles.cardDragging,
          isDropBefore && styles.cardDropBefore,
          isDropAfter && styles.cardDropAfter,
        )}
      >
        <div className={styles.agentHeader}>
          {!isRenamingAgent && (
            <span className={styles.dragHandle} title={tx("Drag to reorder within group")} aria-hidden="true">
              <svg width="8" height="12" viewBox="0 0 8 12" fill="currentColor">
                <circle cx="2" cy="2" r="1.1" />
                <circle cx="6" cy="2" r="1.1" />
                <circle cx="2" cy="6" r="1.1" />
                <circle cx="6" cy="6" r="1.1" />
                <circle cx="2" cy="10" r="1.1" />
                <circle cx="6" cy="10" r="1.1" />
              </svg>
            </span>
          )}
          {isRenamingAgent ? (
            <div className={styles.renameRow}>
              <Icon name={providerIcon(agent.id)} size={15} label={agent.displayName} />
              <Input
                value={editingAgentName}
                placeholder={agent.defaultName}
                onChange={(e) => setEditingAgentName(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") {
                    e.preventDefault();
                    commitAgentRename(agent.id, agent.defaultName);
                  } else if (e.key === "Escape") {
                    setEditingAgentId(null);
                  }
                }}
              />
              <IconButton
                icon="check"
                size="small"
                title={tx("Save name")}
                onClick={() => commitAgentRename(agent.id, agent.defaultName)}
              />
              <IconButton icon="close" size="small" title={tx("Cancel")} onClick={() => setEditingAgentId(null)} />
            </div>
          ) : (
            <div
              className={styles.agentHeaderMain}
              role="button"
              tabIndex={0}
              onClick={handleOpenAgent}
              onDoubleClick={() => {
                setEditingAgentId(agent.id);
                setEditingAgentName(agent.displayName);
              }}
              onKeyDown={(e) => {
                if (e.key === "Enter" || e.key === " ") {
                  e.preventDefault();
                  handleOpenAgent();
                }
              }}
            >
              <Icon name={providerIcon(agent.id)} size={15} label={agent.displayName} />
              <span
                className={clsx(styles.cardTitle, hasUnread && styles.cardTitleUnread)}
                title={
                  agent.displayName !== agent.defaultName
                    ? `${agent.displayName} (${agent.defaultName})`
                    : agent.displayName
                }
              >
                {agent.displayName}
              </span>
            </div>
          )}
          {!isRenamingAgent && (
            <div className={styles.agentHeaderRight}>
              <span
                className={clsx(styles.agentStatePill, agent.working ? styles.agentStateWorking : styles.agentStateIdle)}
              >
                {agent.working && <Spinner size={9} />}
                {agent.working ? tx("Working") : tx("Idle")}
              </span>
              {latestTask && (
                <span className={styles.agentHeaderAge}>{age(latestTask.updatedMs ?? latestTask.createdMs ?? 0)}</span>
              )}
            </div>
          )}
        </div>

        <div className={styles.agentActionRow}>
          <div className={styles.agentMetaMain}>
            {agent.displayName !== agent.defaultName && (
              <span className={styles.providerTag}>{agent.defaultName}</span>
            )}
            <span className={styles.metaText}>
              {agent.tasks.length === 0
                ? tx("No active sessions")
                : agent.working
                  ? `${agent.busyTasks.length} ${tx("running")} · ${agent.tasks.length} ${tx("sessions")}`
                  : `${agent.tasks.length} ${tx("sessions")}`}
            </span>
          </div>
          {!isRenamingAgent && (
            <div className={styles.sessionActions}>
              <IconButton
                icon="trash"
                size="small"
                disabled={!trusted}
                title={tx("Clear agent sessions & context")}
                onClick={() => {
                  void confirmClearAgent(agent.id, agent.displayName, { allProjects: false }).then((res) => {
                    if (res) void refreshDispatcher();
                  });
                }}
              />
              <IconButton
                icon="edit"
                size="small"
                title={tx("Rename agent")}
                onClick={() => {
                  setEditingAgentId(agent.id);
                  setEditingAgentName(agent.displayName);
                }}
              />
              <IconButton
                icon="send"
                size="small"
                disabled={!trusted}
                title={tx("Send instruction")}
                onClick={() => {
                  setDispatchTarget((cur) => (cur === providerDispatchKey ? null : providerDispatchKey));
                  setDispatchText("");
                }}
              />
              <IconButton
                icon="plus"
                size="small"
                disabled={!trusted}
                title={tx("New session with this agent")}
                onClick={() => handleLaunchAgent(agent.id)}
              />
            </div>
          )}
        </div>

        {isProviderDispatchOpen && (
          <div className={styles.inlineDispatch}>
            <Input
              value={dispatchText}
              onChange={(e) => setDispatchText(e.target.value)}
              placeholder={tx("Send instruction to this agent…")}
              onKeyDown={(e) => {
                if (e.key === "Enter" && !e.shiftKey) {
                  e.preventDefault();
                  void handleDispatchToProvider(agent);
                } else if (e.key === "Escape") {
                  setDispatchTarget(null);
                }
              }}
            />
            <Button
              size="small"
              variant="primary"
              disabled={!dispatchText.trim() || dispatching}
              onClick={() => void handleDispatchToProvider(agent)}
            >
              <T>Send</T>
            </Button>
          </div>
        )}

        {agent.tasks.length > 0 && (
          <div className={styles.sessionList} onScroll={clearHover}>
            {agent.tasks.map((task) => {
              const busy = isBusy(task.status);
              const isTaskActive = docked === task.id;
              const isRenamingTask = editingTaskId === task.id;
              const taskDispatchKey = `task:${task.id}`;
              const isTaskDispatchOpen = dispatchTarget === taskDispatchKey;
              return (
                <div key={task.id}>
                  <div
                    className={clsx(styles.sessionRow, isTaskActive && styles.sessionRowActive)}
                    onMouseEnter={(e) => {
                      if (!isRenamingTask) handleSessionMouseEnter(task, e.currentTarget);
                    }}
                    onMouseLeave={clearHover}
                  >
                    {isRenamingTask ? (
                      <div className={styles.renameRow}>
                        <Input
                          value={editingTaskTitle}
                          onChange={(e) => setEditingTaskTitle(e.target.value)}
                          onKeyDown={(e) => {
                            if (e.key === "Enter") {
                              e.preventDefault();
                              void commitTaskRename(task.id);
                            } else if (e.key === "Escape") {
                              setEditingTaskId(null);
                            }
                          }}
                        />
                        <IconButton
                          icon="check"
                          size="small"
                          title={tx("Save name")}
                          onClick={() => void commitTaskRename(task.id)}
                        />
                        <IconButton
                          icon="close"
                          size="small"
                          title={tx("Cancel")}
                          onClick={() => setEditingTaskId(null)}
                        />
                      </div>
                    ) : (
                      <>
                        <div
                          className={styles.sessionMain}
                          role="button"
                          tabIndex={0}
                          onClick={() => openTask(task.id)}
                          onKeyDown={(e) => {
                            if (e.key === "Enter" || e.key === " ") {
                              e.preventDefault();
                              openTask(task.id);
                            }
                          }}
                        >
                          <StatusDot status={task.status} />
                          <span className={clsx(styles.sessionTitle, unread.has(task.id) && styles.cardTitleUnread)}>
                            {task.title}
                          </span>
                        </div>
                        <div className={styles.sessionActions}>
                          <IconButton
                            icon="edit"
                            size="small"
                            title={tx("Rename session")}
                            onClick={() => {
                              setEditingTaskId(task.id);
                              setEditingTaskTitle(task.title);
                            }}
                          />
                          <IconButton
                            icon="send"
                            size="small"
                            title={tx("Dispatch instruction")}
                            onClick={() => {
                              setDispatchTarget((cur) => (cur === taskDispatchKey ? null : taskDispatchKey));
                              setDispatchText("");
                            }}
                          />
                          {relayCandidates.length > 1 && (
                            <IconButton
                              icon="arrow-right"
                              size="small"
                              title={tx("Relay message from this session")}
                              onClick={() => openRelayFrom(task)}
                            />
                          )}
                          {busy ? (
                            <IconButton
                              icon="stop"
                              size="small"
                              title={tx("Stop agent")}
                              onClick={() => void stopTask(task.id)}
                            />
                          ) : (
                            <IconButton
                              icon="close"
                              size="small"
                              title={tx("Archive session")}
                              onClick={() => void archiveTask(task.id)}
                            />
                          )}
                        </div>
                      </>
                    )}
                  </div>
                  {isTaskDispatchOpen && (
                    <div className={styles.inlineDispatch}>
                      <Input
                        value={dispatchText}
                        onChange={(e) => setDispatchText(e.target.value)}
                        placeholder={tx("Send instruction to this session…")}
                        onKeyDown={(e) => {
                          if (e.key === "Enter" && !e.shiftKey) {
                            e.preventDefault();
                            void handleDispatchToTask(task.id);
                          } else if (e.key === "Escape") {
                            setDispatchTarget(null);
                          }
                        }}
                      />
                      <Button
                        size="small"
                        variant="primary"
                        disabled={!dispatchText.trim() || dispatching}
                        onClick={() => void handleDispatchToTask(task.id)}
                      >
                        <T>Send</T>
                      </Button>
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        )}
      </div>
    );
  };

  if (!loaded) {
    return (
      <div className={styles.loading}>
        <Spinner />
      </div>
    );
  }

  return (
    <div className={styles.panel}>
      {/* Orchestrator hero strip */}
      <div className={styles.hero}>
        <div className={styles.heroInfo}>
          <div className={styles.heroTitleRow}>
            <Icon name="layers" size={15} />
            <span className={styles.heroTitle}>{agentDisplayName(THOUGHT_AGENT_PROVIDER)}</span>
          </div>
          <span className={styles.heroDesc}>
            <T>Plan, dispatch, start/stop & relay across agents</T>
          </span>
        </div>
        <Button
          size="small"
          variant="primary"
          disabled={!trusted || !thoughtProviderInstalled}
          onClick={() => handleLaunchAgent(THOUGHT_AGENT_PROVIDER)}
        >
          <Icon name="plus" size={12} />
          <T>Orchestrate</T>
        </Button>
      </div>

      {/* Cross-window Dispatcher strip (visible when multiple IDE windows are open) */}
      {multiWindowActive && (
        <div className={styles.dispatcherStrip} data-testid="cross-window-dispatcher">
          <div className={styles.dispatcherHeader}>
            <span className={styles.dispatcherHeaderTitle}>
              <Icon name="layers" size={11} />
              <T>Cross-Window Dispatcher</T>
            </span>
            <span className={styles.chipCount}>{dispatchedWindows.length}</span>
          </div>
          <div className={styles.windowChips}>
            {dispatchedWindows.map((win) => (
              <span
                key={win.window}
                className={clsx(
                  styles.windowChip,
                  win.current && styles.windowChipCurrent,
                  !win.trusted && styles.windowChipUntrusted,
                )}
                title={`${win.projectName} (${win.window}) — ${win.projectRoot}`}
              >
                {win.busyTasks > 0 && <Spinner size={9} />}
                <span className={styles.windowChipName}>{win.projectName}</span>
                <span className={styles.windowChipMeta}>
                  {win.current ? tx("Current window") : !win.trusted ? tx("Restricted") : `${win.activeTasks}`}
                </span>
              </span>
            ))}
          </div>
        </div>
      )}

      {/* Toolbar: Working / Idle filters + Spawn / Relay toggles */}
      <div className={styles.toolbar}>
        <div className={styles.filters} role="tablist" aria-label={tx("Filter agents")}>
          {(
            [
              ["all", tx("All"), counts.total],
              ["working", tx("Working"), counts.working],
              ["idle", tx("Idle"), counts.idle],
            ] as const
          ).map(([key, label, count]) => (
            <button
              key={key}
              type="button"
              role="tab"
              aria-selected={filter === key}
              className={clsx(styles.filterChip, filter === key && styles.filterChipActive)}
              onClick={() => setFilter(key)}
            >
              <span>{label}</span>
              <span className={styles.chipCount}>{count}</span>
            </button>
          ))}
        </div>
        <div className={styles.toolbarActions}>
          <Button
            variant="ghost"
            size="small"
            className={clsx(styles.actionPill, spawnOpen && styles.actionPillActive)}
            disabled={!trusted || runnableProviders.length === 0}
            onClick={() => setSpawnOpen((v) => !v)}
          >
            <Icon name="plus" size={11} />
            <T>Spawn</T>
          </Button>
          <Button
            variant="ghost"
            size="small"
            className={clsx(styles.actionPill, relayOpen && styles.actionPillActive)}
            disabled={!trusted || relayCandidates.length < 2}
            onClick={() => {
              setRelayOpen((v) => !v);
              if (!relayFrom && relayCandidates[0]) setRelayFrom(relayCandidates[0].key);
              if (!relayTo && relayCandidates[1]) setRelayTo(relayCandidates[1].key);
            }}
          >
            <Icon name="arrow-right" size={11} />
            <T>Relay</T>
          </Button>
        </div>
      </div>

      {/* Search agents & sessions */}
      <div className={styles.searchBar}>
        <SearchField
          value={searchQuery}
          onChange={setSearchQuery}
          clearable
          placeholder={tx("Search agents or sessions…")}
          aria-label={tx("Search agents or sessions")}
          onKeyDown={(e) => {
            if (e.key === "Escape" && searchQuery) {
              e.preventDefault();
              setSearchQuery("");
            }
          }}
        />
      </div>

      {/* Collapsible Quick Spawn drawer */}
      {spawnOpen && (
        <div className={styles.drawer}>
          {multiWindowActive && trustedTargetWindows.length > 0 && (
            <div className={styles.drawerRow}>
              <Select
                value={effectiveSpawnWindow}
                onChange={setSpawnWindow}
                options={trustedTargetWindows.map((w) => ({
                  value: w.window,
                  label: w.current ? `${w.projectName} (${tx("Current window")})` : `${w.projectName} (${w.window})`,
                }))}
                aria-label={tx("Target window")}
              />
            </div>
          )}
          <div className={styles.drawerRow}>
            <Select
              value={effectiveSpawnProvider}
              onChange={setSpawnProvider}
              options={runnableProviders.map((p) => ({ value: p.id, label: agentDisplayName(p.id) }))}
              aria-label={tx("Select agent provider")}
            />
          </div>
          <div className={styles.drawerRow}>
            <Input
              value={spawnPrompt}
              onChange={(e) => setSpawnPrompt(e.target.value)}
              placeholder={tx("Initial task instruction…")}
              onKeyDown={(e) => {
                if (e.key === "Enter" && !e.shiftKey) {
                  e.preventDefault();
                  void handleSpawn();
                }
              }}
            />
            <Button
              size="small"
              variant="primary"
              disabled={!spawnPrompt.trim() || !effectiveSpawnProvider || spawning}
              onClick={() => void handleSpawn()}
            >
              <T>Start</T>
            </Button>
          </div>
        </div>
      )}

      {/* Collapsible Inter-Agent Relay drawer */}
      {relayOpen && relayCandidates.length >= 2 && (
        <div className={styles.drawer}>
          <div className={styles.relayTargets}>
            <Select
              value={relayFrom}
              onChange={setRelayFrom}
              options={relayCandidates.map((c) => ({
                value: c.key,
                label:
                  multiWindowActive && c.projectName
                    ? `[${c.projectName}] ${c.task.title} (${agentDisplayName(c.task.provider)})`
                    : `${c.task.title} (${agentDisplayName(c.task.provider)})`,
              }))}
              aria-label={tx("From agent")}
            />
            <Icon name="arrow-right" size={12} />
            <Select
              value={relayTo}
              onChange={setRelayTo}
              options={relayCandidates.map((c) => ({
                value: c.key,
                label:
                  multiWindowActive && c.projectName
                    ? `[${c.projectName}] ${c.task.title} (${agentDisplayName(c.task.provider)})`
                    : `${c.task.title} (${agentDisplayName(c.task.provider)})`,
              }))}
              aria-label={tx("To agent")}
            />
          </div>
          <div className={styles.drawerRow}>
            <Input
              value={relayMessage}
              onChange={(e) => setRelayMessage(e.target.value)}
              placeholder={tx("Message to relay between agents…")}
              onKeyDown={(e) => {
                if (e.key === "Enter" && !e.shiftKey) {
                  e.preventDefault();
                  void handleRelay();
                }
              }}
            />
            <Button
              size="small"
              onClick={() => void handleCopyLastReply()}
              disabled={!relayFrom || !relayCandidates.find((c) => c.key === relayFrom)?.current}
            >
              <T>Last Reply</T>
            </Button>
            <Button
              size="small"
              variant="primary"
              disabled={!relayTo || !relayMessage.trim() || relaying}
              onClick={() => void handleRelay()}
            >
              <T>Relay</T>
            </Button>
          </div>
        </div>
      )}

      {/* Agent Fleet: Working & Idle */}
      <div className={styles.body}>
        {workingAgents.length === 0 && idleAgents.length === 0 ? (
          normalizedQuery ? (
            <EmptyState
              title={tx("No matching agents or sessions")}
              actions={
                <Button size="small" variant="secondary" onClick={() => setSearchQuery("")}>
                  <T>Clear search</T>
                </Button>
              }
            >
              <T>Try a different agent name or session title.</T>
            </EmptyState>
          ) : (
            <EmptyState title={tx("No agents available")}>
              <T>Install or configure an agent in Settings › Agents › Agent Setup to get started.</T>
            </EmptyState>
          )
        ) : (
          <>
            {workingAgents.length > 0 && (
              <div className={styles.section} data-testid="agent-group-working">
                <div className={styles.sectionHeader}>
                  <T>Working</T>
                  <span className={styles.chipCount}>{workingAgents.length}</span>
                </div>
                <div ref={workingListRef} className={styles.cardList}>
                  {workingAgents.map((a) => renderAgentCard(a, "working"))}
                </div>
              </div>
            )}
            {idleAgents.length > 0 && (
              <div className={styles.section} data-testid="agent-group-idle">
                <div className={styles.sectionHeader}>
                  <T>Idle</T>
                  <span className={styles.chipCount}>{idleAgents.length}</span>
                </div>
                <div ref={idleListRef} className={styles.cardList}>
                  {idleAgents.map((a) => renderAgentCard(a, "idle"))}
                </div>
              </div>
            )}
          </>
        )}

        {/* Cross-window agents in other open IDE windows */}
        {remoteDispatchedTasks.length > 0 && (
          <div className={styles.section} data-testid="cross-window-agents">
            <div className={styles.sectionHeader}>
              <T>Cross-Window Agents</T>
              <span className={styles.chipCount}>{remoteDispatchedTasks.length}</span>
            </div>
            <div className={styles.cardList}>
              {remoteDispatchedTasks.map((item) => {
                const { task } = item;
                const busy = isBusy(task.status);
                const remoteDispatchKey = `remote:${item.window}::${task.id}`;
                const isRemoteDispatchOpen = dispatchTarget === remoteDispatchKey;
                const winTrusted = dispatchedWindows.find((w) => w.window === item.window)?.trusted ?? true;
                return (
                  <div key={`${item.window}:${task.id}`} className={styles.card}>
                    <div className={styles.sessionRow}>
                      <div className={styles.sessionMain}>
                        <StatusDot status={task.status} />
                        <Icon name={providerIcon(task.provider)} size={13} label={agentDisplayName(task.provider)} />
                        <span
                          className={styles.sessionTitle}
                          title={`${task.title} (${agentDisplayName(task.provider)})`}
                        >
                          {task.title}
                        </span>
                        <span className={styles.remoteWindowBadge} title={String(item.projectRoot)}>
                          {item.projectName}
                        </span>
                      </div>
                      <div className={styles.sessionActions}>
                        <IconButton
                          icon="send"
                          size="small"
                          disabled={!trusted || !winTrusted}
                          title={tx("Dispatch instruction")}
                          onClick={() => {
                            setDispatchTarget((cur) => (cur === remoteDispatchKey ? null : remoteDispatchKey));
                            setDispatchText("");
                          }}
                        />
                        {relayCandidates.length > 1 && (
                          <IconButton
                            icon="arrow-right"
                            size="small"
                            disabled={!trusted}
                            title={tx("Relay message from this session")}
                            onClick={() => openRelayFrom(task, item.window)}
                          />
                        )}
                        {busy ? (
                          <IconButton
                            icon="stop"
                            size="small"
                            disabled={!trusted}
                            title={tx("Stop agent")}
                            onClick={() => void handleStopRemoteTask(item.window, task.id, false)}
                          />
                        ) : (
                          <IconButton
                            icon="close"
                            size="small"
                            disabled={!trusted}
                            title={tx("Archive session")}
                            onClick={() => void handleStopRemoteTask(item.window, task.id, true)}
                          />
                        )}
                      </div>
                    </div>
                    {isRemoteDispatchOpen && (
                      <div className={styles.inlineDispatch}>
                        <Input
                          value={dispatchText}
                          onChange={(e) => setDispatchText(e.target.value)}
                          placeholder={tx("Send instruction to this remote session…")}
                          onKeyDown={(e) => {
                            if (e.key === "Enter" && !e.shiftKey) {
                              e.preventDefault();
                              void handleDispatchToRemoteTask(item.window, task.id);
                            } else if (e.key === "Escape") {
                              setDispatchTarget(null);
                            }
                          }}
                        />
                        <Button
                          size="small"
                          variant="primary"
                          disabled={!dispatchText.trim() || dispatching}
                          onClick={() => void handleDispatchToRemoteTask(item.window, task.id)}
                        >
                          <T>Send</T>
                        </Button>
                      </div>
                    )}
                  </div>
                );
              })}
            </div>
          </div>
        )}

        {/* Cross-window dispatch & relay timeline */}
        {dispatcherLog.length > 0 && (
          <div className={styles.section} data-testid="dispatcher-log">
            <div className={styles.sectionHeader}>
              <T>Dispatch & Relay Log</T>
              <span className={styles.chipCount}>{dispatcherLog.length}</span>
            </div>
            <div className={styles.relayList}>
              {dispatcherLog.map((r) => {
                const isLocalTo = currentDispatchedWindow?.window === r.toWindow || tasksMap.has(r.toTaskId);
                const isLocalFrom =
                  !!r.fromTaskId && (currentDispatchedWindow?.window === r.fromWindow || tasksMap.has(r.fromTaskId));
                return (
                  <div key={r.id} className={styles.relayItem}>
                    <div className={styles.relayItemHeader}>
                      <span className={styles.dispatchKindBadge}>{r.kind}</span>
                      <button
                        type="button"
                        className={styles.relayLink}
                        onClick={() => isLocalFrom && r.fromTaskId && openTask(r.fromTaskId)}
                      >
                        {r.fromLabel}
                      </button>
                      <Icon name="arrow-right" size={11} />
                      <button
                        type="button"
                        className={styles.relayLink}
                        onClick={() => isLocalTo && openTask(r.toTaskId)}
                      >
                        {r.toProject && multiWindowActive ? `[${r.toProject}] ${r.toLabel}` : r.toLabel}
                      </button>
                      <span className={styles.metaAge}>{age(r.atMs ?? 0)}</span>
                    </div>
                    <div className={styles.relayPreview}>{r.preview}</div>
                  </div>
                );
              })}
            </div>
          </div>
        )}
      </div>

      {hoveredSession &&
        typeof document !== "undefined" &&
        (() => {
          const { task, rect, summary } = hoveredSession;
          const pos = computeTooltipPosition(rect);
          const createdTs = task.createdMs ?? task.updatedMs;
          const summaryText = task.error?.trim() || summary || task.title;
          return createPortal(
            <div className={styles.sessionHoverCard} style={{ left: pos.left, top: pos.top }} role="tooltip">
              <div className={styles.sessionHoverHeader}>
                <StatusDot status={task.status} />
                <span className={styles.sessionHoverTitle}>{task.title}</span>
              </div>
              <div className={styles.sessionHoverMeta}>
                <span>
                  <T>Created</T>: {formatCreatedTime(createdTs)}
                  {createdTs ? ` (${age(createdTs)})` : ""}
                </span>
                {task.model && <span className={styles.sessionHoverBadge}>{task.model}</span>}
              </div>
              <div className={clsx(styles.sessionHoverSummary, task.error && styles.sessionHoverError)}>
                {summaryText}
              </div>
            </div>,
            document.body,
          );
        })()}
    </div>
  );
}
