/**
 * ThoughtWorks Cross-Window Tiered Shared Memory Explorer (dedicated `memory.duckdb`).
 *
 * Supports two complementary modes:
 * 1. Tiered List Management: filter by tier (L1/L2/L3), project, origin, author, and tag;
 *    inspect anti-overfitting boundaries, confidence, evidence counts, primary source literature,
 *    and upstream/downstream lineage; create/edit/delete memories directly in DuckDB.
 * 2. Cross-Tier Inference Chain (`InferenceChain` from DishUI): interactive 4-column
 *    forward/backward/bidirectional lineage explorer connecting Primary Sources -> L1 -> L2 -> L3.
 */
import { useCallback, useEffect, useMemo, useState } from "react";
import clsx from "clsx";
import type {
  MemoryOrigin,
  MemorySaveMeta,
  MemoryTier,
  ThoughtMemoryItem,
  WeightedMemorySearchResult,
} from "@/bindings";
import {
  Button,
  Dialog,
  EmptyState,
  Icon,
  IconButton,
  InferenceChain,
  Input,
  Select,
  Spinner,
} from "dishui/host";
import { T } from "@/platform/i18n/T";
import { useTx } from "@/platform/i18n";
import { call, commands, onIdeEvent } from "@/platform/ipc";
import { useProject } from "@/platform/project";
import { copyText } from "@/ui";
import { Markdown } from "./Markdown";
import { age, providerIcon } from "./model";
import { buildMemoryChainModel, memoryNodeId, normalizeTier } from "./memoryLineageGraph";
import { useAgents } from "./store";
import styles from "./ThoughtMemoryExplorer.module.css";

const GLOBAL_PROJECT_KEY = "__global__";
const COLLAPSED_TAG_LIMIT = 6;
const COMPACT_COLLAPSED_TAG_LIMIT = 4;
const TAG_SEARCH_THRESHOLD = 10;
const MAX_CARD_TAGS = 3;

type OriginFilter = "all" | MemoryOrigin;
type TierFilter = "all" | MemoryTier;
type ViewMode = "list" | "chain";

function formatTimestamp(ms: number | null | undefined): string {
  if (!ms || !Number.isFinite(ms)) return "—";
  const d = new Date(ms);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
}

function formatAge(ms: number | null | undefined): string {
  return ms != null && Number.isFinite(ms) ? age(ms) : "—";
}

function itemTags(item: ThoughtMemoryItem): string[] {
  return item.tags ?? [];
}

function itemOrigin(item: ThoughtMemoryItem): MemoryOrigin {
  return item.origin === "manual" ? "manual" : "auto";
}

function itemTier(item: ThoughtMemoryItem): MemoryTier {
  return normalizeTier(item.tier);
}

function itemAuthor(item: ThoughtMemoryItem): string {
  const raw = item.author?.trim();
  if (raw) return raw;
  return itemOrigin(item) === "manual" ? "user" : "thought-agent";
}

function itemProjectKey(item: ThoughtMemoryItem): string {
  return item.projectKey?.trim() || "";
}

function itemProjectName(item: ThoughtMemoryItem): string {
  if (itemProjectKey(item) === GLOBAL_PROJECT_KEY) return "Global";
  return item.projectName?.trim() || "Project";
}

function itemUid(item: ThoughtMemoryItem): string {
  return `${itemProjectKey(item)}::${item.key}`;
}

function normalizeRoot(path: string | null | undefined): string {
  return (path ?? "").replace(/[\\/]+$/, "");
}

function parseTags(raw: string): string[] {
  return raw
    .split(/[,，\n]/)
    .map((t) => t.trim())
    .filter((t, i, arr) => t.length > 0 && arr.indexOf(t) === i);
}

function tierBadgeClass(tier: MemoryTier): string | undefined {
  if (tier === "l3") return styles.tierL3;
  if (tier === "l2") return styles.tierL2;
  return styles.tierL1;
}

function tierDisplayLabel(tier: MemoryTier): string {
  return tier.toUpperCase();
}

interface EditorDraft {
  mode: "create" | "edit";
  originalKey: string | null;
  key: string;
  tagsText: string;
  content: string;
  origin: MemoryOrigin;
  author: string;
  tier: MemoryTier;
  confidenceText: string;
  generalizability: string;
  parentKeysText: string;
  /** `"current"`, `"__global__"`, or an explicit project root path when editing another project's memory. */
  targetProject: string;
  targetProjectLabel: string | null;
  existingSourceRefs: ThoughtMemoryItem["sourceRefs"];
  existingEvidenceCount: number;
}

