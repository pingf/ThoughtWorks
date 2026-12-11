/**
 * Hierarchical running-status flow graph for a Swarm.
 * Mirrors the visual language of `session/WorkflowGraphView.tsx` with dot-grid canvas,
 * elevated node cards, solid parent-child links, and animated dashed mention flows.
 */
import clsx from "clsx";
import { Icon, IconButton, Spinner, tooltipAttrs } from "dishui/host";
import { useId, useMemo, useRef, useState, type PointerEvent as ReactPointerEvent } from "react";
import type { AgentSwarm, AgentTask, ReturnValidationResult, SwarmMember, SwarmPost } from "@/bindings";
import { formatMessage, useTx } from "@/platform/i18n";
import { isMacHost } from "@/platform/keymap";
import { T } from "@/ui";
import { providerIcon } from "./model";
import { useAgents } from "./store";
import { SwarmAvatar } from "./SwarmAvatar";
import { SwarmGraphViewport, type SwarmGraphViewportHandle } from "./SwarmGraphViewport";
import { layoutSwarmFlow, type FlowNode, type FlowNodeOffset, type FlowNodeStatus } from "./swarmFlowLayout";
import styles from "./Swarm.module.css";

const NODE_DRAG_THRESHOLD_PX = 4;
const EMPTY_OFFSETS: ReadonlyMap<string, FlowNodeOffset> = new Map();

function statusLabel(status: FlowNodeStatus, tx: (s: string) => string): string {
  switch (status) {
    case "working":
      return tx("Working");
    case "waiting":
      return tx("Waiting");
    case "queued":
      return tx("Queued");
    case "needsInput":
      return tx("Needs Input");
    case "failed":
      return tx("Failed");
    case "done":
      return tx("Done");
    case "removed":
      return tx("Removed");
  }
}

function statusClass(status: FlowNodeStatus): string | undefined {
  switch (status) {
    case "working":
      return styles.flowNodeWorking;
    case "needsInput":
      return styles.flowNodeNeedsInput;
    case "failed":
      return styles.flowNodeFailed;
    case "done":
      return styles.flowNodeDone;
    case "queued":
      return styles.flowNodeQueued;
    case "removed":
      return styles.flowNodeRemoved;
    default:
      return undefined;
  }
}

function statusIcon(status: FlowNodeStatus) {
  switch (status) {
    case "working":
      return <Spinner size={11} />;
    case "done":
      return <Icon name="check" size={11} />;
    case "needsInput":
      return <Icon name="warning" size={11} />;
    case "failed":
      return <Icon name="close" size={11} />;
    case "removed":
      return <Icon name="minus" size={11} />;
    case "queued":
    case "waiting":
      return <Icon name="clock" size={11} />;
  }
}

function validationTooltip(validation: ReturnValidationResult | null, tx: (s: string) => string): string {
  if (!validation) return tx("Return contract validation failed");
  const details: string[] = [];
  if (validation.missingFields?.length) {
    details.push(
      formatMessage(tx("Missing fields: {fields}"), { fields: validation.missingFields.join(", ") }),
    );
  }
  if (validation.warnings?.length) {
    details.push(...validation.warnings);
  }
  if (validation.truncated) {
    details.push(tx("Output exceeded max length"));
  }
  return details.length > 0
    ? `${tx("Return contract validation failed")}: ${details.join(" · ")}`
    : tx("Return contract validation failed");
}

function kindBadgeClass(kind: NonNullable<FlowNode["latestKind"]>): string | undefined {
  switch (kind) {
    case "done":
      return styles.flowPillDone;
    case "blocked":
    case "silent":
    case "stall":
    case "warning":
      return styles.flowPillWarn;
    case "error":
      return styles.flowPillDanger;
    case "report":
      return styles.flowPillInfo;
  }
}

/**
 * Strips leading `@mentions` and `[kind]` prefixes so post excerpts read cleanly as card summaries.
 */
function cleanPostSummary(text: string): string {
  const cleaned = text
    .replace(/^(?:@[\w.-]+\s+)+/, "")
    .replace(/^\[(done|report|blocked|error|warning|stall|silent|approved)\]\s*/i, "")
    .replace(/\s+/g, " ")
    .trim();
  return cleaned || text.trim();
}

/**
 * Resolves the center summary text for a Swarm Flow card:
 * prioritizes the member's declared `owns` responsibility so the card stays stable both while
 * working and after completion, falling back to the latest post excerpt or swarm title.
 */
function cardSummary(node: FlowNode, swarmTitle: string): string | null {
  const owns = node.member.owns?.trim();
  if (owns) return owns;
  if (node.latestPost?.text) {
    const excerpt = cleanPostSummary(node.latestPost.text);
    if (excerpt) return excerpt;
  }
  if (node.name === "coordinator" && swarmTitle.trim()) {
    return swarmTitle.trim();
  }
  return null;
}

