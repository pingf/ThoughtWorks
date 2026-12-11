/**
 * Dynamic execution dataflow graph visualizer, state-machine controller, and per-node feedback
 * collector for ThoughtWorker sessions.
 */
import clsx from "clsx";
import { Button, Checkbox, Dialog, Icon, IconButton, Select, Spinner } from "dishui/host";
import { useMemo, useState } from "react";
import type {
  FeedbackKind,
  WorkflowControlAction,
  WorkflowGraph,
  WorkflowGraphStatus,
  WorkflowNode,
  WorkflowNodeStatus,
} from "@/bindings";
import { formatMessage, useTx } from "@/platform/i18n";
import { T } from "@/ui";
import { notifications } from "@/workbench/contributions";
import { providerIcon } from "../model";
import {
  controlWorkflowGraph,
  openTask,
  rerunWorkflowNode,
  submitWorkflowFeedback,
} from "../store";
import {
  computeWorkflowStats,
  contractSummaryLabel,
  edgeConditionLabel,
  formatNodeDuration,
  layoutWorkflowGraph,
  waitConditionLabel,
} from "../workflowLayout";
import { useNow } from "./shared";
import styles from "./WorkflowGraphView.module.css";

function graphStatusClass(status: WorkflowGraphStatus): string | undefined {
  switch (status) {
    case "running":
      return styles.statusRunning;
    case "completed":
      return styles.statusCompleted;
    case "waitingFeedback":
      return styles.statusWaitingFeedback;
    case "failed":
      return styles.statusFailed;
    case "planned":
      return styles.statusPlanned;
    default:
      return undefined;
  }
}

function graphStatusLabel(status: WorkflowGraphStatus, tx: (s: string) => string): string {
  switch (status) {
    case "planned":
      return tx("Planned");
    case "running":
      return tx("Running");
    case "paused":
      return tx("Paused");
    case "waitingFeedback":
      return tx("Waiting Feedback");
    case "completed":
      return tx("Completed");
    case "failed":
      return tx("Failed");
    case "cancelled":
      return tx("Cancelled");
  }
}

function nodeStatusIcon(status: WorkflowNodeStatus | undefined) {
  switch (status ?? "pending") {
    case "running":
      return <Spinner size={12} />;
    case "completed":
      return <Icon name="check" size={12} />;
    case "waitingFeedback":
      return <Icon name="warning" size={12} />;
    case "failed":
      return <Icon name="close" size={12} />;
    case "skipped":
    case "cancelled":
      return <Icon name="minus" size={12} />;
    case "ready":
      return <Icon name="play" size={11} />;
    default:
      return <Icon name="clock" size={11} />;
  }
}

function nodeCardClass(status: WorkflowNodeStatus | undefined): string | undefined {
  switch (status ?? "pending") {
    case "running":
      return styles.nodeRunning;
    case "completed":
      return styles.nodeCompleted;
    case "waitingFeedback":
      return styles.nodeWaitingFeedback;
    case "failed":
      return styles.nodeFailed;
    case "skipped":
    case "cancelled":
      return styles.nodeSkipped;
    default:
      return undefined;
  }
}

function formatClockTime(ms: number | null | undefined): string {
  if (ms == null) return "—";
  const d = new Date(ms);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
}

/** Compact toolbar trigger in SessionComposer for ThoughtWorker sessions with workflow graphs. */
export function WorkflowGraphButton({
  graphs,
  disabled = false,
  onOpen,
}: {
  graphs: readonly WorkflowGraph[];
  disabled?: boolean;
  onOpen: () => void;
}) {
  const tx = useTx();
  const latest = graphs[0];
  if (!latest) return null;
  const stats = computeWorkflowStats(latest);
  const isLive = latest.status === "running";
  const isWaiting = latest.status === "waitingFeedback";

  return (
    <Button
      variant="ghost"
      size="small"
      disabled={disabled}
      className={clsx(styles.trigger, (isLive || isWaiting) && styles.triggerActive)}
      title={formatMessage(tx("Workflow dataflow graph: {title} ({done}/{total})"), {
        title: latest.title,
        done: stats.completed,
        total: stats.total,
      })}
      aria-label={tx("Workflow Graph")}
      data-testid="workflow-graph-trigger"
      onClick={onOpen}
    >
      <Icon name="branch" size={13} />
      <span>
        <T>Workflow</T>
      </span>
      <span className={styles.triggerCount}>
        {stats.completed}/{stats.total}
      </span>
      {(isLive || isWaiting) && (
        <span className={clsx(styles.pulseDot, isWaiting && styles.pulseDotWarn)} aria-hidden />
      )}
    </Button>
  );
}