export function ThoughtMemoryExplorer({
  compact = false,
  initialViewMode = "list",
}: {
  compact?: boolean;
  initialViewMode?: ViewMode;
}) {
  const tx = useTx();
  const project = useProject((s) => s.project);
  const projectRoot = project?.root ?? null;
  const currentProjectName = project?.displayName || project?.name || null;
  const providers = useAgents((s) => s.providers);

  const [items, setItems] = useState<ThoughtMemoryItem[]>([]);
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [viewMode, setViewMode] = useState<ViewMode>(initialViewMode);
  const [query, setQuery] = useState("");
  const [weightedSearch, setWeightedSearch] = useState<WeightedMemorySearchResult | null>(null);
  const [tierFilter, setTierFilter] = useState<TierFilter>("all");
  const [projectFilter, setProjectFilter] = useState<string>("all");
  const [originFilter, setOriginFilter] = useState<OriginFilter>("all");
  const [authorFilter, setAuthorFilter] = useState<string | null>(null);
  const [activeTag, setActiveTag] = useState<string | null>(null);
  const [tagsExpanded, setTagsExpanded] = useState(false);
  const [tagSearch, setTagSearch] = useState("");
  const [selectedUid, setSelectedUid] = useState<string | null>(null);
  const [detailDialogUid, setDetailDialogUid] = useState<string | null>(null);
  const [copiedKey, setCopiedKey] = useState<string | null>(null);
  const [selectedChainNodeId, setSelectedChainNodeId] = useState<string | null>(null);
  const [chainFloatingOpen, setChainFloatingOpen] = useState(false);
  const [draft, setDraft] = useState<EditorDraft | null>(null);

  useEffect(() => {
    if (!chainFloatingOpen) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.stopPropagation();
        setChainFloatingOpen(false);
      }
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [chainFloatingOpen]);

  const isCurrentProject = useCallback(
    (item: ThoughtMemoryItem) => {
      if (!projectRoot) return false;
      const root = normalizeRoot(projectRoot);
      return Boolean(root && normalizeRoot(item.projectRoot) === root);
    },
    [projectRoot],
  );

  const authorDisplayName = useCallback(
    (author: string) => {
      const lower = author.toLowerCase();
      if (lower === "user" || lower === "human") return tx("Manual");
      const matched = providers.find((p) => p.id.toLowerCase() === lower || p.name.toLowerCase() === lower);
      if (matched) return matched.name;
      if (lower === "thought-agent" || lower === "thoughtworker") return "ThoughtWorker";
      if (lower === "thought-reverie" || lower === "thoughtreverie") return "ThoughtReverie";
      return author;
    },
    [providers, tx],
  );

  const load = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const list = await call(commands.thoughtAgentMemoryList(true));
      setItems(list);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    let alive = true;
    const sync = () => {
      void call(commands.thoughtAgentMemoryList(true))
        .then((list) => {
          if (!alive) return;
          setItems(list);
          setError(null);
        })
        .catch((e: unknown) => {
          if (!alive) return;
          setError(e instanceof Error ? e.message : String(e));
        })
        .finally(() => {
          if (alive) setLoading(false);
        });
    };
    sync();
    const unlisten = onIdeEvent("memoryChanged", sync);
    const onFocus = () => sync();
    window.addEventListener("focus", onFocus);
    return () => {
      alive = false;
      unlisten();
      window.removeEventListener("focus", onFocus);
    };
  }, [projectRoot]);

  // Run adaptive intent-weighted search in DuckDB when a search query is typed.
  useEffect(() => {
    const q = query.trim();
    if (!q || typeof commands.thoughtAgentMemorySearch !== "function") {
      return;
    }
    let alive = true;
    const timer = window.setTimeout(() => {
      void call(
        commands.thoughtAgentMemorySearch(
          q,
          tierFilter === "all" ? null : tierFilter,
          projectFilter === "all" ? null : projectFilter,
          true,
          80,
        ),
      )
        .then((res) => {
          if (alive) setWeightedSearch(res);
        })
        .catch(() => {
          if (alive) setWeightedSearch(null);
        });
    }, 140);
    return () => {
      alive = false;
      window.clearTimeout(timer);
    };
  }, [query, tierFilter, projectFilter]);

  const tierCounts = useMemo(() => {
    let l1 = 0;
    let l2 = 0;
    let l3 = 0;
    for (const item of items) {
      const t = itemTier(item);
      if (t === "l3") l3++;
      else if (t === "l2") l2++;
      else l1++;
    }
    return { all: items.length, l1, l2, l3 };
  }, [items]);

  const projectGroups = useMemo(() => {
    const map = new Map<string, { key: string; name: string; count: number; current: boolean; global: boolean }>();
    for (const item of items) {
      const pk = itemProjectKey(item) || "__default__";
      const cur = map.get(pk);
      if (cur) {
        cur.count += 1;
      } else {
        map.set(pk, {
          key: pk,
          name: itemProjectName(item),
          count: 1,
          current: isCurrentProject(item),
          global: pk === GLOBAL_PROJECT_KEY,
        });
      }
    }
    return [...map.values()].sort((a, b) => {
      if (a.current !== b.current) return a.current ? -1 : 1;
      if (a.global !== b.global) return a.global ? -1 : 1;
      return b.count - a.count || a.name.localeCompare(b.name);
    });
  }, [items, isCurrentProject]);

  const originCounts = useMemo(() => {
    let manual = 0;
    let auto = 0;
    for (const item of items) {
      if (itemOrigin(item) === "manual") manual++;
      else auto++;
    }
    return { all: items.length, manual, auto };
  }, [items]);

  const allAuthors = useMemo(() => {
    const counts = new Map<string, number>();
    for (const item of items) {
      const a = itemAuthor(item);
      counts.set(a, (counts.get(a) ?? 0) + 1);
    }
    return [...counts.entries()].sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]));
  }, [items]);

  const scopedItems = useMemo(() => {
    return items.filter((item) => {
      const pk = itemProjectKey(item) || "__default__";
      const origin = itemOrigin(item);
      const author = itemAuthor(item);
      const tier = itemTier(item);
      if (tierFilter !== "all" && tier !== tierFilter) return false;
      if (projectFilter !== "all" && pk !== projectFilter) return false;
      if (originFilter !== "all" && origin !== originFilter) return false;
      if (authorFilter && author.toLowerCase() !== authorFilter.toLowerCase()) return false;
      return true;
    });
  }, [items, tierFilter, projectFilter, originFilter, authorFilter]);

  // Chain mode uses project/origin/author scope WITHOUT tier filter so all L1/L2/L3 links remain visible.
  const chainScopedItems = useMemo(() => {
    return items.filter((item) => {
      const pk = itemProjectKey(item) || "__default__";
      const origin = itemOrigin(item);
      const author = itemAuthor(item);
      if (projectFilter !== "all" && pk !== projectFilter) return false;
      if (originFilter !== "all" && origin !== originFilter) return false;
      if (authorFilter && author.toLowerCase() !== authorFilter.toLowerCase()) return false;
      return true;
    });
  }, [items, projectFilter, originFilter, authorFilter]);

  const allTags = useMemo(() => {
    const counts = new Map<string, number>();
    for (const item of scopedItems) {
      for (const tag of itemTags(item)) {
        counts.set(tag, (counts.get(tag) ?? 0) + 1);
      }
    }
    return [...counts.entries()].sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]));
  }, [scopedItems]);

  const collapsedTagLimit = compact ? COMPACT_COLLAPSED_TAG_LIMIT : COLLAPSED_TAG_LIMIT;

  const { visibleTags, hiddenTagCount } = useMemo(() => {
    const q = tagSearch.trim().toLowerCase();
    if (tagsExpanded) {
      const matched = q ? allTags.filter(([tag]) => tag.toLowerCase().includes(q)) : allTags;
      return { visibleTags: matched, hiddenTagCount: 0 };
    }
    const top = allTags.slice(0, collapsedTagLimit);
    if (activeTag && !top.some(([tag]) => tag === activeTag)) {
      const activeEntry = allTags.find(([tag]) => tag === activeTag);
      if (activeEntry) {
        return {
          visibleTags: [...top.slice(0, Math.max(0, collapsedTagLimit - 1)), activeEntry],
          hiddenTagCount: Math.max(0, allTags.length - collapsedTagLimit),
        };
      }
    }
    return {
      visibleTags: top,
      hiddenTagCount: Math.max(0, allTags.length - top.length),
    };
  }, [activeTag, allTags, collapsedTagLimit, tagSearch, tagsExpanded]);

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    const base = q && weightedSearch ? weightedSearch.items : scopedItems;
    return base.filter((item) => {
      const pk = itemProjectKey(item) || "__default__";
      if (tierFilter !== "all" && itemTier(item) !== tierFilter) return false;
      if (projectFilter !== "all" && pk !== projectFilter) return false;
      if (originFilter !== "all" && itemOrigin(item) !== originFilter) return false;
      if (authorFilter && itemAuthor(item).toLowerCase() !== authorFilter.toLowerCase()) return false;
      if (activeTag && !itemTags(item).some((t) => t.toLowerCase() === activeTag.toLowerCase())) {
        return false;
      }
      if (!q || weightedSearch) return true;
      return (
        item.key.toLowerCase().includes(q) ||
        item.content.toLowerCase().includes(q) ||
        itemProjectName(item).toLowerCase().includes(q) ||
        itemAuthor(item).toLowerCase().includes(q) ||
        (item.generalizability ?? "").toLowerCase().includes(q) ||
        itemTags(item).some((t) => t.toLowerCase().includes(q))
      );
    });
  }, [scopedItems, weightedSearch, query, tierFilter, projectFilter, originFilter, authorFilter, activeTag]);

  const selectedItem = useMemo(
    () => filtered.find((i) => itemUid(i) === selectedUid) ?? filtered[0] ?? null,
    [filtered, selectedUid],
  );

  const detailDialogItem = useMemo(
    () => (detailDialogUid ? items.find((i) => itemUid(i) === detailDialogUid) ?? null : null),
    [items, detailDialogUid],
  );

  const childrenOf = useCallback(
    (target: ThoughtMemoryItem | null) => {
      if (!target) return [];
      const targetKey = target.key.toLowerCase();
      const targetPk = itemProjectKey(target);
      return items.filter((candidate) =>
        (candidate.parentRefs ?? []).some(
          (p) =>
            (p.key ?? "").toLowerCase() === targetKey &&
            (!p.projectKey || p.projectKey === targetPk),
        ),
      );
    },
    [items],
  );

  // Downstream children referencing `selectedItem` via `parentRefs`.
  const derivedChildren = useMemo(() => childrenOf(selectedItem), [childrenOf, selectedItem]);
  const detailDialogChildren = useMemo(() => childrenOf(detailDialogItem), [childrenOf, detailDialogItem]);

  const handleCopyContent = useCallback((item: ThoughtMemoryItem) => {
    void copyText(item.content).then(() => {
      const uid = itemUid(item);
      setCopiedKey(uid);
      window.setTimeout(() => {
        setCopiedKey((cur) => (cur === uid ? null : cur));
      }, 1500);
    });
  }, []);

  const chainModel = useMemo(
    () => buildMemoryChainModel(chainScopedItems, tx),
    [chainScopedItems, tx],
  );

  const jumpToMemory = useCallback(
    (targetKey: string, targetProjectKey?: string) => {
      const match =
        items.find(
          (i) =>
            i.key.toLowerCase() === targetKey.toLowerCase() &&
            (!targetProjectKey || itemProjectKey(i) === targetProjectKey),
        ) ?? items.find((i) => i.key.toLowerCase() === targetKey.toLowerCase());
      if (!match) return;
      setTierFilter("all");
      setProjectFilter("all");
      setOriginFilter("all");
      setAuthorFilter(null);
      setActiveTag(null);
      setQuery("");
      setDraft(null);
      setSelectedUid(itemUid(match));
      setViewMode("list");
    },
    [items],
  );

  const startCreate = () => {
    setDraft({
      mode: "create",
      originalKey: null,
      key: "",
      tagsText: "",
      content: "",
      origin: "manual",
      author: "user",
      tier: tierFilter === "all" ? "l1" : tierFilter,
      confidenceText: "0.85",
      generalizability: "",
      parentKeysText: "",
      targetProject: "current",
      targetProjectLabel: null,
      existingSourceRefs: [],
      existingEvidenceCount: 1,
    });
    setError(null);
  };

  const startEdit = (item: ThoughtMemoryItem) => {
    const pk = itemProjectKey(item);
    const targetProject =
      pk === GLOBAL_PROJECT_KEY
        ? GLOBAL_PROJECT_KEY
        : isCurrentProject(item)
          ? "current"
          : item.projectRoot?.trim() || pk || "current";
    setDraft({
      mode: "edit",
      originalKey: item.key,
      key: item.key,
      tagsText: itemTags(item).join(", "),
      content: item.content,
      origin: itemOrigin(item),
      author: itemAuthor(item),
      tier: itemTier(item),
      confidenceText: String(Number((item.confidence ?? 0.75).toFixed(2))),
      generalizability: item.generalizability ?? "",
      parentKeysText: (item.parentRefs ?? []).map((p) => p.key).join(", "),
      targetProject,
      targetProjectLabel:
        targetProject !== "current" && targetProject !== GLOBAL_PROJECT_KEY
          ? itemProjectName(item)
          : null,
      existingSourceRefs: item.sourceRefs ?? [],
      existingEvidenceCount: item.evidenceCount ?? 1,
    });
    setSelectedUid(itemUid(item));
    setDetailDialogUid(null);
    setViewMode("list");
    setError(null);
  };

  const handleSave = async () => {
    if (!draft) return;
    const key = draft.key.trim();
    const content = draft.content.trim();
    if (!key || !content) {
      setError(tx("Key and content are required."));
      return;
    }
    setSaving(true);
    setError(null);
    try {
      const targetArg = draft.targetProject === "current" ? null : draft.targetProject;
      const parsedConf = Number.parseFloat(draft.confidenceText);
      const parentKeys = parseTags(draft.parentKeysText);
      const parentTier = draft.tier === "l3" ? "l2" : "l1";
      const meta: MemorySaveMeta = {
        tier: draft.tier,
        confidence: Number.isFinite(parsedConf) ? Math.min(1, Math.max(0.05, parsedConf)) : 0.75,
        evidenceCount: Math.max(draft.existingEvidenceCount, parentKeys.length, 1),
        generalizability: draft.generalizability.trim() || null,
        sourceRefs: draft.existingSourceRefs ?? [],
        parentRefs: parentKeys.map((pk) => ({
          projectKey: "",
          key: pk,
          tier: parentTier,
          relation: draft.tier === "l3" ? "abstracted_from" : "distilled_from",
          weight: 1,
        })),
        distilledMs: null,
      };
      const saved = await call(
        commands.thoughtAgentMemorySave(
          key,
          content,
          parseTags(draft.tagsText),
          draft.originalKey,
          draft.origin,
          draft.author.trim() || null,
          targetArg,
          meta,
        ),
      );
      await load();
      setSelectedUid(itemUid(saved));
      setDraft(null);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setSaving(false);
    }
  };

  const handleDelete = async (item: ThoughtMemoryItem) => {
    setSaving(true);
    setError(null);
    try {
      await call(commands.thoughtAgentMemoryDelete(item.key, itemProjectKey(item) || null));
      if (selectedUid === itemUid(item)) setSelectedUid(null);
      if (detailDialogUid === itemUid(item)) setDetailDialogUid(null);
      if (draft?.originalKey === item.key) setDraft(null);
      await load();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setSaving(false);
    }
  };

  const renderProvenance = (item: ThoughtMemoryItem) => {
    const tier = itemTier(item);
    const origin = itemOrigin(item);
    const author = itemAuthor(item);
    const isHuman = author.toLowerCase() === "user" || author.toLowerCase() === "human";
    const isGlobal = itemProjectKey(item) === GLOBAL_PROJECT_KEY;
    const isCurrent = isCurrentProject(item);
    const projectLabel = isGlobal ? tx("Global") : itemProjectName(item);
    const confPct = Math.round((item.confidence ?? 0.75) * 100);
    return (
      <div className={styles.provenanceRow}>
        <span className={clsx(styles.tierBadge, tierBadgeClass(tier))}>{tierDisplayLabel(tier)}</span>
        <span className={styles.confPill} title={tx("Confidence & corroborating evidence")}>
          {confPct}%{(item.evidenceCount ?? 1) > 1 ? ` · ${item.evidenceCount}ev` : ""}
        </span>
        <span
          className={clsx(
            styles.projectBadge,
            isCurrent && styles.projectBadgeCurrent,
            isGlobal && styles.projectBadgeGlobal,
          )}
          title={item.projectRoot || projectLabel}
        >
          <Icon name={isGlobal ? "layers" : "folder"} size={10} />
          <span>{projectLabel}</span>
        </span>
        <span
          className={clsx(
            styles.originBadge,
            origin === "manual" ? styles.originManual : styles.originAuto,
          )}
        >
          {origin === "manual" ? tx("Manual") : tx("Auto")}
        </span>
        <span className={styles.authorBadge} title={author}>
          {!isHuman && <Icon name={providerIcon(author)} size={11} label={authorDisplayName(author)} />}
          <span>{authorDisplayName(author)}</span>
        </span>
      </div>
    );
  };

  const scopeOptions = useMemo(() => {
    const opts: Array<{ value: string; label: string }> = [
      {
        value: "current",
        label: currentProjectName ? `${currentProjectName} (${tx("Current Project")})` : tx("Current Project"),
      },
      { value: GLOBAL_PROJECT_KEY, label: tx("Global") },
    ];
    if (
      draft &&
      draft.targetProject !== "current" &&
      draft.targetProject !== GLOBAL_PROJECT_KEY
    ) {
      opts.unshift({
        value: draft.targetProject,
        label: draft.targetProjectLabel ?? draft.targetProject,
      });
    }
    return opts;
  }, [currentProjectName, draft, tx]);

  return (
    <div className={clsx(styles.root, compact && styles.compact)}>
      <div className={styles.toolbar}>
        <div className={styles.searchWrap}>
          <Input
            className={styles.fullWidth}
            value={query}
            placeholder={tx("Adaptive weighted search across L1/L2/L3 memories…")}
            onChange={(e) => setQuery(e.target.value)}
          />
        </div>
        <div className={styles.toolbarActions}>
          <div className={styles.viewSwitch} role="group" aria-label={tx("Memory view mode")}>
            <button
              type="button"
              className={clsx(styles.viewBtn, viewMode === "list" && styles.viewBtnActive)}
              aria-pressed={viewMode === "list"}
              onClick={() => setViewMode("list")}
            >
              <T>Tiered List</T>
            </button>
            <button
              type="button"
              className={clsx(styles.viewBtn, viewMode === "chain" && styles.viewBtnActive)}
              aria-pressed={viewMode === "chain"}
              onClick={() => setViewMode("chain")}
            >
              <T>Inference Chain</T>
            </button>
          </div>
          <Button size="small" variant="primary" onClick={startCreate} disabled={saving}>
            <Icon name="add" size={12} />
            <span>
              <T>New Memory</T>
            </span>
          </Button>
          <IconButton
            icon="refresh"
            size="small"
            title={tx("Refresh memories")}
            disabled={loading}
            onClick={() => void load()}
          />
        </div>
      </div>

      {/* Tier filter pills (L1 / L2 / L3) */}
      {items.length > 0 && viewMode === "list" && (
        <div className={styles.filterRow} data-testid="memory-tier-filters">
          {(
            [
              ["all", tx("All Tiers"), tierCounts.all],
              ["l1", tx("L1 Surface"), tierCounts.l1],
              ["l2", tx("L2 Patterns"), tierCounts.l2],
              ["l3", tx("L3 Principles"), tierCounts.l3],
            ] as const
          ).map(([key, label, count]) => (
            <button
              key={key}
              type="button"
              className={clsx(styles.tagPill, tierFilter === key && styles.tagPillActive)}
              onClick={() => setTierFilter(key)}
            >
              {label} ({count})
            </button>
          ))}
        </div>
      )}

      {/* Adaptive weighting indicator when searching */}
      {weightedSearch && query.trim() && viewMode === "list" && (
        <div className={styles.intentBanner} data-testid="memory-adaptive-weights">
          <span>
            {tx("Adaptive recall intent")}: <strong>{weightedSearch.intent}</strong>
          </span>
          <span>
            L1 {(weightedSearch.weightL1 ?? 1).toFixed(2)}× · L2 {(weightedSearch.weightL2 ?? 1).toFixed(2)}× · L3{" "}
            {(weightedSearch.weightL3 ?? 1).toFixed(2)}×
          </span>
        </div>
      )}

      {/* Project filter row */}
      {projectGroups.length > 1 && (
        <div className={styles.filterRow} data-testid="memory-project-filters">
          <button
            type="button"
            className={clsx(styles.tagPill, projectFilter === "all" && styles.tagPillActive)}
            onClick={() => setProjectFilter("all")}
          >
            {tx("All Projects")} ({items.length})
          </button>
          {projectGroups.map((pg) => (
            <button
              key={`proj:${pg.key}`}
              type="button"
              className={clsx(styles.tagPill, projectFilter === pg.key && styles.tagPillActive)}
              onClick={() => setProjectFilter((cur) => (cur === pg.key ? "all" : pg.key))}
            >
              {pg.global ? tx("Global") : pg.name} ({pg.count})
            </button>
          ))}
        </div>
      )}

      {/* Provenance & author filter row */}
      {items.length > 0 && viewMode === "list" && (
        <div className={styles.filterRow} data-testid="memory-provenance-filters">
          {(
            [
              ["all", tx("All"), originCounts.all],
              ["manual", tx("Manual"), originCounts.manual],
              ["auto", tx("Auto"), originCounts.auto],
            ] as const
          ).map(([key, label, count]) => (
            <button
              key={key}
              type="button"
              className={clsx(styles.tagPill, originFilter === key && styles.tagPillActive)}
              onClick={() => setOriginFilter(key)}
            >
              {label} ({count})
            </button>
          ))}
          {allAuthors.length > 1 && (
            <>
              <span className={styles.filterDivider} aria-hidden="true" />
              {allAuthors.slice(0, 6).map(([author, count]) => (
                <button
                  key={`author:${author}`}
                  type="button"
                  className={clsx(
                    styles.tagPill,
                    authorFilter?.toLowerCase() === author.toLowerCase() && styles.tagPillActive,
                  )}
                  onClick={() =>
                    setAuthorFilter((cur) => (cur?.toLowerCase() === author.toLowerCase() ? null : author))
                  }
                >
                  @{authorDisplayName(author)} ({count})
                </button>
              ))}
            </>
          )}
        </div>
      )}

      {/* Tag filter row */}
      {allTags.length > 0 && viewMode === "list" && (
        <div
          className={clsx(styles.tagSection, tagsExpanded && styles.tagSectionExpanded)}
          data-testid="memory-tag-filters"
        >
          {tagsExpanded && (
            <div className={styles.tagPanelHeader}>
              <span className={styles.tagPanelTitle}>
                {tx("Tags")} ({allTags.length})
              </span>
              {allTags.length >= TAG_SEARCH_THRESHOLD && (
                <input
                  type="search"
                  className={styles.tagSearchInput}
                  value={tagSearch}
                  placeholder={tx("Filter tags…")}
                  aria-label={tx("Filter tags")}
                  onChange={(e) => setTagSearch(e.target.value)}
                />
              )}
              <button
                type="button"
                className={styles.tagToggleBtn}
                onClick={() => {
                  setTagsExpanded(false);
                  setTagSearch("");
                }}
              >
                {tx("Show less")}
              </button>
            </div>
          )}
          <div className={clsx(styles.tagBar, tagsExpanded && styles.tagBarScrollable)}>
            {!tagsExpanded && (
              <span className={styles.tagLabel} aria-hidden="true">
                {tx("Tags")}:
              </span>
            )}
            <button
              type="button"
              className={clsx(styles.tagPill, activeTag === null && styles.tagPillActive)}
              onClick={() => setActiveTag(null)}
            >
              <T>All</T>
            </button>
            {visibleTags.map(([tag, count]) => (
              <button
                key={tag}
                type="button"
                className={clsx(styles.tagPill, activeTag === tag && styles.tagPillActive)}
                onClick={() => setActiveTag((cur) => (cur === tag ? null : tag))}
              >
                #{tag}
                <span className={styles.tagCount}>{count}</span>
              </button>
            ))}
            {!tagsExpanded && hiddenTagCount > 0 && (
              <button
                type="button"
                className={clsx(styles.tagPill, styles.tagMorePill)}
                onClick={() => setTagsExpanded(true)}
              >
                +{hiddenTagCount} {tx("more")}
              </button>
            )}
          </div>
        </div>
      )}

      {error && <div className={styles.error}>{error}</div>}

      {viewMode === "chain" ? (
        <div className={styles.chainWrap} data-testid="memory-inference-chain">
          <InferenceChain
            title={tx("Knowledge Lineage & Inference Engine")}
            subtitle="DuckDB · memory.duckdb"
            columns={chainModel.columns}
            nodes={chainModel.nodes}
            edges={chainModel.edges}
            metrics={chainModel.metrics}
            selectedNodeId={selectedChainNodeId}
            onSelectNode={(nodeId) => {
              if (nodeId == null && !chainFloatingOpen && selectedChainNodeId != null) {
                setChainFloatingOpen(true);
                return;
              }
              setSelectedChainNodeId(nodeId);
              setChainFloatingOpen(nodeId != null);
            }}
            emptyState={
              <EmptyState title={tx("No tiered memories yet")}>
                <T>Run ThoughtReverie L1/L2/L3 or create memories to inspect cross-tier chains.</T>
              </EmptyState>
            }
            renderSelectedFooter={(node, stats) => {
              const mem = chainModel.memoryByNodeId.get(node.id);
              const src = chainModel.sourceByNodeId.get(node.id);
              if (mem) {
                return (
                  <div className={styles.chainFooter}>
                    <div className={styles.chainFooterText}>
                      <div className={styles.chainFooterTitle}>
                        <span className={clsx(styles.tierBadge, tierBadgeClass(itemTier(mem)))}>
                          {tierDisplayLabel(itemTier(mem))}
                        </span>
                        <span>{mem.key}</span>
                        <span className={styles.confPill}>
                          {stats.upstreamIds.length}↑ · {stats.downstreamIds.length}↓
                        </span>
                        <span className={styles.chainFooterTime}>
                          {formatTimestamp(mem.updatedMs)}
                        </span>
                      </div>
                      <div className={styles.chainFooterDesc}>
                        {mem.generalizability
                          ? `${tx("Boundary")}: ${mem.generalizability}\n${mem.content}`
                          : mem.content}
                      </div>
                    </div>
                    <div className={styles.chainFooterActions}>
                      <Button
                        size="small"
                        variant="secondary"
                        onClick={() => setDetailDialogUid(itemUid(mem))}
                      >
                        <T>Full Details</T>
                      </Button>
                      <Button
                        size="small"
                        variant="ghost"
                        onClick={() => jumpToMemory(mem.key, itemProjectKey(mem))}
                      >
                        <T>Open in Inspector</T>
                      </Button>
                      <Button
                        size="small"
                        variant="ghost"
                        disabled={saving}
                        onClick={() => startEdit(mem)}
                      >
                        <Icon name="edit" size={12} />
                        <span>
                          <T>Edit</T>
                        </span>
                      </Button>
                      <Button
                        size="small"
                        variant="ghost"
                        disabled={saving}
                        onClick={() => void handleDelete(mem)}
                      >
                        <Icon name="delete" size={12} />
                        <span>
                          <T>Delete</T>
                        </span>
                      </Button>
                    </div>
                  </div>
                );
              }
              if (src) {
                return (
                  <div className={styles.chainFooter}>
                    <div className={styles.chainFooterText}>
                      <div className={styles.chainFooterTitle}>
                        <span className={styles.sourceKind}>{src.kind}</span>
                        <span>{src.title || src.id}</span>
                        <span className={styles.confPill}>{stats.downstreamIds.length}↓</span>
                        {src.recordedMs != null && src.recordedMs > 0 && (
                          <span className={styles.chainFooterTime}>
                            {formatTimestamp(src.recordedMs)}
                          </span>
                        )}
                      </div>
                      <div className={styles.chainFooterDesc}>{src.excerpt || src.uri || src.id}</div>
                    </div>
                  </div>
                );
              }
              return null;
            }}
          />
          {chainFloatingOpen && selectedChainNodeId && (() => {
            const mem = chainModel.memoryByNodeId.get(selectedChainNodeId);
            const src = chainModel.sourceByNodeId.get(selectedChainNodeId);
            if (!mem && !src) return null;
            return (
              <div
                className={styles.chainFloatingCard}
                role="dialog"
                aria-label={mem ? mem.key : (src?.title || src?.id || tx("Source"))}
                data-testid="lineage-floating-fulltext"
              >
                <div className={styles.chainFloatingHeader}>
                  <div className={styles.chainFloatingTitleGroup}>
                    {mem ? (
                      <>
                        <span className={clsx(styles.tierBadge, tierBadgeClass(itemTier(mem)))}>
                          {tierDisplayLabel(itemTier(mem))}
                        </span>
                        <span className={styles.chainFloatingTitle} title={mem.key}>
                          {mem.key}
                        </span>
                        <span className={styles.chainFooterTime}>
                          {formatTimestamp(mem.updatedMs)}
                        </span>
                      </>
                    ) : (
                      <>
                        <span className={styles.sourceKind}>{src!.kind}</span>
                        <span className={styles.chainFloatingTitle} title={src!.title || src!.id}>
                          {src!.title || src!.id}
                        </span>
                      </>
                    )}
                  </div>
                  <div className={styles.chainFooterActions}>
                    {mem && (
                      <>
                        <Button size="small" variant="ghost" onClick={() => handleCopyContent(mem)}>
                          <Icon name={copiedKey === itemUid(mem) ? "check" : "copy"} size={12} />
                          <span>{copiedKey === itemUid(mem) ? <T>Copied</T> : <T>Copy</T>}</span>
                        </Button>
                        <Button
                          size="small"
                          variant="secondary"
                          onClick={() => {
                            setChainFloatingOpen(false);
                            setDetailDialogUid(itemUid(mem));
                          }}
                        >
                          <T>Full Details</T>
                        </Button>
                        <Button
                          size="small"
                          variant="ghost"
                          onClick={() => {
                            setChainFloatingOpen(false);
                            jumpToMemory(mem.key, itemProjectKey(mem));
                          }}
                        >
                          <T>Open in Inspector</T>
                        </Button>
                      </>
                    )}
                    <IconButton
                      icon="close"
                      size="small"
                      iconSize={12}
                      className={styles.chainFloatingCloseBtn}
                      aria-label={tx("Close full text")}
                      title={tx("Close")}
                      onClick={() => setChainFloatingOpen(false)}
                    />
                  </div>
                </div>
                <div className={styles.chainFloatingBody}>
                  {mem ? (
                    <>
                      {mem.generalizability?.trim() && (
                        <div className={styles.boundaryBox}>
                          <span className={styles.boundaryLabel}>{tx("Boundary")}:</span>
                          {mem.generalizability}
                        </div>
                      )}
                      <div className={styles.detailContent}>
                        <Markdown text={mem.content} cwd={mem.projectRoot || projectRoot || ""} />
                      </div>
                    </>
                  ) : (
                    <div className={styles.detailContent}>
                      <Markdown text={src!.excerpt || src!.uri || src!.id || ""} cwd={projectRoot || ""} />
                    </div>
                  )}
                </div>
              </div>
            );
          })()}
        </div>
      ) : (
        <div className={styles.workspace}>
          <div className={styles.listPane}>
            {loading && items.length === 0 ? (
              <div className={styles.center}>
                <Spinner size={16} />
              </div>
            ) : filtered.length === 0 ? (
              <EmptyState title={items.length === 0 ? tx("No shared memories yet") : tx("No matching memories")}>
                {items.length === 0
                  ? tx("Memories stored in memory.duckdb are shared across windows and agents with L1/L2/L3 tiers.")
                  : tx("Try clearing your search or tier/project filters.")}
              </EmptyState>
            ) : (
              <div className={styles.list}>
                {filtered.map((item) => {
                  const uid = itemUid(item);
                  const active = !draft && selectedItem && itemUid(selectedItem) === uid;
                  return (
                    <div
                      key={uid}
                      role="button"
                      tabIndex={0}
                      className={clsx(styles.card, active && styles.cardSelected)}
                      onClick={() => {
                        setDraft(null);
                        setSelectedUid(uid);
                      }}
                      onDoubleClick={() => {
                        setDraft(null);
                        setSelectedUid(uid);
                        setDetailDialogUid(uid);
                      }}
                      onKeyDown={(e) => {
                        if (e.key === "Enter" || e.key === " ") {
                          e.preventDefault();
                          setDraft(null);
                          setSelectedUid(uid);
                        }
                      }}
                    >
                      <div className={styles.cardHeader}>
                        <span className={styles.cardKey} title={item.key}>
                          {item.key}
                        </span>
                        <div className={styles.cardHeaderRight}>
                          <span className={styles.cardAge} title={formatTimestamp(item.updatedMs)}>
                            {formatAge(item.updatedMs)}
                          </span>
                          <IconButton
                            icon="open-external"
                            size="small"
                            iconSize={11}
                            className={styles.cardDetailBtn}
                            title={tx("View full read-only details")}
                            aria-label={tx("View full read-only details")}
                            onClick={(e) => {
                              e.stopPropagation();
                              setDraft(null);
                              setSelectedUid(uid);
                              setDetailDialogUid(uid);
                            }}
                          />
                        </div>
                      </div>
                      {renderProvenance(item)}
                      <div className={styles.cardPreview}>{item.content}</div>
                      {(() => {
                        const tags = itemTags(item);
                        if (tags.length === 0) return null;
                        const ordered =
                          activeTag && tags.includes(activeTag)
                            ? [activeTag, ...tags.filter((t) => t !== activeTag)]
                            : tags;
                        const shown = ordered.slice(0, MAX_CARD_TAGS);
                        const extra = ordered.slice(MAX_CARD_TAGS);
                        return (
                          <div className={styles.cardTags}>
                            {shown.map((t) => (
                              <span
                                key={t}
                                className={clsx(styles.cardTag, activeTag === t && styles.cardTagActive)}
                              >
                                #{t}
                              </span>
                            ))}
                            {extra.length > 0 && (
                              <span
                                className={styles.cardTagOverflow}
                                title={extra.map((t) => `#${t}`).join(", ")}
                              >
                                +{extra.length}
                              </span>
                            )}
                          </div>
                        );
                      })()}
                    </div>
                  );
                })}
              </div>
            )}
          </div>

          <div className={styles.detailPane}>
            {draft ? (
              <div className={styles.editorForm}>
                <div className={styles.editorHeader}>
                  <span className={styles.detailHeading}>
                    {draft.mode === "create" ? <T>New Memory</T> : <T>Edit Memory</T>}
                  </span>
                </div>
                <div className={styles.editorFields}>
                  <label className={styles.field}>
                    <span className={styles.fieldLabel}>
                      <T>Key</T>
                    </span>
                    <Input
                      mono
                      value={draft.key}
                      disabled={saving}
                      placeholder="e.g. ui_framework"
                      onChange={(e) => setDraft({ ...draft, key: e.target.value })}
                    />
                  </label>
                  <div className={styles.metaRow}>
                    <label className={styles.field}>
                      <span className={styles.fieldLabel}>
                        <T>Memory Tier</T>
                      </span>
                      <Select
                        value={draft.tier}
                        disabled={saving}
                        aria-label={tx("Memory Tier")}
                        options={[
                          { value: "l1", label: tx("L1 · Surface Fact / Q&A") },
                          { value: "l2", label: tx("L2 · Verified Pattern") },
                          { value: "l3", label: tx("L3 · Core Principle") },
                        ]}
                        onChange={(v) => setDraft({ ...draft, tier: normalizeTier(v) })}
                      />
                    </label>
                    <label className={styles.field}>
                      <span className={styles.fieldLabel}>
                        <T>Confidence (0.05–1.0)</T>
                      </span>
                      <Input
                        type="number"
                        step="0.05"
                        min="0.05"
                        max="1"
                        value={draft.confidenceText}
                        disabled={saving}
                        onChange={(e) => setDraft({ ...draft, confidenceText: e.target.value })}
                      />
                    </label>
                  </div>
                  <label className={styles.field}>
                    <span className={styles.fieldLabel}>
                      <T>Project Scope</T>
                    </span>
                    <Select
                      value={draft.targetProject}
                      disabled={saving || draft.mode === "edit"}
                      aria-label={tx("Project Scope")}
                      options={scopeOptions}
                      onChange={(v) => setDraft({ ...draft, targetProject: v })}
                    />
                  </label>
                  <div className={styles.metaRow}>
                    <label className={styles.field}>
                      <span className={styles.fieldLabel}>
                        <T>Origin</T>
                      </span>
                      <Select
                        value={draft.origin}
                        disabled={saving}
                        aria-label={tx("Origin")}
                        options={[
                          { value: "manual", label: tx("Manual") },
                          { value: "auto", label: tx("Auto") },
                        ]}
                        onChange={(v) => setDraft({ ...draft, origin: v === "auto" ? "auto" : "manual" })}
                      />
                    </label>
                    <label className={styles.field}>
                      <span className={styles.fieldLabel}>
                        <T>Author / Agent</T>
                      </span>
                      <Input
                        value={draft.author}
                        disabled={saving}
                        placeholder="user, claude, codex…"
                        onChange={(e) => setDraft({ ...draft, author: e.target.value })}
                      />
                    </label>
                  </div>
                  <label className={styles.field}>
                    <span className={styles.fieldLabel}>
                      <T>Tags (comma separated)</T>
                    </span>
                    <Input
                      value={draft.tagsText}
                      disabled={saving}
                      placeholder="architecture, preferences"
                      onChange={(e) => setDraft({ ...draft, tagsText: e.target.value })}
                    />
                  </label>
                  <label className={styles.field}>
                    <span className={styles.fieldLabel}>
                      <T>Applicability Boundary (Anti-Overfitting)</T>
                    </span>
                    <Input
                      value={draft.generalizability}
                      disabled={saving}
                      placeholder={tx("Applies when…; avoid when…")}
                      onChange={(e) => setDraft({ ...draft, generalizability: e.target.value })}
                    />
                  </label>
                  {draft.tier !== "l1" && (
                    <label className={styles.field}>
                      <span className={styles.fieldLabel}>
                        <T>Upstream Parent Keys (comma separated)</T>
                      </span>
                      <Input
                        mono
                        value={draft.parentKeysText}
                        disabled={saving}
                        placeholder={draft.tier === "l3" ? "l2_pattern_key_1, l2_pattern_key_2" : "l1_fact_key_1, l1_fact_key_2"}
                        onChange={(e) => setDraft({ ...draft, parentKeysText: e.target.value })}
                      />
                    </label>
                  )}
                  <label className={clsx(styles.field, styles.fieldGrow)}>
                    <span className={styles.fieldLabel}>
                      <T>Content</T>
                    </span>
                    <textarea
                      className={styles.textarea}
                      rows={6}
                      value={draft.content}
                      disabled={saving}
                      placeholder={tx("Write a project fact, convention, or preference shared across all agents…")}
                      onChange={(e) => setDraft({ ...draft, content: e.target.value })}
                    />
                  </label>
                </div>
                <div className={styles.editorActions}>
                  <Button size="small" variant="primary" disabled={saving} onClick={() => void handleSave()}>
                    <T>Save</T>
                  </Button>
                  <Button size="small" variant="ghost" disabled={saving} onClick={() => setDraft(null)}>
                    <T>Cancel</T>
                  </Button>
                </div>
              </div>
            ) : selectedItem ? (
              <div className={styles.viewer} data-testid="memory-detail-viewer">
                <div className={styles.detailHeader}>
                  <div className={styles.detailTitleBlock}>
                    <span className={styles.detailKey} title={selectedItem.key}>
                      {selectedItem.key}
                    </span>
                    <div className={styles.detailMeta}>
                      {renderProvenance(selectedItem)}
                    </div>
                  </div>
                  <div className={styles.detailActions}>
                    <Button
                      size="small"
                      variant="ghost"
                      title={tx("View full read-only details")}
                      onClick={() => setDetailDialogUid(itemUid(selectedItem))}
                    >
                      <T>Full Details</T>
                    </Button>
                    <Button
                      size="small"
                      variant="ghost"
                      onClick={() => handleCopyContent(selectedItem)}
                    >
                      <Icon name={copiedKey === itemUid(selectedItem) ? "check" : "copy"} size={12} />
                      <span>
                        {copiedKey === itemUid(selectedItem) ? <T>Copied</T> : <T>Copy</T>}
                      </span>
                    </Button>
                    <Button
                      size="small"
                      variant="ghost"
                      onClick={() => {
                        setSelectedChainNodeId(memoryNodeId(itemProjectKey(selectedItem), selectedItem.key));
                        setViewMode("chain");
                      }}
                    >
                      <T>Trace Chain</T>
                    </Button>
                    <Button size="small" variant="ghost" disabled={saving} onClick={() => startEdit(selectedItem)}>
                      <Icon name="edit" size={12} />
                      <span>
                        <T>Edit</T>
                      </span>
                    </Button>
                    <Button
                      size="small"
                      variant="ghost"
                      disabled={saving}
                      onClick={() => void handleDelete(selectedItem)}
                    >
                      <Icon name="delete" size={12} />
                      <span>
                        <T>Delete</T>
                      </span>
                    </Button>
                  </div>
                </div>
                <dl className={styles.readonlyMetaGrid} data-testid="memory-readonly-meta">
                  <div className={styles.readonlyMetaItem}>
                    <dt>{tx("Project Scope")}</dt>
                    <dd>
                      {itemProjectKey(selectedItem) === GLOBAL_PROJECT_KEY
                        ? tx("Global")
                        : itemProjectName(selectedItem)}
                      {selectedItem.projectRoot ? (
                        <span className={styles.readonlyPath} title={selectedItem.projectRoot}>
                          {selectedItem.projectRoot}
                        </span>
                      ) : null}
                    </dd>
                  </div>
                  <div className={styles.readonlyMetaItem}>
                    <dt>{tx("Confidence & Evidence")}</dt>
                    <dd>
                      {Math.round((selectedItem.confidence ?? 0.75) * 100)}% ·{" "}
                      {selectedItem.evidenceCount ?? 1}
                      {selectedItem.relevanceScore != null
                        ? ` · ${tx("Score")} ${selectedItem.relevanceScore.toFixed(2)}`
                        : ""}
                    </dd>
                  </div>
                  <div className={styles.readonlyMetaItem}>
                    <dt>{tx("Updated")}</dt>
                    <dd>
                      {formatTimestamp(selectedItem.updatedMs)} ({formatAge(selectedItem.updatedMs)})
                    </dd>
                  </div>
                  {selectedItem.distilledMs != null && selectedItem.distilledMs > 0 && (
                    <div className={styles.readonlyMetaItem}>
                      <dt>{tx("Last Distilled")}</dt>
                      <dd>{formatTimestamp(selectedItem.distilledMs)}</dd>
                    </div>
                  )}
                </dl>
                {selectedItem.generalizability?.trim() && (
                  <div className={styles.boundaryBox}>
                    <span className={styles.boundaryLabel}>{tx("Boundary")}:</span>
                    {selectedItem.generalizability}
                  </div>
                )}
                {itemTags(selectedItem).length > 0 && (
                  <div className={styles.cardTags}>
                    {itemTags(selectedItem).map((t) => (
                      <button
                        key={t}
                        type="button"
                        className={clsx(styles.cardTagButton, activeTag === t && styles.cardTagActive)}
                        title={tx("Filter by this tag")}
                        onClick={() => setActiveTag((cur) => (cur === t ? null : t))}
                      >
                        #{t}
                      </button>
                    ))}
                  </div>
                )}
                <div className={styles.detailContent} data-testid="memory-markdown-content">
                  <Markdown text={selectedItem.content} cwd={selectedItem.projectRoot || projectRoot || ""} />
                </div>

                {/* Upstream parent lineage */}
                {(selectedItem.parentRefs?.length ?? 0) > 0 && (
                  <div className={styles.lineageSection}>
                    <span className={styles.lineageHeading}>{tx("Distilled From (Upstream)")}</span>
                    <div className={styles.lineageChips}>
                      {(selectedItem.parentRefs ?? []).map((p) => (
                        <button
                          key={`${p.projectKey}::${p.key}`}
                          type="button"
                          className={styles.lineageLinkBtn}
                          onClick={() => p.key && jumpToMemory(p.key, p.projectKey || undefined)}
                        >
                          <span className={clsx(styles.tierBadge, tierBadgeClass(normalizeTier(p.tier)))}>
                            {normalizeTier(p.tier).toUpperCase()}
                          </span>
                          <span>{p.key}</span>
                        </button>
                      ))}
                    </div>
                  </div>
                )}

                {/* Downstream derived memories */}
                {derivedChildren.length > 0 && (
                  <div className={styles.lineageSection}>
                    <span className={styles.lineageHeading}>{tx("Promoted Into (Downstream)")}</span>
                    <div className={styles.lineageChips}>
                      {derivedChildren.map((ch) => (
                        <button
                          key={itemUid(ch)}
                          type="button"
                          className={styles.lineageLinkBtn}
                          onClick={() => jumpToMemory(ch.key, itemProjectKey(ch))}
                        >
                          <span className={clsx(styles.tierBadge, tierBadgeClass(itemTier(ch)))}>
                            {tierDisplayLabel(itemTier(ch))}
                          </span>
                          <span>{ch.key}</span>
                        </button>
                      ))}
                    </div>
                  </div>
                )}

                {/* Linked primary source literature */}
                {(selectedItem.sourceRefs?.length ?? 0) > 0 && (
                  <div className={styles.lineageSection}>
                    <span className={styles.lineageHeading}>{tx("Linked Literature Sources")}</span>
                    <div className={styles.sourceList}>
                      {(selectedItem.sourceRefs ?? []).map((src, idx) => (
                        <div
                          // oxlint-disable-next-line react/no-array-index-key -- items may repeat or are positional; index is the stable identity
                          key={`${src.kind}:${src.id}:${idx}`}
                          className={styles.sourceCard}
                        >
                          <div className={styles.sourceCardHeader}>
                            <span className={styles.sourceKind}>{src.kind || "ref"}</span>
                            <span className={styles.sourceCardTitle}>{src.title || src.id}</span>
                            {src.recordedMs != null && src.recordedMs > 0 && (
                              <span className={styles.sourceCardTime}>
                                {formatTimestamp(src.recordedMs)}
                              </span>
                            )}
                          </div>
                          {src.excerpt && (
                            <div className={styles.sourceCardExcerpt}>{src.excerpt}</div>
                          )}
                          {src.uri && (
                            <div className={styles.sourceCardUri}>{src.uri}</div>
                          )}
                        </div>
                      ))}
                    </div>
                  </div>
                )}
              </div>
            ) : (
              <div className={styles.placeholder}>
                <T>Select a memory to inspect or edit, or create a new one.</T>
              </div>
            )}
          </div>
        </div>
      )}

      {detailDialogItem && (
        <Dialog
          open
          onClose={() => setDetailDialogUid(null)}
          title={`${tx("Memory Details")} · ${detailDialogItem.key}`}
          width={760}
          resizable="both"
          minWidth={480}
          minHeight={360}
          className={styles.explorerDialog}
          buttons={[
            {
              label: tx("Edit"),
              onClick: () => startEdit(detailDialogItem),
            },
            {
              label: tx("Delete"),
              onClick: () => void handleDelete(detailDialogItem),
            },
            { label: tx("Close"), role: "cancel", onClick: () => setDetailDialogUid(null) },
          ]}
        >
          <div className={styles.detailModalBody} data-testid="memory-full-detail-dialog">
            <div className={styles.detailModalHeader}>
              <span className={styles.detailKey} title={detailDialogItem.key}>
                {detailDialogItem.key}
              </span>
              <div className={styles.detailActions}>
                <Button size="small" variant="ghost" onClick={() => handleCopyContent(detailDialogItem)}>
                  <Icon name={copiedKey === itemUid(detailDialogItem) ? "check" : "copy"} size={12} />
                  <span>{copiedKey === itemUid(detailDialogItem) ? <T>Copied</T> : <T>Copy</T>}</span>
                </Button>
              </div>
            </div>
            <div className={styles.detailMeta}>{renderProvenance(detailDialogItem)}</div>
            <dl className={styles.readonlyMetaGrid}>
              <div className={styles.readonlyMetaItem}>
                <dt>{tx("Project Scope")}</dt>
                <dd>
                  {itemProjectKey(detailDialogItem) === GLOBAL_PROJECT_KEY
                    ? tx("Global")
                    : itemProjectName(detailDialogItem)}
                  {detailDialogItem.projectRoot ? (
                    <span className={styles.readonlyPath}>{detailDialogItem.projectRoot}</span>
                  ) : null}
                </dd>
              </div>
              <div className={styles.readonlyMetaItem}>
                <dt>{tx("Confidence & Evidence")}</dt>
                <dd>
                  {Math.round((detailDialogItem.confidence ?? 0.75) * 100)}% ·{" "}
                  {detailDialogItem.evidenceCount ?? 1}
                </dd>
              </div>
              <div className={styles.readonlyMetaItem}>
                <dt>{tx("Updated")}</dt>
                <dd>
                  {formatTimestamp(detailDialogItem.updatedMs)} ({formatAge(detailDialogItem.updatedMs)})
                </dd>
              </div>
              {detailDialogItem.distilledMs != null && detailDialogItem.distilledMs > 0 && (
                <div className={styles.readonlyMetaItem}>
                  <dt>{tx("Last Distilled")}</dt>
                  <dd>{formatTimestamp(detailDialogItem.distilledMs)}</dd>
                </div>
              )}
            </dl>
            {detailDialogItem.generalizability?.trim() && (
              <div className={styles.boundaryBox}>
                <span className={styles.boundaryLabel}>{tx("Boundary")}:</span>
                {detailDialogItem.generalizability}
              </div>
            )}
            {itemTags(detailDialogItem).length > 0 && (
              <div className={styles.cardTags}>
                {itemTags(detailDialogItem).map((t) => (
                  <span key={t} className={styles.cardTag}>
                    #{t}
                  </span>
                ))}
              </div>
            )}
            <div className={styles.detailContent} data-testid="memory-dialog-markdown-content">
              <Markdown
                text={detailDialogItem.content}
                cwd={detailDialogItem.projectRoot || projectRoot || ""}
              />
            </div>

            {(detailDialogItem.parentRefs?.length ?? 0) > 0 && (
              <div className={styles.lineageSection}>
                <span className={styles.lineageHeading}>{tx("Distilled From (Upstream)")}</span>
                <div className={styles.lineageChips}>
                  {(detailDialogItem.parentRefs ?? []).map((p) => (
                    <button
                      key={`${p.projectKey}::${p.key}`}
                      type="button"
                      className={styles.lineageLinkBtn}
                      onClick={() => {
                        setDetailDialogUid(null);
                        if (p.key) jumpToMemory(p.key, p.projectKey || undefined);
                      }}
                    >
                      <span className={clsx(styles.tierBadge, tierBadgeClass(normalizeTier(p.tier)))}>
                        {normalizeTier(p.tier).toUpperCase()}
                      </span>
                      <span>{p.key}</span>
                    </button>
                  ))}
                </div>
              </div>
            )}

            {detailDialogChildren.length > 0 && (
              <div className={styles.lineageSection}>
                <span className={styles.lineageHeading}>{tx("Promoted Into (Downstream)")}</span>
                <div className={styles.lineageChips}>
                  {detailDialogChildren.map((ch) => (
                    <button
                      key={itemUid(ch)}
                      type="button"
                      className={styles.lineageLinkBtn}
                      onClick={() => {
                        setDetailDialogUid(null);
                        jumpToMemory(ch.key, itemProjectKey(ch));
                      }}
                    >
                      <span className={clsx(styles.tierBadge, tierBadgeClass(itemTier(ch)))}>
                        {tierDisplayLabel(itemTier(ch))}
                      </span>
                      <span>{ch.key}</span>
                    </button>
                  ))}
                </div>
              </div>
            )}

            {(detailDialogItem.sourceRefs?.length ?? 0) > 0 && (
              <div className={styles.lineageSection}>
                <span className={styles.lineageHeading}>{tx("Linked Literature Sources")}</span>
                <div className={styles.sourceList}>
                  {(detailDialogItem.sourceRefs ?? []).map((src, idx) => (
                    // oxlint-disable-next-line react/no-array-index-key -- items may repeat or are positional; index is the stable identity
                    <div key={`${src.kind}:${src.id}:${idx}`} className={styles.sourceCard}>
                      <div className={styles.sourceCardHeader}>
                        <span className={styles.sourceKind}>{src.kind || "ref"}</span>
                        <span className={styles.sourceCardTitle}>{src.title || src.id}</span>
                        {src.recordedMs != null && src.recordedMs > 0 && (
                          <span className={styles.sourceCardTime}>{formatTimestamp(src.recordedMs)}</span>
                        )}
                      </div>
                      {src.excerpt && <div className={styles.sourceCardExcerpt}>{src.excerpt}</div>}
                      {src.uri && <div className={styles.sourceCardUri}>{src.uri}</div>}
                    </div>
                  ))}
                </div>
              </div>
            )}
          </div>
        </Dialog>
      )}
    </div>
  );
}

