import type { AgentEntry, AgentTask, MemoryTier } from "@/bindings";
import { executeAction } from "@/platform/actions";
import { useTx } from "@/platform/i18n";
import { T } from "@/platform/i18n/T";
import clsx from "clsx";
import {
  Button,
  Dialog,
  ExecutionTrace,
  formatTraceDuration,
  Icon,
  IconButton,
  InferenceChain,
  type ExecutionTraceStep,
  type InferenceChainNode,
} from "dishui/host";
import { useEffect, useMemo, useState } from "react";
import { copyText } from "@/ui";
import { Markdown } from "../Markdown";
import { providerIcon } from "../model";
import { ThoughtMemoryExplorerDialog } from "../ThoughtMemoryExplorer";
import {
  buildAgentExecutionTraceModel,
  buildAgentKnowledgeChainModel,
  outcomeNodeId,
  type SessionKnowledgeTrace,
  type ToolKnowledgeSummary,
  type TurnKnowledgeSummary,
} from "./knowledgeTrace";
import { providerName } from "./shared";
import styles from "./AgentKnowledgeChain.module.css";

function tierClass(tier: MemoryTier): string | undefined {
  if (tier === "l3") return styles.tierL3;
  if (tier === "l2") return styles.tierL2;
  return styles.tierL1;
}

/**
 * Compact composer toolbar trigger available to EVERY agent session.
 * Shows live Memory & Wiki counts when the conversation has referenced either store.
 */
export function AgentKnowledgeChainButton({
  trace,
  disabled = false,
  onOpen,
}: {
  trace: SessionKnowledgeTrace;
  disabled?: boolean;
  onOpen: (nodeId?: string | null) => void;
}) {
  const tx = useTx();
  const memCount = trace.memories.length;
  const wikiCount = trace.wikiPages.length;
  const hasCounts = memCount > 0 || wikiCount > 0;
  return (
    <Button
      variant="ghost"
      size="small"
      className={clsx(styles.trigger, hasCounts && styles.triggerActive)}
      disabled={disabled}
      title={tx("Inspect Memory & LLM Wiki inference chain for this conversation")}
      onClick={() => onOpen(null)}
    >
      <Icon name="branch" size={13} />
      <span>
        <T>Inference Chain</T>
      </span>
      {hasCounts && (
        <span className={styles.triggerCounts}>
          {memCount > 0 && (
            <span
              className={clsx(styles.countPill, styles.countMemory)}
              title={tx("Shared Memory references")}
            >
              M {memCount}
            </span>
          )}
          {wikiCount > 0 && (
            <span
              className={clsx(styles.countPill, styles.countWiki)}
              title={tx("LLM Wiki references")}
            >
              W {wikiCount}
            </span>
          )}
        </span>
      )}
    </Button>
  );
}

/**
 * Turn-level attribution strip rendered beneath an agent reply whenever that turn
 * queried or updated Shared Memory or LLM Wiki. Every pill focuses the floating Inference Chain.
 */
export function TurnKnowledgeStrip({
  summary,
  onInspect,
}: {
  summary: TurnKnowledgeSummary;
  onInspect: (nodeId?: string | null) => void;
}) {
  const tx = useTx();
  if (summary.memories.length === 0 && summary.wikiPages.length === 0) return null;

  const visibleMemories = summary.memories.slice(0, 4);
  const extraMemories = summary.memories.length - visibleMemories.length;
  const visibleWiki = summary.wikiPages.slice(0, 3);
  const extraWiki = summary.wikiPages.length - visibleWiki.length;

  const hasMemories = summary.memories.length > 0;
  const hasWiki = summary.wikiPages.length > 0;

  return (
    <div
      className={clsx(
        styles.turnStrip,
        hasMemories && !hasWiki && styles.turnStripMemory,
        hasWiki && !hasMemories && styles.turnStripWiki,
        hasMemories && hasWiki && styles.turnStripBoth,
      )}
      data-knowledge-strip="true"
    >
      <span className={styles.turnStripLabel}>
        <Icon name="book" size={12} />
        <span>
          <T>Knowledge</T>
        </span>
        {summary.hasAutoRecall && <span className={styles.autoTag}>{tx("Auto")}</span>}
        {hasMemories && (
          <span className={clsx(styles.countPill, styles.countMemory)} title={tx("Shared Memory references")}>
            {tx("Memory")} {summary.memories.length}
          </span>
        )}
        {hasWiki && (
          <span className={clsx(styles.countPill, styles.countWiki)} title={tx("LLM Wiki references")}>
            {tx("Wiki")} {summary.wikiPages.length}
          </span>
        )}
      </span>
      <div className={styles.turnStripItems}>
        {visibleMemories.map((mem) => (
          <button
            key={mem.nodeId}
            type="button"
            className={clsx(styles.chip, styles.chipMemory)}
            title={`${mem.tier.toUpperCase()} · ${mem.key}${mem.preview ? ` — ${mem.preview}` : ""}`}
            onClick={() => onInspect(mem.nodeId)}
          >
            <span className={clsx(styles.chipTier, tierClass(mem.tier))}>
              {mem.tier.toUpperCase()}
            </span>
            <span className={styles.chipText}>{mem.key}</span>
          </button>
        ))}
        {extraMemories > 0 && (
          <button
            type="button"
            className={clsx(styles.chip, styles.chipOverflow)}
            onClick={() => onInspect(summary.memories[0]?.nodeId ?? null)}
          >
            +{extraMemories} {tx("Memory")}
          </button>
        )}
        {visibleWiki.map((wiki) => (
          <button
            key={wiki.nodeId}
            type="button"
            className={clsx(styles.chip, styles.chipWiki)}
            title={`${tx("Wiki")} (${wiki.space}) · ${wiki.title}${wiki.snippet ? ` — ${wiki.snippet}` : ""}`}
            onClick={() => onInspect(wiki.nodeId)}
          >
            <span className={styles.wikiBadge}>{tx("Wiki")}</span>
            <span className={styles.chipText}>{wiki.title}</span>
          </button>
        ))}
        {extraWiki > 0 && (
          <button
            type="button"
            className={clsx(styles.chip, styles.chipOverflow)}
            onClick={() => onInspect(summary.wikiPages[0]?.nodeId ?? null)}
          >
            +{extraWiki} {tx("Wiki")}
          </button>
        )}
      </div>
      <button
        type="button"
        className={styles.turnInspectBtn}
        title={tx("Inspect Memory & LLM Wiki inference chain for this turn")}
        onClick={() => onInspect(outcomeNodeId(summary.turn))}
      >
        <Icon name="branch" size={11} />
        <span>
          <T>Inference Chain</T>
        </span>
      </button>
    </div>
  );
}