/** Live docked workflow graph panel shown directly inside a ThoughtWorker session. */
export function WorkflowGraphDock({
  graphs,
  onOpenDialog,
}: {
  graphs: readonly WorkflowGraph[];
  onOpenDialog: () => void;
}) {
  const tx = useTx();
  const [selectedGraphId, setSelectedGraphId] = useState<string | null>(null);
  const [collapsed, setCollapsed] = useState(false);

  const activeGraph = useMemo(
    () => graphs.find((g) => g.id === selectedGraphId) ?? graphs[0] ?? null,
    [graphs, selectedGraphId],
  );

  if (!activeGraph) return null;
  const stats = computeWorkflowStats(activeGraph);
  const pct = stats.total > 0 ? Math.round(((stats.completed + stats.skipped) / stats.total) * 100) : 0;

  const handleControl = async (action: WorkflowControlAction) => {
    try {
      await controlWorkflowGraph(activeGraph.id, action);
    } catch (e) {
      notifications().notify({
        level: "error",
        title: tx("Workflow control failed"),
        body: e instanceof Error ? e.message : String(e),
      });
    }
  };

  return (
    <section className={styles.dock} data-testid="workflow-graph-dock" aria-label={tx("Execution Dataflow Graph")}>
      <div className={clsx(styles.dockHeader, collapsed && styles.dockHeaderCollapsed)}>
        <div className={styles.dockHeaderLeft}>
          <button
            type="button"
            className={styles.collapseToggle}
            aria-expanded={!collapsed}
            onClick={() => setCollapsed((v) => !v)}
          >
            <Icon name={collapsed ? "chevron-right" : "chevron-down"} size={12} />
            <Icon name="branch" size={13} />
            <span className={styles.dockTitle}>{activeGraph.title}</span>
          </button>
          <span className={clsx(styles.statusPill, graphStatusClass(activeGraph.status))}>
            {activeGraph.status === "running" && <Spinner size={10} />}
            <span>{graphStatusLabel(activeGraph.status, tx)}</span>
          </span>
          <span className={styles.dockStats}>
            <span>
              {stats.completed}/{stats.total}
            </span>
            {stats.waitingFeedback > 0 && (
              <span>
                · {formatMessage(tx("{count} waiting feedback"), { count: stats.waitingFeedback })}
              </span>
            )}
            {stats.feedbackCount > 0 && (
              <span>
                · {formatMessage(tx("{count} feedback"), { count: stats.feedbackCount })}
              </span>
            )}
          </span>
        </div>

        <div className={styles.dockActions}>
          {graphs.length > 1 && (
            <Select
              aria-label={tx("Select workflow graph")}
              value={activeGraph.id}
              options={graphs.map((g) => ({ value: g.id, label: g.title }))}
              onChange={setSelectedGraphId}
            />
          )}
          {activeGraph.status === "planned" && (
            <Button size="small" variant="primary" icon="play" onClick={() => void handleControl("approve")}>
              <T>Approve & Execute</T>
            </Button>
          )}
          {activeGraph.status === "running" && (
            <Button size="small" icon="pause" onClick={() => void handleControl("pause")}>
              <T>Pause</T>
            </Button>
          )}
          {activeGraph.status === "paused" && (
            <Button size="small" variant="primary" icon="play" onClick={() => void handleControl("resume")}>
              <T>Resume</T>
            </Button>
          )}
          {(activeGraph.status === "running" ||
            activeGraph.status === "paused" ||
            activeGraph.status === "waitingFeedback") && (
            <IconButton
              icon="stop"
              size="small"
              title={tx("Cancel Workflow")}
              aria-label={tx("Cancel Workflow")}
              onClick={() => void handleControl("cancel")}
            />
          )}
          <IconButton
            icon="search"
            size="small"
            title={tx("Open Full Workflow Inspector")}
            aria-label={tx("Open Full Workflow Inspector")}
            onClick={onOpenDialog}
          />
        </div>
      </div>

      <div className={styles.progressTrack} aria-hidden>
        <div
          className={clsx(
            styles.progressFill,
            activeGraph.status === "completed" && styles.progressFillSuccess,
            activeGraph.status === "waitingFeedback" && styles.progressFillWarn,
            activeGraph.status === "failed" && styles.progressFillDanger,
          )}
          style={{ width: `${pct}%` }}
        />
      </div>

      {!collapsed && <WorkflowGraphCanvas graph={activeGraph} />}
    </section>
  );
}