/**
 * Returns a post-kind badge only when it conveys signal distinct from the top-right status badge
 * (e.g., never renders a duplicate `done` pill alongside `✓ Done`, or `error` alongside `Failed`).
 */
function distinctKindBadge(node: FlowNode): FlowNode["latestKind"] {
  const kind = node.latestKind;
  if (!kind) return null;
  if (kind === "done" && node.status === "done") return null;
  if (kind === "error" && node.status === "failed") return null;
  return kind;
}

export function SwarmFlow({
  swarm,
  posts,
  postCount,
  tasks,
  onSelectMember,
  onJump,
}: {
  swarm: AgentSwarm;
  posts: readonly SwarmPost[];
  postCount: number;
  tasks: ReadonlyMap<string, AgentTask>;
  onSelectMember: (member: SwarmMember) => void;
  onJump: (seq: number) => void;
}) {
  const tx = useTx();
  const providers = useAgents((s) => s.providers);
  const viewportRef = useRef<SwarmGraphViewportHandle>(null);
  const [offsetsState, setOffsetsState] = useState<{ swarmId: string; map: Map<string, FlowNodeOffset> }>(() => ({
    swarmId: swarm.id,
    map: new Map(),
  }));
  const [draggingState, setDraggingState] = useState<{ swarmId: string; name: string } | null>(null);
  const nodeOffsets = offsetsState.swarmId === swarm.id ? offsetsState.map : EMPTY_OFFSETS;
  const draggingNode = draggingState?.swarmId === swarm.id ? draggingState.name : null;
  const nodeDragRef = useRef<{
    swarmId: string;
    name: string;
    pointerId: number;
    startX: number;
    startY: number;
    originDx: number;
    originDy: number;
    moved: boolean;
  } | null>(null);
  const suppressClickRef = useRef<string | null>(null);
  const markerBase = useId().replace(/[^\w-]/g, "");
  const mentionMarker = `${markerBase}-flow-mention`;
  const latestMarker = `${markerBase}-flow-latest`;

  const layout = useMemo(
    () => layoutSwarmFlow(swarm, posts, tasks, { postCount, nodeOffsets }),
    [swarm, posts, tasks, postCount, nodeOffsets],
  );

  const providerName = (id: string) => providers.find((p) => p.id === id)?.name ?? id;

  const onNodePointerDown = (node: FlowNode, e: ReactPointerEvent<HTMLButtonElement>) => {
    // Allow Space+drag or middle-click to bubble up to the viewport for canvas panning.
    if (e.button !== 0 || (e.ctrlKey && isMacHost()) || e.currentTarget.closest("[data-space-pan]")) {
      return;
    }
    const existing = nodeOffsets.get(node.name);
    nodeDragRef.current = {
      swarmId: swarm.id,
      name: node.name,
      pointerId: e.pointerId,
      startX: e.clientX,
      startY: e.clientY,
      originDx: existing?.dx ?? 0,
      originDy: existing?.dy ?? 0,
      moved: false,
    };
  };

  const onContainerPointerMove = (e: ReactPointerEvent<HTMLDivElement>) => {
    const drag = nodeDragRef.current;
    if (!drag || drag.pointerId !== e.pointerId || drag.swarmId !== swarm.id) return;
    const rawDx = e.clientX - drag.startX;
    const rawDy = e.clientY - drag.startY;
    if (!drag.moved) {
      if (Math.hypot(rawDx, rawDy) < NODE_DRAG_THRESHOLD_PX) return;
      drag.moved = true;
      setDraggingState({ swarmId: swarm.id, name: drag.name });
      viewportRef.current?.markUserControlled();
      e.currentTarget.setPointerCapture?.(e.pointerId);
    }
    const zoom = viewportRef.current?.getZoom() || 1;
    const nextDx = drag.originDx + rawDx / zoom;
    const nextDy = drag.originDy + rawDy / zoom;
    const draggedName = drag.name;
    const currentSwarmId = swarm.id;
    setOffsetsState((prev) => {
      const base = prev.swarmId === currentSwarmId ? prev.map : new Map<string, FlowNodeOffset>();
      const next = new Map(base);
      next.set(draggedName, { dx: nextDx, dy: nextDy });
      return { swarmId: currentSwarmId, map: next };
    });
  };

  const endContainerNodeDrag = (e: ReactPointerEvent<HTMLDivElement>) => {
    const drag = nodeDragRef.current;
    if (!drag || drag.pointerId !== e.pointerId) return;
    nodeDragRef.current = null;
    setDraggingState(null);
    if (e.currentTarget.hasPointerCapture?.(e.pointerId)) {
      e.currentTarget.releasePointerCapture(e.pointerId);
    }
    if (drag.moved) {
      const draggedName = drag.name;
      suppressClickRef.current = draggedName;
      window.setTimeout(() => {
        if (suppressClickRef.current === draggedName) suppressClickRef.current = null;
      }, 0);
    }
  };

  const resetNodeLayout = () => {
    setOffsetsState({ swarmId: swarm.id, map: new Map() });
    requestAnimationFrame(() => viewportRef.current?.fit());
  };

  return (
    <div
      className={styles.flowContainer}
      data-testid="swarm-flow-graph"
      onPointerMove={onContainerPointerMove}
      onPointerUp={endContainerNodeDrag}
      onPointerCancel={endContainerNodeDrag}
      onLostPointerCapture={endContainerNodeDrag}
    >
      <SwarmGraphViewport
        ref={viewportRef}
        bounds={layout.bounds}
        dotGrid
        ariaLabel={tx("Swarm flow graph")}
        testId="swarm-flow-viewport"
        extraControls={
          nodeOffsets.size > 0 ? (
            <IconButton
              icon="layout"
              size="small"
              title={tx("Apply Layout")}
              aria-label={tx("Apply Layout")}
              onClick={resetNodeLayout}
            />
          ) : null
        }
      >
        <div
          className={styles.flowStage}
          style={{
            width: layout.width,
            height: layout.height,
          }}
        >
          <svg
            className={styles.flowSvg}
            width={layout.width}
            height={layout.height}
            viewBox={`0 0 ${layout.width} ${layout.height}`}
            aria-label={tx("Swarm flow graph")}
          >
            <defs>
              <marker
                id={mentionMarker}
                viewBox="0 0 10 10"
                refX="8"
                refY="5"
                markerWidth="6"
                markerHeight="6"
                orient="auto"
              >
                <path d="M 0 1 L 10 5 L 0 9 z" className={styles.flowArrow} />
              </marker>
              <marker
                id={latestMarker}
                viewBox="0 0 10 10"
                refX="8"
                refY="5"
                markerWidth="6"
                markerHeight="6"
                orient="auto"
              >
                <path d="M 0 1 L 10 5 L 0 9 z" className={styles.flowArrowLatest} />
              </marker>
            </defs>

            {layout.hierarchyEdges.map((edge) => {
              const clickable = edge.seq != null;
              return (
                <g
                  key={edge.id}
                  className={clsx(styles.flowEdgeGroup, clickable && styles.flowEdgeClickable)}
                  onClick={clickable ? () => onJump(edge.seq!) : undefined}
                >
                  <title>
                    {edge.from} → {edge.to}
                    {edge.seq != null ? ` (#${edge.seq})` : ""}
                  </title>
                  {clickable && <path d={edge.path} className={styles.flowEdgeHit} />}
                  <path d={edge.path} className={styles.flowHierarchyEdge} />
                </g>
              );
            })}

            {layout.mentionEdges.map((edge) => {
              const pillText = edge.count > 1 ? `#${edge.seq} ×${edge.count}` : `#${edge.seq}`;
              const pillWidth = Math.max(34, pillText.length * 6.4 + 12);
              return (
                <g
                  key={edge.id}
                  role="button"
                  tabIndex={0}
                  aria-label={formatMessage(tx("Show post #{seq} on board"), { seq: edge.seq })}
                  className={clsx(styles.flowEdgeGroup, styles.flowEdgeClickable)}
                  data-testid={`swarm-flow-edge-${edge.seq}`}
                  onClick={() => onJump(edge.seq)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter" || e.key === " ") {
                      e.preventDefault();
                      onJump(edge.seq);
                    }
                  }}
                >
                  <title>
                    {edge.from} → {edge.to} (#{edge.seq})
                  </title>
                  <path d={edge.path} className={styles.flowEdgeHit} />
                  <path
                    d={edge.path}
                    className={clsx(styles.flowMentionEdge, edge.isLatest && styles.flowMentionLatest)}
                    markerEnd={`url(#${edge.isLatest ? latestMarker : mentionMarker})`}
                  />
                  <g className={styles.flowEdgeLabel}>
                    <rect
                      x={edge.labelX - pillWidth / 2}
                      y={edge.labelY - 9}
                      width={pillWidth}
                      height={18}
                      rx={9}
                      className={clsx(styles.flowEdgePill, edge.isLatest && styles.flowEdgePillLatest)}
                    />
                    <text
                      x={edge.labelX}
                      y={edge.labelY + 0.5}
                      dominantBaseline="central"
                      textAnchor="middle"
                      className={clsx(styles.flowEdgeText, edge.isLatest && styles.flowEdgeTextLatest)}
                    >
                      {pillText}
                    </text>
                  </g>
                </g>
              );
            })}
          </svg>

          {layout.nodes.map((node) => {
            const pName = providerName(node.provider);
            const providerModel = node.model ? `${pName} · ${node.model}` : pName;
            const isCoordinator = node.name === "coordinator";
            const isDragging = draggingNode === node.name;
            const summary = cardSummary(node, swarm.title);
            const latestExcerpt = node.latestPost?.text ? cleanPostSummary(node.latestPost.text) : null;
            const summaryTooltip =
              summary && latestExcerpt && latestExcerpt !== summary
                ? `${summary}\n\n#${node.latestPost!.seq}: ${latestExcerpt}`
                : summary ?? undefined;
            const extraKind = distinctKindBadge(node);
            const hasTags = isCoordinator || node.location != null || extraKind != null;
            return (
              <button
                key={node.name}
                type="button"
                data-testid={`swarm-flow-node-${node.name}`}
                data-status={node.status}
                data-graph-draggable="true"
                data-dragging={isDragging ? "true" : undefined}
                className={clsx(
                  styles.flowNode,
                  statusClass(node.status),
                  isCoordinator && styles.flowNodeCoordinator,
                  node.isCurrentAuthor && styles.flowNodeCurrent,
                  isDragging && styles.flowNodeDragging,
                )}
                style={{ left: node.x, top: node.y, width: node.width, height: node.height }}
                aria-label={formatMessage(tx("Open conversation with {member}"), { member: node.name })}
                onPointerDown={(e) => onNodePointerDown(node, e)}
                onClick={() => {
                  if (suppressClickRef.current === node.name) {
                    suppressClickRef.current = null;
                    return;
                  }
                  onSelectMember(node.member);
                }}
              >
                <div className={styles.flowNodeTop}>
                  <div className={styles.flowNodeIdentity}>
                    <SwarmAvatar name={node.name} />
                    <span className={styles.flowNodeName} title={node.name}>
                      {node.name}
                    </span>
                  </div>
                  <div className={styles.flowNodeIndicators}>
                    {node.validationFailed && (
                      <span
                        className={styles.flowValidationDot}
                        data-testid={`swarm-flow-invalid-${node.name}`}
                        aria-label={tx("Return contract validation failed")}
                        {...tooltipAttrs(validationTooltip(node.validation, tx))}
                      />
                    )}
                    <span className={clsx(styles.flowStatusBadge, styles[`flowStatus_${node.status}`])}>
                      {statusIcon(node.status)}
                      <span>{statusLabel(node.status, tx)}</span>
                    </span>
                  </div>
                </div>

                <div className={styles.flowNodeBody}>
                  {summary && (
                    <p
                      className={clsx(styles.flowNodeSummary, hasTags && styles.flowNodeSummaryCompact)}
                      data-testid={`swarm-flow-summary-${node.name}`}
                      title={summaryTooltip}
                    >
                      {summary}
                    </p>
                  )}
                  {hasTags && (
                    <div className={styles.flowNodeMeta}>
                      {isCoordinator && (
                        <span className={clsx(styles.flowPill, styles.flowPillAccent)}>
                          <T>Coordinator</T>
                        </span>
                      )}
                      {node.location && (
                        <span className={styles.flowPill} title={node.location.label}>
                          <Icon name={node.location.kind === "window" ? "layers" : "remote"} size={10} />
                          <span className={styles.flowPillText}>{node.location.label}</span>
                        </span>
                      )}
                      {extraKind && (
                        <span className={clsx(styles.flowPill, kindBadgeClass(extraKind))}>{extraKind}</span>
                      )}
                    </div>
                  )}
                </div>

                <div className={styles.flowNodeBottom}>
                  <span className={styles.flowNodeProvider} title={providerModel}>
                    <Icon name={providerIcon(node.provider)} size={11} />
                    <span className={styles.flowNodeProviderText}>{providerModel}</span>
                  </span>
                  {node.latestPost && <span className={styles.flowNodeSeq}>#{node.latestPost.seq}</span>}
                </div>
              </button>
            );
          })}
        </div>
      </SwarmGraphViewport>

      <div className={styles.flowLegend}>
        <span className={styles.flowLegendItem}>
          <i className={styles.flowLegendSolid} />
          <T>Hierarchy</T>
        </span>
        <span className={styles.flowLegendItem}>
          <i className={styles.flowLegendDashed} />
          <T>Recent mentions</T>
        </span>
        <span className={styles.flowLegendItem}>
          <i className={styles.flowLegendPulse} />
          <T>Working</T>
        </span>
        <span className={styles.flowLegendItem}>
          <i className={styles.flowLegendError} />
          <T>Contract failed</T>
        </span>
      </div>
    </div>
  );
}