/**
 * Compact inline pills shown on folded ProcessRun summary lines so Memory & Wiki lookups
 * remain immediately visible even when tool calls are collapsed.
 */
export function ProcessKnowledgeBadges({
  summaries,
  onInspect,
}: {
  summaries: readonly ToolKnowledgeSummary[];
  onInspect?: (nodeId?: string | null) => void;
}) {
  const tx = useTx();
  if (summaries.length === 0) return null;
  const memTools = summaries.filter((s) => s.domain === "memory");
  const wikiTools = summaries.filter((s) => s.domain === "wiki");
  const memIds = new Set(memTools.flatMap((s) => s.nodeIds));
  const wikiIds = new Set(wikiTools.flatMap((s) => s.nodeIds));
  const memCount = memIds.size || memTools.length;
  const wikiCount = wikiIds.size || wikiTools.length;

  return (
    <span className={styles.inlineBadges}>
      {memTools.length > 0 && (
        <button
          type="button"
          className={clsx(styles.inlineBadge, styles.inlineBadgeMemory)}
          title={tx("Inspect Shared Memory references in chain")}
          onClick={(e) => {
            e.preventDefault();
            e.stopPropagation();
            onInspect?.(memTools[0]?.primaryNodeId ?? null);
          }}
        >
          <span>{tx("Memory")}</span>
          <span>· {memCount}</span>
        </button>
      )}
      {wikiTools.length > 0 && (
        <button
          type="button"
          className={clsx(styles.inlineBadge, styles.inlineBadgeWiki)}
          title={tx("Inspect LLM Wiki references in chain")}
          onClick={(e) => {
            e.preventDefault();
            e.stopPropagation();
            onInspect?.(wikiTools[0]?.primaryNodeId ?? null);
          }}
        >
          <span>{tx("Wiki")}</span>
          <span>· {wikiCount}</span>
        </button>
      )}
    </span>
  );
}

/** Compact inline badge shown on an individual Memory/Wiki ToolEntry row. */
export function ToolKnowledgeTag({
  summary,
  onInspect,
}: {
  summary: ToolKnowledgeSummary;
  onInspect?: (nodeId?: string | null) => void;
}) {
  const tx = useTx();
  const isMemory = summary.domain === "memory";
  const suffix = isMemory
    ? summary.autoRecall
      ? tx("Auto")
      : summary.tiers[0]
        ? summary.tiers[0].toUpperCase()
        : summary.count > 0
          ? String(summary.count)
          : null
    : summary.autoRecall
      ? tx("Auto")
      : summary.count > 0
        ? String(summary.count)
        : summary.op.replace(/^wiki_/, "");
  return (
    <button
      type="button"
      className={clsx(
        styles.inlineBadge,
        isMemory ? styles.inlineBadgeMemory : styles.inlineBadgeWiki,
      )}
      title={tx("Open in Inference Chain")}
      onClick={(e) => {
        e.preventDefault();
        e.stopPropagation();
        onInspect?.(summary.primaryNodeId);
      }}
    >
      <span>{isMemory ? tx("Memory") : tx("Wiki")}</span>
      {suffix && <span>· {suffix}</span>}
    </button>
  );
}

type ChainViewMode = "sequence" | "lineage";

/**
 * Floating resizable DishUI Dialog rendering a dual-view inference explorer for ANY agent session:
 * 1. `Execution Trace` (DishUI `ExecutionTrace`): chronological swimlane view showing exact calling
 *    order across Prompt/Reply, Shared Memory, LLM Wiki, and Tools/Subagents with burst folding.
 * 2. `Knowledge Lineage` (DishUI `InferenceChain`): 4-column entity lineage view
 *    (`User Turns` -> `Shared Memory` -> `LLM Wiki` -> `Agent Outcomes`).
 */