/** Full-screen modal dialog for inspecting large execution graphs, state transition timeline, and feedback. */
export function WorkflowGraphDialog({
  open,
  onClose,
  graphs,
}: {
  open: boolean;
  onClose: () => void;
  graphs: readonly WorkflowGraph[];
}) {
  const tx = useTx();
  const [selectedGraphId, setSelectedGraphId] = useState<string | null>(null);
  const [viewMode, setViewMode] = useState<"graph" | "timeline">("graph");

  const activeGraph = useMemo(
    () => graphs.find((g) => g.id === selectedGraphId) ?? graphs[0] ?? null,
    [graphs, selectedGraphId],
  );

  if (!open || !activeGraph) return null;

  const handleControl = async (action: WorkflowControlAction) => {
    try {
      await controlWorkflowGraph(activeGraph.id, action);
    } catch (e) {
      notifications().notify({
        level: "error",
        title: tx("Workflow control failed"),
        body: e instanceof Error ? e.message : String(e),
      });
    }
  };

  return (
    <Dialog open={open} onClose={onClose} title={tx("Execution Dataflow Graph")}>
      <div className={styles.dialogBody}>
        <div className={styles.graphSwitcher}>
          <div className={styles.viewModeTabs}>
            <button
              type="button"
              className={clsx(styles.inspectorTab, viewMode === "graph" && styles.inspectorTabActive)}
              onClick={() => setViewMode("graph")}
            >
              <T>Dataflow Graph</T>
            </button>
            <button
              type="button"
              className={clsx(styles.inspectorTab, viewMode === "timeline" && styles.inspectorTabActive)}
              onClick={() => setViewMode("timeline")}
            >
              {formatMessage(tx("State Timeline ({count})"), { count: (activeGraph.events ?? []).length })}
            </button>
          </div>
          <div className={styles.dockActions}>
            {graphs.length > 1 && (
              <Select
                aria-label={tx("Select workflow graph")}
                value={activeGraph.id}
                options={graphs.map((g) => ({ value: g.id, label: g.title }))}
                onChange={setSelectedGraphId}
              />
            )}
            {activeGraph.status === "planned" && (
              <Button size="small" variant="primary" icon="play" onClick={() => void handleControl("approve")}>
                <T>Approve & Execute</T>
              </Button>
            )}
            {activeGraph.status === "running" && (
              <Button size="small" icon="pause" onClick={() => void handleControl("pause")}>
                <T>Pause</T>
              </Button>
            )}
            {activeGraph.status === "paused" && (
              <Button size="small" variant="primary" icon="play" onClick={() => void handleControl("resume")}>
                <T>Resume</T>
              </Button>
            )}
          </div>
        </div>

        {viewMode === "graph" ? (
          <WorkflowGraphCanvas graph={activeGraph} dialogMode />
        ) : (
          <div className={clsx(styles.workspace, styles.workspaceDialog)}>
            <div className={styles.timelineList}>
              {(activeGraph.events ?? []).length === 0 ? (
                <span className={styles.dockStats}>
                  <T>No state transitions recorded yet.</T>
                </span>
              ) : (
                [...(activeGraph.events ?? [])].reverse().map((ev) => (
                  <div key={ev.id} className={styles.timelineRow}>
                    <span className={styles.timelineTime}>{formatClockTime(ev.atMs)}</span>
                    <span className={styles.timelineTransition}>
                      {ev.nodeId ? `${ev.nodeId}: ` : ""}
                      {ev.fromState} → {ev.toState}
                    </span>
                    <span className={styles.timelineDetail}>{ev.detail}</span>
                  </div>
                ))
              )}
            </div>
          </div>
        )}
      </div>
    </Dialog>
  );
}