export function ThoughtMemoryExplorerDialog({
  open,
  onClose,
}: {
  open: boolean;
  onClose: () => void;
}) {
  const tx = useTx();
  if (!open) return null;
  return (
    <Dialog
      open
      onClose={onClose}
      title={tx("Shared Memory Explorer")}
      width={980}
      resizable="both"
      minWidth={640}
      minHeight={420}
      className={styles.explorerDialog}
      buttons={[{ label: tx("Close"), role: "cancel", onClick: onClose }]}
    >
      <div className={styles.explorerDialogBody}>
        <ThoughtMemoryExplorer />
      </div>
    </Dialog>
  );
}

/** Compact trigger button available to every agent composer (SessionComposer & HomeEditor). */
export function ThoughtMemoryButton({ disabled = false }: { disabled?: boolean }) {
  const tx = useTx();
  const [open, setOpen] = useState(false);
  return (
    <>
      <Button
        variant="ghost"
        size="small"
        className={styles.trigger}
        disabled={disabled}
        title={tx("Explore and edit tiered shared memories (memory.duckdb)")}
        onClick={() => setOpen(true)}
      >
        <Icon name="book" size={13} />
        <span>
          <T>Memory</T>
        </span>
      </Button>
      <ThoughtMemoryExplorerDialog open={open} onClose={() => setOpen(false)} />
    </>
  );
}