export function AgentKnowledgeChainDialog({
  open,
  onClose,
  task,
  entries,
  initialNodeId = null,
  onJumpToTurn,
}: {
  open: boolean;
  onClose: () => void;
  task: AgentTask;
  entries: readonly AgentEntry[];
  initialNodeId?: string | null;
  onJumpToTurn?: (turn: number) => void;
}) {
  const tx = useTx();
  const [viewMode, setViewMode] = useState<ChainViewMode>("sequence");
  const [selectionOverride, setSelectionOverride] = useState<{
    anchor: string | null;
    nodeId?: string | null;
    stepId?: string | null;
  } | null>(null);
  const [memoryExplorerOpen, setMemoryExplorerOpen] = useState(false);
  const [floatingOpen, setFloatingOpen] = useState(false);
  const [copiedFloating, setCopiedFloating] = useState(false);

  const model = useMemo(
    () => buildAgentKnowledgeChainModel(task, entries, tx),
    [task, entries, tx],
  );

  const execModel = useMemo(
    () => buildAgentExecutionTraceModel(task, entries, model.trace, tx),
    [task, entries, model.trace, tx],
  );

  const selectionAnchor = open ? (initialNodeId ?? "__open__") : null;
  const activeOverride =
    selectionOverride && selectionOverride.anchor === selectionAnchor ? selectionOverride : null;

  const defaultNodeId =
    initialNodeId && model.nodes.some((n) => n.id === initialNodeId)
      ? initialNodeId
      : (model.trace.memories[0]?.nodeId ??
          model.trace.wikiPages[0]?.nodeId ??
          model.nodes[0]?.id ??
          null);

  const selectedId =
    activeOverride && activeOverride.nodeId !== undefined ? activeOverride.nodeId : defaultNodeId;

  const defaultStepId =
    (initialNodeId ? execModel.stepIdByKnowledgeNodeId.get(initialNodeId) : undefined) ??
    (defaultNodeId ? execModel.stepIdByKnowledgeNodeId.get(defaultNodeId) : undefined) ??
    execModel.steps.find((s) => s.laneId === "memory" || s.laneId === "wiki")?.id ??
    execModel.steps[0]?.id ??
    null;

  const selectedStepId =
    activeOverride && activeOverride.stepId !== undefined ? activeOverride.stepId : defaultStepId;

  useEffect(() => {
    if (!floatingOpen) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.stopPropagation();
        setFloatingOpen(false);
      }
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [floatingOpen]);

  const handleSelectStep = (stepId: string | null) => {
    // Clicking the already-selected card while the floating full-text panel is closed
    // opens the floating full-text panel instead of deselecting the card.
    if (stepId == null && !floatingOpen && selectedStepId != null) {
      setFloatingOpen(true);
      setCopiedFloating(false);
      return;
    }
    const detail = stepId ? execModel.detailByStepId.get(stepId) : null;
    const syncedNodeId =
      detail?.knowledgeNodeId && model.nodes.some((n) => n.id === detail.knowledgeNodeId)
        ? detail.knowledgeNodeId
        : undefined;
    setSelectionOverride((prev) => ({
      anchor: selectionAnchor,
      nodeId: syncedNodeId !== undefined ? syncedNodeId : prev?.anchor === selectionAnchor ? prev.nodeId : undefined,
      stepId,
    }));
    setFloatingOpen(stepId != null);
    setCopiedFloating(false);
  };

  const handleSelectLineageNode = (nodeId: string | null) => {
    if (nodeId == null && !floatingOpen && selectedId != null) {
      setFloatingOpen(true);
      setCopiedFloating(false);
      return;
    }
    const syncedStepId = nodeId ? execModel.stepIdByKnowledgeNodeId.get(nodeId) : undefined;
    setSelectionOverride((prev) => ({
      anchor: selectionAnchor,
      nodeId,
      stepId: syncedStepId !== undefined ? syncedStepId : prev?.anchor === selectionAnchor ? prev.stepId : undefined,
    }));
    setFloatingOpen(nodeId != null);
    setCopiedFloating(false);
  };

  const handleCopyFloating = (text: string) => {
    if (!text) return;
    void copyText(text).then(() => {
      setCopiedFloating(true);
      window.setTimeout(() => setCopiedFloating(false), 1500);
    });
  };

  const activeIntent = useMemo(() => {
    const turnWithIntent = model.trace.turns.find((t) => t.intent || t.weights);
    if (!turnWithIntent) return null;
    const parts: string[] = [];
    if (turnWithIntent.intent) parts.push(`${tx("Intent")}: ${turnWithIntent.intent}`);
    if (turnWithIntent.weights) {
      const w = turnWithIntent.weights;
      parts.push(`L1×${w.l1.toFixed(2)} · L2×${w.l2.toFixed(2)} · L3×${w.l3.toFixed(2)}`);
    }
    return parts.join(" · ");
  }, [model.trace.turns, tx]);

  const traceLabels = useMemo(
    () => ({
      stepColumn: tx("Step"),
      durationColumn: tx("Duration"),
      allGroups: tx("All Turns"),
      allSteps: tx("All Steps"),
      keySteps: tx("Key Steps"),
      foldRoutine: tx("Fold Routine"),
      expandAll: tx("Expand All"),
      expandBurst: tx("Expand"),
      collapseBurst: tx("Collapse"),
      previousStep: tx("Prev"),
      nextStep: tx("Next"),
      stepOf: tx("of"),
      empty: tx("No execution steps recorded yet."),
      running: tx("Running"),
      failed: tx("Failed"),
      fitView: tx("Fit"),
      zoomIn: tx("Zoom in"),
      zoomOut: tx("Zoom out"),
      resetZoom: tx("Reset zoom (100%)"),
      panHint: tx("Drag to pan · Pinch / Ctrl+Wheel to zoom"),
    }),
    [tx],
  );

  if (!open) return null;

  const agentLabel = providerName(task.provider);

  const renderExecutionFooter = (step: ExecutionTraceStep) => {
    const detail = execModel.detailByStepId.get(step.id);
    if (!detail) return null;

    const jumpBtn = onJumpToTurn ? (
      <Button
        size="small"
        variant="secondary"
        onClick={() => {
          onJumpToTurn(detail.turn);
          onClose();
        }}
      >
        {tx("Jump to")} T{detail.turn + 1}
      </Button>
    ) : null;

    if (detail.kind === "memory") {
      const primary = detail.memories[0];
      return (
        <div className={styles.detailFooter}>
          <div className={styles.detailTop}>
            <div className={styles.detailTitleGroup}>
              {primary && (
                <span className={clsx(styles.chipTier, tierClass(primary.tier))}>
                  {primary.tier.toUpperCase()}
                </span>
              )}
              <span className={styles.detailTitle}>{step.title}</span>
              <span className={styles.detailMeta}>
                {[
                  `T${detail.turn + 1}`,
                  detail.summary.op,
                  detail.summary.autoRecall ? tx("Auto") : null,
                  primary?.confidence != null ? `${Math.round(primary.confidence * 100)}%` : null,
                  primary?.evidenceCount != null ? `${primary.evidenceCount} ev` : null,
                ]
                  .filter(Boolean)
                  .join(" · ")}
              </span>
            </div>
            <div className={styles.detailActions}>
              <Button size="small" variant="secondary" onClick={() => setFloatingOpen(true)}>
                <T>Full Text</T>
              </Button>
              {jumpBtn}
              <Button size="small" variant="secondary" onClick={() => setMemoryExplorerOpen(true)}>
                <T>Memory Explorer</T>
              </Button>
            </div>
          </div>
          {detail.memories.length > 1 && (
            <div className={styles.detailTags}>
              {detail.memories.map((m) => (
                <span key={m.nodeId} className={styles.detailTag}>
                  {m.tier.toUpperCase()} · {m.key}
                </span>
              ))}
            </div>
          )}
          {(primary?.preview || detail.outputPreview) && (
            <div className={styles.detailText}>{primary?.preview || detail.outputPreview}</div>
          )}
        </div>
      );
    }

    if (detail.kind === "wiki") {
      const primary = detail.wikiPages[0];
      return (
        <div className={styles.detailFooter}>
          <div className={styles.detailTop}>
            <div className={styles.detailTitleGroup}>
              <span className={styles.wikiBadge}>{tx("Wiki")}</span>
              <span className={styles.detailTitle}>{step.title}</span>
              <span className={styles.detailMeta}>
                {[
                  `T${detail.turn + 1}`,
                  detail.summary.op,
                  primary ? (primary.space === "global" ? tx("Global") : tx("Project")) : null,
                  primary?.kind,
                ]
                  .filter(Boolean)
                  .join(" · ")}
              </span>
            </div>
            <div className={styles.detailActions}>
              <Button size="small" variant="secondary" onClick={() => setFloatingOpen(true)}>
                <T>Full Text</T>
              </Button>
              {jumpBtn}
              <Button
                size="small"
                variant="secondary"
                onClick={() => {
                  void executeAction("knowledge.open");
                  onClose();
                }}
              >
                <T>Open LLM Wiki</T>
              </Button>
            </div>
          </div>
          {detail.wikiPages.length > 1 && (
            <div className={styles.detailTags}>
              {detail.wikiPages.map((w) => (
                <span key={w.nodeId} className={styles.detailTag}>
                  {w.title}
                </span>
              ))}
            </div>
          )}
          {(primary?.snippet || detail.outputPreview) && (
            <div className={styles.detailText}>{primary?.snippet || detail.outputPreview}</div>
          )}
        </div>
      );
    }

    if (detail.kind === "tool") {
      const dur = formatTraceDuration(detail.durationMs);
      return (
        <div className={styles.detailFooter}>
          <div className={styles.detailTop}>
            <div className={styles.detailTitleGroup}>
              <span className={clsx(styles.toolKindBadge, detail.status === "failed" && styles.toolKindFailed)}>
                {step.badge || detail.toolKind}
              </span>
              <span className={styles.detailTitle}>{detail.title}</span>
              <span className={styles.detailMeta}>
                {[
                  `T${detail.turn + 1}`,
                  detail.status,
                  dur || null,
                  detail.diffCount > 0 ? `${detail.diffCount} ${tx("diffs")}` : null,
                ]
                  .filter(Boolean)
                  .join(" · ")}
              </span>
            </div>
            <div className={styles.detailActions}>
              <Button size="small" variant="secondary" onClick={() => setFloatingOpen(true)}>
                <T>Full Text</T>
              </Button>
              {jumpBtn}
            </div>
          </div>
          {detail.locations.length > 0 && (
            <div className={styles.detailTags}>
              {detail.locations.slice(0, 5).map((loc) => (
                <span key={loc} className={styles.detailTag}>
                  {loc}
                </span>
              ))}
            </div>
          )}
          {(detail.command || detail.outputPreview) && (
            <div className={styles.detailText}>
              {detail.command ? `$ ${detail.command}${detail.outputPreview ? `\n${detail.outputPreview}` : ""}` : detail.outputPreview}
            </div>
          )}
        </div>
      );
    }

    if (detail.kind === "subagent") {
      const dur = formatTraceDuration(detail.durationMs);
      return (
        <div className={styles.detailFooter}>
          <div className={styles.detailTop}>
            <div className={styles.detailTitleGroup}>
              <span className={clsx(styles.toolKindBadge, detail.status === "failed" && styles.toolKindFailed)}>
                {tx("Subagent")}
              </span>
              <span className={styles.detailTitle}>{detail.title}</span>
              <span className={styles.detailMeta}>
                {[
                  `T${detail.turn + 1}`,
                  detail.status,
                  detail.toolCount > 0 ? `${detail.toolCount} ${tx("tools")}` : null,
                  dur || null,
                ]
                  .filter(Boolean)
                  .join(" · ")}
              </span>
            </div>
            <div className={styles.detailActions}>
              <Button size="small" variant="secondary" onClick={() => setFloatingOpen(true)}>
                <T>Full Text</T>
              </Button>
              {jumpBtn}
            </div>
          </div>
          {(detail.error || detail.reply || detail.prompt) && (
            <div className={styles.detailText}>{detail.error || detail.reply || detail.prompt}</div>
          )}
        </div>
      );
    }

    return (
      <div className={styles.detailFooter}>
        <div className={styles.detailTop}>
          <div className={styles.detailTitleGroup}>
            <span className={styles.detailTitle}>
              T{detail.turn + 1} · {detail.kind === "reply" ? tx("Agent Outcome") : tx("User Turn")}
            </span>
          </div>
          {jumpBtn && <div className={styles.detailActions}>{jumpBtn}</div>}
        </div>
        <div className={styles.detailText}>{detail.text}</div>
      </div>
    );
  };

  const renderFooter = (node: InferenceChainNode | null) => {
    if (!node) {
      return (
        <div className={styles.detailFooter}>
          <span className={styles.detailMeta}>
            <T>Select any turn, memory, wiki page, or reply node to trace its upstream and downstream links.</T>
          </span>
        </div>
      );
    }

    const mem = model.memoryByNodeId.get(node.id);
    if (mem) {
      return (
        <div className={styles.detailFooter}>
          <div className={styles.detailTop}>
            <div className={styles.detailTitleGroup}>
              <span className={clsx(styles.chipTier, tierClass(mem.tier))}>
                {mem.tier.toUpperCase()}
              </span>
              <span className={styles.detailTitle}>{mem.key}</span>
              <span className={styles.detailMeta}>
                {[
                  mem.projectName,
                  mem.confidence != null ? `${Math.round(mem.confidence * 100)}%` : null,
                  mem.evidenceCount != null ? `${mem.evidenceCount} ev` : null,
                  mem.ops.join(", "),
                ]
                  .filter(Boolean)
                  .join(" · ")}
              </span>
            </div>
            <div className={styles.detailActions}>
              <Button size="small" variant="secondary" onClick={() => setFloatingOpen(true)}>
                <T>Full Text</T>
              </Button>
              {onJumpToTurn &&
                mem.turns.slice(0, 3).map((turn) => (
                  <Button
                    key={turn}
                    size="small"
                    variant="secondary"
                    onClick={() => {
                      onJumpToTurn(turn);
                      onClose();
                    }}
                  >
                    {tx("Jump to")} T{turn + 1}
                  </Button>
                ))}
              <Button size="small" variant="secondary" onClick={() => setMemoryExplorerOpen(true)}>
                <T>Memory Explorer</T>
              </Button>
            </div>
          </div>
          {mem.preview && <div className={styles.detailText}>{mem.preview}</div>}
          {(mem.generalizability || mem.parentKeys.length > 0 || mem.sourceTitles.length > 0) && (
            <div className={styles.detailTags}>
              {mem.generalizability && (
                <span className={styles.detailTag}>
                  {tx("Boundary")}: {mem.generalizability}
                </span>
              )}
              {mem.parentKeys.map((pk) => (
                <span key={pk} className={styles.detailTag}>
                  ↑ {pk}
                </span>
              ))}
              {mem.sourceTitles.map((st) => (
                <span key={st} className={styles.detailTag}>
                  {tx("Ref")}: {st}
                </span>
              ))}
            </div>
          )}
        </div>
      );
    }

    const wiki = model.wikiByNodeId.get(node.id);
    if (wiki) {
      return (
        <div className={styles.detailFooter}>
          <div className={styles.detailTop}>
            <div className={styles.detailTitleGroup}>
              <span className={styles.wikiBadge}>{tx("Wiki")}</span>
              <span className={styles.detailTitle}>{wiki.title}</span>
              <span className={styles.detailMeta}>
                {[
                  wiki.space === "global" ? tx("Global") : tx("Project"),
                  wiki.kind,
                  wiki.ops.join(", "),
                ]
                  .filter(Boolean)
                  .join(" · ")}
              </span>
            </div>
            <div className={styles.detailActions}>
              <Button size="small" variant="secondary" onClick={() => setFloatingOpen(true)}>
                <T>Full Text</T>
              </Button>
              {onJumpToTurn &&
                wiki.turns.slice(0, 3).map((turn) => (
                  <Button
                    key={turn}
                    size="small"
                    variant="secondary"
                    onClick={() => {
                      onJumpToTurn(turn);
                      onClose();
                    }}
                  >
                    {tx("Jump to")} T{turn + 1}
                  </Button>
                ))}
              <Button
                size="small"
                variant="secondary"
                onClick={() => {
                  void executeAction("knowledge.open");
                  onClose();
                }}
              >
                <T>Open LLM Wiki</T>
              </Button>
            </div>
          </div>
          {wiki.snippet && <div className={styles.detailText}>{wiki.snippet}</div>}
        </div>
      );
    }

    const turnSummary = model.turnByNodeId.get(node.id) ?? model.outcomeByNodeId.get(node.id);
    if (turnSummary) {
      const isOutcome = model.outcomeByNodeId.has(node.id);
      return (
        <div className={styles.detailFooter}>
          <div className={styles.detailTop}>
            <div className={styles.detailTitleGroup}>
              <span className={styles.detailTitle}>
                T{turnSummary.turn + 1} · {isOutcome ? tx("Agent Outcome") : tx("User Turn")}
              </span>
              <span className={styles.detailMeta}>
                {turnSummary.memories.length} {tx("Memory")} · {turnSummary.wikiPages.length}{" "}
                {tx("Wiki")}
              </span>
            </div>
            <div className={styles.detailActions}>
              <Button size="small" variant="secondary" onClick={() => setFloatingOpen(true)}>
                <T>Full Text</T>
              </Button>
              {onJumpToTurn && (
                <Button
                  size="small"
                  variant="secondary"
                  onClick={() => {
                    onJumpToTurn(turnSummary.turn);
                    onClose();
                  }}
                >
                  {tx("Jump to Turn")} T{turnSummary.turn + 1}
                </Button>
              )}
            </div>
          </div>
          <div className={styles.detailText}>
            {isOutcome
              ? turnSummary.agentReply || tx("No reply recorded yet.")
              : turnSummary.userPrompt || tx("User prompt")}
          </div>
        </div>
      );
    }

    return null;
  };

  const renderFloatingFullText = () => {
    if (!floatingOpen) return null;

    type FloatingPayload = {
      badge: React.ReactNode;
      title: string;
      meta: string;
      tags: string[];
      markdownBody: string | null;
      codeBody: string | null;
      rawCopyText: string;
      turn?: number;
      showMemoryExplorer?: boolean;
      showWiki?: boolean;
    };

    let payload: FloatingPayload | null = null;

    if (viewMode === "sequence") {
      const step = selectedStepId ? execModel.steps.find((s) => s.id === selectedStepId) ?? null : null;
      const detail = selectedStepId ? execModel.detailByStepId.get(selectedStepId) ?? null : null;
      if (step && detail) {
        if (detail.kind === "memory") {
          const primary = detail.memories[0];
          const sections =
            detail.memories.length > 0
              ? detail.memories
                  .map((m) => {
                    const header = detail.memories.length > 1 ? `### ${m.tier.toUpperCase()} · \`${m.key}\`\n\n` : "";
                    const boundary = m.generalizability ? `> **${tx("Boundary")}**: ${m.generalizability}\n\n` : "";
                    const body = m.fullContent || m.preview || "";
                    return `${header}${boundary}${body}`.trim();
                  })
                  .filter(Boolean)
                  .join("\n\n---\n\n")
              : "";
          const fullText = sections || detail.fullOutput || detail.outputPreview || "";
          const tags: string[] = [];
          for (const m of detail.memories) {
            if (m.generalizability && detail.memories.length === 1) {
              tags.push(`${tx("Boundary")}: ${m.generalizability}`);
            }
            for (const pk of m.parentKeys) tags.push(`↑ ${pk}`);
            for (const st of m.sourceTitles) tags.push(`${tx("Ref")}: ${st}`);
          }
          payload = {
            badge: primary ? (
              <span className={clsx(styles.chipTier, tierClass(primary.tier))}>
                {primary.tier.toUpperCase()}
              </span>
            ) : (
              <span className={styles.toolKindBadge}>{tx("Memory")}</span>
            ),
            title: step.title,
            meta: [
              `T${detail.turn + 1}`,
              detail.summary.op,
              detail.summary.autoRecall ? tx("Auto") : null,
              primary?.confidence != null ? `${Math.round(primary.confidence * 100)}%` : null,
              primary?.evidenceCount != null ? `${primary.evidenceCount} ev` : null,
            ]
              .filter(Boolean)
              .join(" · "),
            tags,
            markdownBody: sections ? fullText : null,
            codeBody: sections ? null : fullText,
            rawCopyText: fullText,
            turn: detail.turn,
            showMemoryExplorer: true,
          };
        } else if (detail.kind === "wiki") {
          const primary = detail.wikiPages[0];
          const sections =
            detail.wikiPages.length > 0
              ? detail.wikiPages
                  .map((w) => {
                    const header = detail.wikiPages.length > 1 ? `### ${w.title}\n\n` : "";
                    const body = w.fullContent || w.snippet || "";
                    return `${header}${body}`.trim();
                  })
                  .filter(Boolean)
                  .join("\n\n---\n\n")
              : "";
          const fullText = sections || detail.fullOutput || detail.outputPreview || "";
          payload = {
            badge: <span className={styles.wikiBadge}>{tx("Wiki")}</span>,
            title: step.title,
            meta: [
              `T${detail.turn + 1}`,
              detail.summary.op,
              primary ? (primary.space === "global" ? tx("Global") : tx("Project")) : null,
              primary?.kind,
            ]
              .filter(Boolean)
              .join(" · "),
            tags: detail.wikiPages.length > 1 ? detail.wikiPages.map((w) => w.title) : [],
            markdownBody: sections ? fullText : null,
            codeBody: sections ? null : fullText,
            rawCopyText: fullText,
            turn: detail.turn,
            showWiki: true,
          };
        } else if (detail.kind === "tool") {
          const dur = formatTraceDuration(detail.durationMs);
          const output = detail.fullOutput || detail.outputPreview || "";
          const body = detail.command
            ? `$ ${detail.command}${output ? `\n\n${output}` : ""}`
            : output;
          payload = {
            badge: (
              <span className={clsx(styles.toolKindBadge, detail.status === "failed" && styles.toolKindFailed)}>
                {step.badge || detail.toolKind}
              </span>
            ),
            title: detail.title,
            meta: [
              `T${detail.turn + 1}`,
              detail.status,
              dur || null,
              detail.diffCount > 0 ? `${detail.diffCount} ${tx("diffs")}` : null,
            ]
              .filter(Boolean)
              .join(" · "),
            tags: detail.locations.slice(0, 8),
            markdownBody: null,
            codeBody: body || tx("No output recorded."),
            rawCopyText: body,
            turn: detail.turn,
          };
        } else if (detail.kind === "subagent") {
          const dur = formatTraceDuration(detail.durationMs);
          const parts: string[] = [];
          if (detail.prompt) parts.push(`**${tx("Prompt")}**\n\n${detail.prompt}`);
          if (detail.reply) parts.push(`**${tx("Reply")}**\n\n${detail.reply}`);
          if (detail.error) parts.push(`**${tx("Error")}**\n\n${detail.error}`);
          const body = parts.join("\n\n---\n\n");
          payload = {
            badge: (
              <span className={clsx(styles.toolKindBadge, detail.status === "failed" && styles.toolKindFailed)}>
                {tx("Subagent")}
              </span>
            ),
            title: detail.title,
            meta: [
              `T${detail.turn + 1}`,
              detail.status,
              detail.toolCount > 0 ? `${detail.toolCount} ${tx("tools")}` : null,
              dur || null,
            ]
              .filter(Boolean)
              .join(" · "),
            tags: [],
            markdownBody: body || null,
            codeBody: body ? null : tx("No output recorded."),
            rawCopyText: body,
            turn: detail.turn,
          };
        } else {
          payload = {
            badge: (
              <span className={styles.toolKindBadge}>
                {detail.kind === "reply" ? tx("Reply") : tx("Prompt")}
              </span>
            ),
            title: `T${detail.turn + 1} · ${detail.kind === "reply" ? tx("Agent Outcome") : tx("User Turn")}`,
            meta: `T${detail.turn + 1}`,
            tags: detail.kind === "prompt" ? detail.attachments : [],
            markdownBody: detail.text || null,
            codeBody: detail.text ? null : tx("No content recorded."),
            rawCopyText: detail.text || "",
            turn: detail.turn,
          };
        }
      }
    } else if (selectedId) {
      const mem = model.memoryByNodeId.get(selectedId);
      const wiki = model.wikiByNodeId.get(selectedId);
      const turnSummary = model.turnByNodeId.get(selectedId) ?? model.outcomeByNodeId.get(selectedId);
      if (mem) {
        const body = mem.fullContent || mem.preview || "";
        const tags: string[] = [];
        if (mem.generalizability) tags.push(`${tx("Boundary")}: ${mem.generalizability}`);
        for (const pk of mem.parentKeys) tags.push(`↑ ${pk}`);
        for (const st of mem.sourceTitles) tags.push(`${tx("Ref")}: ${st}`);
        payload = {
          badge: (
            <span className={clsx(styles.chipTier, tierClass(mem.tier))}>
              {mem.tier.toUpperCase()}
            </span>
          ),
          title: mem.key,
          meta: [
            mem.projectName,
            mem.confidence != null ? `${Math.round(mem.confidence * 100)}%` : null,
            mem.evidenceCount != null ? `${mem.evidenceCount} ev` : null,
            mem.ops.join(", "),
          ]
            .filter(Boolean)
            .join(" · "),
          tags,
          markdownBody: body || null,
          codeBody: body ? null : tx("No content recorded."),
          rawCopyText: body,
          turn: mem.turns[0],
          showMemoryExplorer: true,
        };
      } else if (wiki) {
        const body = wiki.fullContent || wiki.snippet || "";
        payload = {
          badge: <span className={styles.wikiBadge}>{tx("Wiki")}</span>,
          title: wiki.title,
          meta: [
            wiki.space === "global" ? tx("Global") : tx("Project"),
            wiki.kind,
            wiki.ops.join(", "),
          ]
            .filter(Boolean)
            .join(" · "),
          tags: [],
          markdownBody: body || null,
          codeBody: body ? null : tx("No content recorded."),
          rawCopyText: body,
          turn: wiki.turns[0],
          showWiki: true,
        };
      } else if (turnSummary) {
        const isOutcome = model.outcomeByNodeId.has(selectedId);
        const body = isOutcome
          ? turnSummary.agentReply || tx("No reply recorded yet.")
          : turnSummary.userPrompt || tx("User prompt");
        payload = {
          badge: (
            <span className={styles.toolKindBadge}>
              {isOutcome ? tx("Reply") : tx("Prompt")}
            </span>
          ),
          title: `T${turnSummary.turn + 1} · ${isOutcome ? tx("Agent Outcome") : tx("User Turn")}`,
          meta: `${turnSummary.memories.length} ${tx("Memory")} · ${turnSummary.wikiPages.length} ${tx("Wiki")}`,
          tags: [],
          markdownBody: body,
          codeBody: null,
          rawCopyText: body,
          turn: turnSummary.turn,
        };
      }
    }

    if (!payload) return null;

    return (
      <div
        className={styles.floatingCard}
        role="dialog"
        aria-label={payload.title}
        data-testid="trace-floating-fulltext"
      >
        <div className={styles.floatingCardHeader}>
          <div className={styles.floatingTitleGroup}>
            {payload.badge}
            <span className={styles.floatingTitle} title={payload.title}>
              {payload.title}
            </span>
            {payload.meta && <span className={styles.detailMeta}>{payload.meta}</span>}
          </div>
          <div className={styles.floatingActions}>
            {payload.rawCopyText && (
              <Button
                size="small"
                variant="ghost"
                onClick={() => handleCopyFloating(payload.rawCopyText)}
              >
                <Icon name={copiedFloating ? "check" : "copy"} size={12} />
                <span>{copiedFloating ? <T>Copied</T> : <T>Copy</T>}</span>
              </Button>
            )}
            {onJumpToTurn && payload.turn != null && (
              <Button
                size="small"
                variant="secondary"
                onClick={() => {
                  onJumpToTurn(payload.turn!);
                  onClose();
                }}
              >
                {tx("Jump to")} T{payload.turn + 1}
              </Button>
            )}
            {payload.showMemoryExplorer && (
              <Button size="small" variant="secondary" onClick={() => setMemoryExplorerOpen(true)}>
                <T>Memory Explorer</T>
              </Button>
            )}
            {payload.showWiki && (
              <Button
                size="small"
                variant="secondary"
                onClick={() => {
                  void executeAction("knowledge.open");
                  onClose();
                }}
              >
                <T>Open LLM Wiki</T>
              </Button>
            )}
            <IconButton
              icon="close"
              size="small"
              iconSize={12}
              className={styles.floatingCloseBtn}
              aria-label={tx("Close full text")}
              title={tx("Close")}
              onClick={() => setFloatingOpen(false)}
            />
          </div>
        </div>
        {payload.tags.length > 0 && (
          <div className={styles.floatingTags}>
            {payload.tags.map((tag, i) => (
              // oxlint-disable-next-line react/no-array-index-key -- items may repeat or are positional; index is the stable identity
              <span key={`${tag}:${i}`} className={styles.detailTag}>
                {tag}
              </span>
            ))}
          </div>
        )}
        <div className={styles.floatingCardBody}>
          {payload.markdownBody != null ? (
            <div className={styles.floatingMarkdown}>
              <Markdown text={payload.markdownBody} cwd={task.cwd} />
            </div>
          ) : (
            <pre className={styles.floatingPre}>{payload.codeBody}</pre>
          )}
        </div>
      </div>
    );
  };

  return (
    <>
      <Dialog
        open
        onClose={onClose}
        title={tx("Agent Knowledge Inference Chain")}
        width={1040}
        resizable="both"
        minWidth={680}
        minHeight={440}
        className={styles.chainDialog}
        buttons={[{ label: tx("Close"), role: "cancel", onClick: onClose }]}
      >
        <div className={styles.dialogBody}>
          <div className={styles.headerBar}>
            <div className={styles.headerMeta}>
              <span className={styles.agentPill}>
                <Icon name={providerIcon(task.provider)} size={13} />
                <span>{agentLabel}</span>
              </span>
              <span className={styles.taskTitle} title={task.title}>
                {task.title}
              </span>
              {activeIntent && <span className={styles.intentMeta}>{activeIntent}</span>}
            </div>
            <div className={styles.headerActions}>
              <div className={styles.viewTabs} role="tablist" aria-label={tx("Inference Chain")}>
                <button
                  type="button"
                  role="tab"
                  aria-selected={viewMode === "sequence"}
                  className={clsx(styles.viewTab, viewMode === "sequence" && styles.viewTabActive)}
                  onClick={() => setViewMode("sequence")}
                >
                  <T>Execution Trace</T>
                </button>
                <button
                  type="button"
                  role="tab"
                  aria-selected={viewMode === "lineage"}
                  className={clsx(styles.viewTab, viewMode === "lineage" && styles.viewTabActive)}
                  onClick={() => setViewMode("lineage")}
                >
                  <T>Knowledge Lineage</T>
                </button>
              </div>
              <Button size="small" variant="secondary" onClick={() => setMemoryExplorerOpen(true)}>
                <Icon name="book" size={12} />
                <span>
                  <T>Memory Explorer</T>
                </span>
              </Button>
              <Button
                size="small"
                variant="secondary"
                onClick={() => {
                  void executeAction("knowledge.open");
                  onClose();
                }}
              >
                <Icon name="search" size={12} />
                <span>
                  <T>LLM Wiki</T>
                </span>
              </Button>
            </div>
          </div>

          <div className={styles.chainCanvas}>
            {viewMode === "sequence" ? (
              <ExecutionTrace
                title={tx("Chronological Execution Trace")}
                subtitle={tx("Exact calling sequence across Shared Memory, LLM Wiki, Tools, and Replies")}
                lanes={execModel.lanes}
                groups={execModel.groups}
                steps={execModel.steps}
                metrics={execModel.metrics}
                selectedStepId={selectedStepId}
                onSelectStep={handleSelectStep}
                labels={traceLabels}
                renderSelectedFooter={renderExecutionFooter}
                emptyState={tx(
                  "No execution steps yet. Once the agent invokes tools, Shared Memory, or LLM Wiki, the chronological trace will appear here.",
                )}
              />
            ) : (
              <InferenceChain
                title={tx("Knowledge Grounding & Lineage")}
                subtitle={tx("Trace how Shared Memory (L1–L3) and LLM Wiki grounded each turn of this agent")}
                columns={model.columns}
                nodes={model.nodes}
                edges={model.edges}
                metrics={model.metrics}
                selectedNodeId={selectedId}
                onSelectNode={handleSelectLineageNode}
                renderSelectedFooter={renderFooter}
                emptyState={tx(
                  "No conversation turns yet. Once the agent queries Shared Memory or LLM Wiki, the live inference chain will appear here.",
                )}
              />
            )}
            {renderFloatingFullText()}
          </div>
        </div>
      </Dialog>
      <ThoughtMemoryExplorerDialog
        open={memoryExplorerOpen}
        onClose={() => setMemoryExplorerOpen(false)}
      />
    </>
  );
}