function WorkflowGraphCanvas({
  graph,
  dialogMode = false,
}: {
  graph: WorkflowGraph;
  dialogMode?: boolean;
}) {
  const tx = useTx();
  const [zoom, setZoom] = useState(1);
  const [selectedNodeId, setSelectedNodeId] = useState<string | null>(null);
  const [dismissedGateId, setDismissedGateId] = useState<string | null>(null);
  const hasRunning = graph.nodes.some((n) => n.status === "running");
  const nowMs = useNow(hasRunning ? 1000 : 0);

  const waitingGateId = graph.nodes.find((n) => n.status === "waitingFeedback")?.id ?? null;
  const activeNodeId =
    selectedNodeId ?? (waitingGateId && waitingGateId !== dismissedGateId ? waitingGateId : null);

  const layout = useMemo(() => layoutWorkflowGraph(graph), [graph]);
  const incomingCounts = useMemo(() => {
    const counts = new Map<string, number>();
    for (const e of graph.edges) {
      if (!e.isFeedbackEdge) {
        counts.set(e.to, (counts.get(e.to) ?? 0) + 1);
      }
    }
    return counts;
  }, [graph.edges]);

  const selectedNode = useMemo(
    () => graph.nodes.find((n) => n.id === activeNodeId) ?? null,
    [graph.nodes, activeNodeId],
  );

  return (
    <div className={clsx(styles.workspace, dialogMode && styles.workspaceDialog)}>
      <div className={styles.canvasWrap}>
        <div
          className={styles.canvasInner}
          style={{
            width: layout.width * zoom,
            height: layout.height * zoom,
          }}
        >
          <div style={{ transform: `scale(${zoom})`, transformOrigin: "0 0", width: layout.width, height: layout.height, position: "relative" }}>
            <svg className={styles.svgLayer} width={layout.width} height={layout.height}>
              <defs>
                <marker id="wf-arrow" viewBox="0 0 10 10" refX="8" refY="5" markerWidth="6" markerHeight="6" orient="auto-start-reverse">
                  <path d="M 0 1 L 10 5 L 0 9 z" fill="currentColor" />
                </marker>
              </defs>
              {layout.edges.map(({ edge, path, labelX, labelY, isFeedback }) => {
                const condLabel = edgeConditionLabel(edge.condition);
                const text = [edge.label || edge.dataKey || "", condLabel ? `(${condLabel})` : ""]
                  .filter(Boolean)
                  .join(" ");
                const edgeClass = clsx(
                  styles.edgePath,
                  isFeedback && styles.edgeFeedback,
                  !isFeedback && edge.state === "satisfied" && styles.edgeSatisfied,
                  !isFeedback && edge.state === "active" && styles.edgeActive,
                  !isFeedback && edge.state === "transferred" && styles.edgeTransferred,
                  !isFeedback && edge.state === "notTaken" && styles.edgeNotTaken,
                );
                const boxWidth = Math.max(46, text.length * 6.2 + 12);
                return (
                  <g key={edge.id}>
                    <path d={path} className={edgeClass} markerEnd="url(#wf-arrow)" />
                    {text && (
                      <g className={styles.edgeLabelGroup}>
                        <rect
                          x={labelX - boxWidth / 2}
                          y={labelY - 9}
                          width={boxWidth}
                          height={18}
                          rx={4}
                          className={styles.edgeLabelBg}
                        />
                        <text x={labelX} y={labelY + 3} textAnchor="middle" className={styles.edgeLabelText}>
                          {text}
                        </text>
                      </g>
                    )}
                  </g>
                );
              })}
            </svg>

            {layout.nodes.map(({ node, x, y, width, height }) => {
              const incoming = incomingCounts.get(node.id) ?? 0;
              const waitCond = node.waitCondition ?? { type: "all" as const };
              const showWait = incoming > 1 || waitCond.type !== "all";
              const contractBadge = contractSummaryLabel(node.returnContract);
              const duration = formatNodeDuration(node.startedMs, node.endedMs, nowMs);
              const nodeFeedback = node.feedback ?? [];
              const attempt = node.attempt ?? 0;

              return (
                <button
                  key={node.id}
                  type="button"
                  data-testid={`workflow-node-${node.id}`}
                  className={clsx(
                    styles.nodeCard,
                    nodeCardClass(node.status),
                    activeNodeId === node.id && styles.nodeSelected,
                  )}
                  style={{ left: x, top: y, width, height }}
                  onClick={() => {
                    if (activeNodeId === node.id) {
                      setSelectedNodeId(null);
                      setDismissedGateId(node.id);
                    } else {
                      setSelectedNodeId(node.id);
                    }
                  }}
                >
                  <div className={styles.nodeTop}>
                    <div className={styles.nodeTitleWrap}>
                      {nodeStatusIcon(node.status)}
                      <span className={styles.nodeTitle} title={node.title}>
                        {node.title}
                      </span>
                    </div>
                    {duration && <span className={styles.nodeDuration}>{duration}</span>}
                  </div>

                  <div className={styles.nodeMeta}>
                    {showWait && (
                      <span className={clsx(styles.metaPill, styles.metaPillWait)}>
                        {waitConditionLabel(waitCond)}
                      </span>
                    )}
                    {contractBadge && (
                      <span
                        className={clsx(
                          styles.metaPill,
                          node.returnValidation &&
                            (node.returnValidation.valid ? styles.metaPillValid : styles.metaPillWarn),
                        )}
                      >
                        {contractBadge}
                      </span>
                    )}
                    {nodeFeedback.length > 0 && (
                      <span className={clsx(styles.metaPill, styles.metaPillWarn)}>
                        {formatMessage(tx("{count} fb"), { count: nodeFeedback.length })}
                      </span>
                    )}
                  </div>

                  <div className={styles.nodeBottom}>
                    <span className={styles.nodeAgent}>
                      {node.provider ? (
                        <>
                          <Icon name={providerIcon(node.provider)} size={11} />
                          <span>{node.provider}</span>
                        </>
                      ) : (
                        <span>{node.kind}</span>
                      )}
                    </span>
                    <span>
                      {attempt > 1 ? `#${attempt}` : node.id}
                    </span>
                  </div>
                </button>
              );
            })}
          </div>
        </div>

        <div className={styles.zoomBar}>
          <IconButton
            icon="minus"
            size="small"
            title={tx("Zoom Out")}
            aria-label={tx("Zoom Out")}
            onClick={() => setZoom((z) => Math.max(0.6, +(z - 0.1).toFixed(2)))}
          />
          <span className={styles.zoomLabel}>{Math.round(zoom * 100)}%</span>
          <IconButton
            icon="plus"
            size="small"
            title={tx("Zoom In")}
            aria-label={tx("Zoom In")}
            onClick={() => setZoom((z) => Math.min(1.5, +(z + 0.1).toFixed(2)))}
          />
        </div>
      </div>

      {selectedNode && (
        <NodeInspector
          graph={graph}
          node={selectedNode}
          onClose={() => {
            setSelectedNodeId(null);
            setDismissedGateId(selectedNode.id);
          }}
        />
      )}
    </div>
  );
}

function NodeInspector({
  graph,
  node,
  onClose,
}: {
  graph: WorkflowGraph;
  node: WorkflowNode;
  onClose: () => void;
}) {
  const tx = useTx();
  const [tab, setTab] = useState<"overview" | "output" | "feedback">(
    node.status === "waitingFeedback" ? "feedback" : "overview",
  );
  const [fbKind, setFbKind] = useState<FeedbackKind>(
    node.status === "waitingFeedback" ? "approve" : "comment",
  );
  const [fbMessage, setFbMessage] = useState("");
  const [fbRerun, setFbRerun] = useState(false);
  const [submitting, setSubmitting] = useState(false);

  const handleSubmitFeedback = async (overrideKind?: FeedbackKind, overrideRerun?: boolean) => {
    const kind = overrideKind ?? fbKind;
    const rerun = overrideRerun ?? fbRerun;
    const msg =
      fbMessage.trim() ||
      (kind === "approve"
        ? tx("Approved")
        : kind === "reject"
          ? tx("Rejected")
          : kind === "requestRevision"
            ? tx("Revision requested")
            : "");
    if (!msg) return;
    setSubmitting(true);
    try {
      await submitWorkflowFeedback(graph.id, node.id, kind, msg, rerun);
      setFbMessage("");
      setFbRerun(false);
    } catch (e) {
      notifications().notify({
        level: "error",
        title: tx("Failed to submit node feedback"),
        body: e instanceof Error ? e.message : String(e),
      });
    } finally {
      setSubmitting(false);
    }
  };

  const handleQuickRerun = async () => {
    setSubmitting(true);
    try {
      await rerunWorkflowNode(graph.id, node.id, fbMessage.trim() || undefined);
      setFbMessage("");
    } catch (e) {
      notifications().notify({
        level: "error",
        title: tx("Failed to re-run node"),
        body: e instanceof Error ? e.message : String(e),
      });
    } finally {
      setSubmitting(false);
    }
  };

  const payloads = Object.entries(node.inputPayloads ?? {});

  return (
    <aside className={styles.inspector} data-testid="workflow-node-inspector">
      <div className={styles.inspectorHeader}>
        <div className={styles.inspectorTitleWrap}>
          <span className={styles.inspectorTitle} title={node.title}>
            {node.title}
          </span>
          <span className={styles.dockStats}>
            {node.provider ? `${node.provider} · ` : `${node.kind} · `}
            {waitConditionLabel(node.waitCondition)}
          </span>
        </div>
        <IconButton icon="close" size="small" title={tx("Close")} aria-label={tx("Close")} onClick={onClose} />
      </div>

      <div className={styles.inspectorTabs}>
        <button
          type="button"
          className={clsx(styles.inspectorTab, tab === "overview" && styles.inspectorTabActive)}
          onClick={() => setTab("overview")}
        >
          <T>Dataflow</T>
        </button>
        <button
          type="button"
          className={clsx(styles.inspectorTab, tab === "output" && styles.inspectorTabActive)}
          onClick={() => setTab("output")}
        >
          <T>Output</T>
        </button>
        <button
          type="button"
          className={clsx(styles.inspectorTab, tab === "feedback" && styles.inspectorTabActive)}
          onClick={() => setTab("feedback")}
        >
          {formatMessage(tx("Feedback ({count})"), { count: (node.feedback ?? []).length })}
        </button>
      </div>

      <div className={styles.inspectorBody}>
        {node.status === "waitingFeedback" && (
          <div className={styles.gateBanner}>
            <span className={styles.gateBannerTitle}>
              <T>Node is waiting for your feedback</T>
            </span>
            <div className={styles.gateBannerActions}>
              <Button
                size="small"
                variant="primary"
                disabled={submitting}
                onClick={() => void handleSubmitFeedback("approve", false)}
              >
                <T>Approve</T>
              </Button>
              <Button
                size="small"
                disabled={submitting}
                onClick={() => void handleSubmitFeedback("requestRevision", true)}
              >
                <T>Request Revision</T>
              </Button>
              <Button
                size="small"
                disabled={submitting}
                onClick={() => void handleSubmitFeedback("reject", false)}
              >
                <T>Reject</T>
              </Button>
            </div>
          </div>
        )}

        {tab === "overview" && (
          <>
            {node.taskId && (
              <div className={styles.detailBlock}>
                <Button size="small" icon="arrow-right" onClick={() => openTask(node.taskId!)}>
                  <T>Open Worker Session</T>
                </Button>
              </div>
            )}
            <div className={styles.detailBlock}>
              <span className={styles.detailLabel}>
                <T>Prompt Template</T>
              </span>
              <pre className={styles.preBox}>{node.prompt || "—"}</pre>
            </div>
            <div className={styles.detailBlock}>
              <span className={styles.detailLabel}>
                <T>Captured Upstream Dataflow</T>
              </span>
              {payloads.length === 0 ? (
                <span className={styles.dockStats}>
                  <T>No upstream data transferred yet.</T>
                </span>
              ) : (
                payloads.map(([key, value]) => (
                  <div key={key} className={styles.detailBlock}>
                    <span className={styles.detailLabel}>{key}</span>
                    <pre className={styles.preBox}>{value}</pre>
                  </div>
                ))
              )}
            </div>
            {node.error && (
              <div className={styles.detailBlock}>
                <span className={styles.detailLabel}>
                  <T>Error</T>
                </span>
                <pre className={styles.preBox}>{node.error}</pre>
              </div>
            )}
          </>
        )}

        {tab === "output" && (
          <>
            {node.returnValidation && (
              <div className={styles.detailBlock}>
                <span className={styles.detailLabel}>
                  <T>Return Contract Validation</T>
                </span>
                <span
                  className={clsx(
                    styles.statusPill,
                    node.returnValidation.valid ? styles.statusCompleted : styles.statusWaitingFeedback,
                  )}
                >
                  {node.returnValidation.valid ? <T>Valid</T> : <T>Contract Warnings</T>}
                  {node.returnValidation.truncated ? ` · ${tx("Truncated")}` : ""}
                </span>
                {(node.returnValidation.warnings ?? []).length > 0 && (
                  <pre className={styles.preBox}>{(node.returnValidation.warnings ?? []).join("\n")}</pre>
                )}
              </div>
            )}
            <div className={styles.detailBlock}>
              <span className={styles.detailLabel}>
                <T>Collected Output</T>
              </span>
              <pre className={styles.preBox}>{node.output || tx("No output yet.")}</pre>
            </div>
          </>
        )}

        {tab === "feedback" && (
          <>
            <div className={styles.feedbackList}>
              {(node.feedback ?? []).length === 0 ? (
                <span className={styles.dockStats}>
                  <T>No feedback collected on this node yet.</T>
                </span>
              ) : (
                (node.feedback ?? []).map((fb) => (
                  <div key={fb.id} className={styles.feedbackItem}>
                    <div className={styles.feedbackItemHead}>
                      <span>
                        {fb.author} ({fb.source} · {fb.kind})
                      </span>
                      <span>{formatClockTime(fb.createdMs)}</span>
                    </div>
                    <div className={styles.feedbackItemMsg}>{fb.message}</div>
                  </div>
                ))
              )}
            </div>

            <div className={styles.feedbackForm}>
              <Select
                aria-label={tx("Feedback Kind")}
                value={fbKind}
                options={[
                  { value: "approve", label: tx("Approve") },
                  { value: "requestRevision", label: tx("Request Revision") },
                  { value: "reject", label: tx("Reject") },
                  { value: "comment", label: tx("Comment") },
                ]}
                onChange={(v) => setFbKind(v as FeedbackKind)}
              />
              <textarea
                className={styles.textarea}
                aria-label={tx("Node Feedback")}
                placeholder={tx("Add review feedback, correction notes, or approval comment…")}
                value={fbMessage}
                onChange={(e) => setFbMessage(e.target.value)}
              />
              <Checkbox
                checked={fbRerun}
                label={tx("Re-run this node & downstream subgraph with feedback")}
                onChange={setFbRerun}
              />
              <div className={styles.feedbackFormActions}>
                <Button
                  size="small"
                  variant="primary"
                  disabled={submitting || (!fbMessage.trim() && fbKind === "comment")}
                  onClick={() => void handleSubmitFeedback()}
                >
                  <T>Submit Feedback</T>
                </Button>
                <Button size="small" disabled={submitting} onClick={() => void handleQuickRerun()}>
                  <T>Re-run Node</T>
                </Button>
              </div>
            </div>
          </>
        )}
      </div>
    </aside>
  );
}
