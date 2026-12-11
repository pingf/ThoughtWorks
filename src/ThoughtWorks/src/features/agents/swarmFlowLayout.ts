/**
 * Pure hierarchical flow layout and recent-mention edge routing for the Swarm running-status graph.
 * Coordinator sits at top-center; members layer by `parent` (helpers under their boss).
 */
import type { AgentSwarm, AgentTask, ReturnValidationResult, SwarmMember, SwarmPost } from "@/bindings";
import {
  memberProjectNameOf,
  memberWindowOf,
  stateOfMember,
  swarmModeOf,
  type MemberState,
  type SwarmMode,
} from "./swarm";
import {
  departures,
  isPostRecipient,
  isSystemAuthor,
  isWarningPost,
  postKindOf,
  postValidationOf,
  type SwarmPostKind,
} from "./swarmBoard";

export const FLOW_NODE_WIDTH = 248;
export const FLOW_NODE_HEIGHT = 122;
export const FLOW_COL_GAP = 32;
export const FLOW_ROW_GAP = 66;
export const FLOW_PAD_X = 40;
export const FLOW_PAD_Y = 38;
export const DEFAULT_RECENT_MENTIONS = 8;

export type FlowNodeStatus = "working" | "waiting" | "queued" | "needsInput" | "failed" | "done" | "removed";

export interface FlowLocationBadge {
  kind: "window" | "machine";
  label: string;
}

export interface FlowNode {
  name: string;
  member: SwarmMember;
  parentName: string | null;
  depth: number;
  x: number;
  y: number;
  width: number;
  height: number;
  status: FlowNodeStatus;
  rawState: MemberState;
  provider: string;
  model: string | null;
  location: FlowLocationBadge | null;
  latestPost: SwarmPost | null;
  latestKind: SwarmPostKind | "warning" | null;
  validationFailed: boolean;
  validation: ReturnValidationResult | null;
  isCurrentAuthor: boolean;
}

export interface FlowHierarchyEdge {
  id: string;
  from: string;
  to: string;
  path: string;
  seq: number | null;
}

export interface FlowMentionEdge {
  id: string;
  from: string;
  to: string;
  seq: number;
  count: number;
  path: string;
  labelX: number;
  labelY: number;
  isLatest: boolean;
  isHierarchyPair: boolean;
}

export interface FlowNodeOffset {
  dx: number;
  dy: number;
}

export interface FlowBounds {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface SwarmFlowLayout {
  mode: SwarmMode;
  nodes: FlowNode[];
  hierarchyEdges: FlowHierarchyEdge[];
  mentionEdges: FlowMentionEdge[];
  width: number;
  height: number;
  bounds: FlowBounds;
}

export interface SwarmFlowOptions {
  /** Number of posts from the start of `posts` to consider (for timeline replay). Defaults to `posts.length`. */
  postCount?: number;
  /** Maximum number of recent mention edges to show. Defaults to `DEFAULT_RECENT_MENTIONS`. */
  recentMentionsLimit?: number;
  /** Optional user-dragged coordinate offsets keyed by member name. */
  nodeOffsets?: ReadonlyMap<string, FlowNodeOffset>;
}

function resolveFlowStatus(
  member: SwarmMember,
  rawState: MemberState,
  swarmState: AgentSwarm["state"],
  latestKind: SwarmPostKind | "warning" | null,
): FlowNodeStatus {
  if (member.removed || rawState === "removed") return "removed";
  if (rawState === "failed" || rawState === "limited") return "failed";
  if (rawState === "needsInput") return "needsInput";
  if (rawState === "working" || rawState === "starting") return "working";
  if (rawState === "queued") return "queued";
  if (swarmState === "done" || latestKind === "done") return "done";
  return "waiting";
}

function locationOf(member: SwarmMember): FlowLocationBadge | null {
  const projectName = memberProjectNameOf(member);
  const win = memberWindowOf(member);
  if (projectName || win) {
    return { kind: "window", label: projectName ?? win! };
  }
  if (member.machineLabel) {
    return { kind: "machine", label: member.machineLabel };
  }
  return null;
}

/**
 * Resolves each member's effective parent in the hierarchy tree while breaking cycles safely.
 * Coordinator has `null` parent; every other member falls back to `"coordinator"` when `parent` is absent/invalid.
 */
function buildParentMap(members: readonly SwarmMember[]): Map<string, string | null> {
  const byName = new Map(members.map((m) => [m.name, m]));
  const hasCoordinator = byName.has("coordinator");
  const rawParent = new Map<string, string | null>();

  for (const m of members) {
    if (m.name === "coordinator") {
      rawParent.set(m.name, null);
    } else if (m.parent && m.parent !== m.name && byName.has(m.parent)) {
      rawParent.set(m.name, m.parent);
    } else {
      rawParent.set(m.name, hasCoordinator ? "coordinator" : null);
    }
  }

  // Break any unexpected parent cycles by detaching back to coordinator (or null).
  const resolved = new Map<string, string | null>();
  for (const m of members) {
    const seen = new Set<string>([m.name]);
    let cur = rawParent.get(m.name) ?? null;
    let cyclic = false;
    while (cur !== null) {
      if (seen.has(cur)) {
        cyclic = true;
        break;
      }
      seen.add(cur);
      cur = rawParent.get(cur) ?? null;
    }
    if (cyclic) {
      resolved.set(m.name, m.name === "coordinator" || !hasCoordinator ? null : "coordinator");
    } else {
      resolved.set(m.name, rawParent.get(m.name) ?? null);
    }
  }
  return resolved;
}

/**
 * Computes deterministic hierarchical tree layout for swarm members, solid parent->child edges,
 * and recent mention flow arrows (restricted to parent/child pairs in `conductor` mode).
 */
export function layoutSwarmFlow(
  swarm: AgentSwarm,
  posts: readonly SwarmPost[],
  tasks: ReadonlyMap<string, AgentTask> = new Map(),
  options: SwarmFlowOptions = {},
): SwarmFlowLayout {
  const mode = swarmModeOf(swarm);
  const count = Math.max(0, Math.min(options.postCount ?? posts.length, posts.length));
  const recentLimit = Math.max(0, options.recentMentionsLimit ?? DEFAULT_RECENT_MENTIONS);
  const history = posts.slice(0, count);
  const currentPost = history[history.length - 1] ?? null;

  // During replay at an earlier post, hide members whose brief arrives later; in live view show all members.
  const isReplaying = count < posts.length;
  const visibleMembers = swarm.members.filter(
    (m) => m.name === "coordinator" || !isReplaying || currentPost == null || (m.briefSeq ?? 0) <= currentPost.seq,
  );

  if (visibleMembers.length === 0) {
    return {
      mode,
      nodes: [],
      hierarchyEdges: [],
      mentionEdges: [],
      width: 360,
      height: 180,
      bounds: { x: 0, y: 0, width: 360, height: 180 },
    };
  }

  // Latest post authored by each member within the active history window.
  const latestPostByAuthor = new Map<string, SwarmPost>();
  for (const p of history) {
    if (!isSystemAuthor(p.author)) {
      latestPostByAuthor.set(p.author, p);
    }
  }

  const parentMap = buildParentMap(visibleMembers);
  const childrenMap = new Map<string, SwarmMember[]>();
  const roots: SwarmMember[] = [];

  // Keep active members before removed members within each sibling group while preserving roster order.
  const sortedMembers = [...visibleMembers].sort((a, b) => {
    if (a.name === "coordinator") return -1;
    if (b.name === "coordinator") return 1;
    const ra = a.removed ? 1 : 0;
    const rb = b.removed ? 1 : 0;
    return ra - rb;
  });

  for (const m of sortedMembers) {
    const p = parentMap.get(m.name) ?? null;
    if (p === null) {
      roots.push(m);
    } else {
      const list = childrenMap.get(p) ?? [];
      list.push(m);
      childrenMap.set(p, list);
    }
  }

  // Recursive subtree width calculation.
  const subtreeWidth = new Map<string, number>();
  const computeWidth = (name: string): number => {
    const kids = childrenMap.get(name) ?? [];
    if (kids.length === 0) {
      subtreeWidth.set(name, FLOW_NODE_WIDTH);
      return FLOW_NODE_WIDTH;
    }
    const kidsTotal = kids.reduce((acc, k) => acc + computeWidth(k.name), 0) + (kids.length - 1) * FLOW_COL_GAP;
    const w = Math.max(FLOW_NODE_WIDTH, kidsTotal);
    subtreeWidth.set(name, w);
    return w;
  };
  for (const root of roots) computeWidth(root.name);

  // Place nodes top-down, centering each parent over its children.
  const nodes: FlowNode[] = [];
  const nodeByName = new Map<string, FlowNode>();
  let maxDepth = 0;

  const place = (member: SwarmMember, depth: number, leftX: number) => {
    maxDepth = Math.max(maxDepth, depth);
    const span = subtreeWidth.get(member.name) ?? FLOW_NODE_WIDTH;
    const x = leftX + (span - FLOW_NODE_WIDTH) / 2;
    const y = FLOW_PAD_Y + depth * (FLOW_NODE_HEIGHT + FLOW_ROW_GAP);

    const task = member.task ? tasks.get(member.task) : undefined;
    const rawState = stateOfMember(member, tasks);
    const latestPost = latestPostByAuthor.get(member.name) ?? null;
    const validation = latestPost ? postValidationOf(latestPost) : null;
    const validationFailed = validation != null && !validation.valid;
    const latestKind: SwarmPostKind | "warning" | null = latestPost
      ? (postKindOf(latestPost) ?? (isWarningPost(latestPost) || validationFailed ? "warning" : null))
      : null;
    const status = resolveFlowStatus(member, rawState, swarm.state, latestKind);

    const node: FlowNode = {
      name: member.name,
      member,
      parentName: parentMap.get(member.name) ?? null,
      depth,
      x,
      y,
      width: FLOW_NODE_WIDTH,
      height: FLOW_NODE_HEIGHT,
      status,
      rawState,
      provider: member.provider,
      model: task?.model ?? member.model ?? null,
      location: locationOf(member),
      latestPost,
      latestKind,
      validationFailed,
      validation,
      isCurrentAuthor: currentPost?.author === member.name,
    };
    nodes.push(node);
    nodeByName.set(member.name, node);

    const kids = childrenMap.get(member.name) ?? [];
    if (kids.length > 0) {
      const kidsTotal =
        kids.reduce((acc, k) => acc + (subtreeWidth.get(k.name) ?? FLOW_NODE_WIDTH), 0) +
        (kids.length - 1) * FLOW_COL_GAP;
      let cursorX = leftX + (span - kidsTotal) / 2;
      for (const kid of kids) {
        const kidSpan = subtreeWidth.get(kid.name) ?? FLOW_NODE_WIDTH;
        place(kid, depth + 1, cursorX);
        cursorX += kidSpan + FLOW_COL_GAP;
      }
    }
  };

  let rootCursorX = FLOW_PAD_X;
  for (const root of roots) {
    const span = subtreeWidth.get(root.name) ?? FLOW_NODE_WIDTH;
    place(root, 0, rootCursorX);
    rootCursorX += span + FLOW_COL_GAP;
  }

  const nodeOffsets = options.nodeOffsets;
  const hasOffsets = nodeOffsets != null && nodeOffsets.size > 0;
  if (hasOffsets) {
    for (const node of nodes) {
      const off = nodeOffsets.get(node.name);
      if (off) {
        node.x += off.dx;
        node.y += off.dy;
      }
    }
  }

  const routeHierarchyEdge = (parent: FlowNode, child: FlowNode): string => {
    const parentBottom = parent.y + parent.height;
    const childBottom = child.y + child.height;
    if (parentBottom <= child.y + 8) {
      const sx = parent.x + parent.width / 2;
      const sy = parentBottom;
      const tx = child.x + child.width / 2;
      const ty = child.y;
      const midY = (sy + ty) / 2;
      return `M ${sx} ${sy} C ${sx} ${midY}, ${tx} ${midY}, ${tx} ${ty}`;
    }
    if (childBottom <= parent.y + 8) {
      const sx = parent.x + parent.width / 2;
      const sy = parent.y;
      const tx = child.x + child.width / 2;
      const ty = childBottom;
      const midY = (sy + ty) / 2;
      return `M ${sx} ${sy} C ${sx} ${midY}, ${tx} ${midY}, ${tx} ${ty}`;
    }
    const leftToRight = parent.x + parent.width / 2 <= child.x + child.width / 2;
    const sx = leftToRight ? parent.x + parent.width : parent.x;
    const sy = parent.y + parent.height / 2;
    const tx = leftToRight ? child.x : child.x + child.width;
    const ty = child.y + child.height / 2;
    const dx = Math.max(40, Math.abs(tx - sx) * 0.5);
    const c1x = leftToRight ? sx + dx : sx - dx;
    const c2x = leftToRight ? tx - dx : tx + dx;
    return `M ${sx} ${sy} C ${c1x} ${sy}, ${c2x} ${ty}, ${tx} ${ty}`;
  };

  // Solid parent -> child hierarchy edges.
  const hierarchyEdges: FlowHierarchyEdge[] = [];
  for (const node of nodes) {
    if (!node.parentName) continue;
    const parent = nodeByName.get(node.parentName);
    if (!parent) continue;
    hierarchyEdges.push({
      id: `hierarchy:${parent.name}:${node.name}`,
      from: parent.name,
      to: node.name,
      path: routeHierarchyEdge(parent, node),
      seq: node.member.briefSeq ?? null,
    });
  }

  // Collect recent mention transfers walking backwards through history.
  const removedAt = departures(posts);
  const isHierarchyPair = (a: string, b: string) => parentMap.get(a) === b || parentMap.get(b) === a;

  const recentTransfers: Array<{ from: string; to: string; seq: number }> = [];
  for (let i = history.length - 1; i >= 0 && recentTransfers.length < recentLimit; i--) {
    const post = history[i]!;
    if (isSystemAuthor(post.author)) continue;
    if (!nodeByName.has(post.author)) continue;

    const recipients = new Set<string>();
    for (const mention of post.mentions ?? []) {
      for (const member of visibleMembers) {
        if (member.name === post.author) continue;
        if (isPostRecipient(mention, member, post.seq, removedAt)) {
          recipients.add(member.name);
        }
      }
    }

    for (const to of recipients) {
      if (!nodeByName.has(to)) continue;
      if (mode === "conductor" && !isHierarchyPair(post.author, to)) continue;
      recentTransfers.push({ from: post.author, to, seq: post.seq });
      if (recentTransfers.length >= recentLimit) break;
    }
  }

  // Deduplicate by directed pair while keeping the newest seq and occurrence count.
  const pairMap = new Map<string, { from: string; to: string; seq: number; count: number }>();
  for (const t of recentTransfers) {
    const key = `${t.from}->${t.to}`;
    const existing = pairMap.get(key);
    if (existing) {
      existing.count += 1;
      if (t.seq > existing.seq) existing.seq = t.seq;
    } else {
      pairMap.set(key, { from: t.from, to: t.to, seq: t.seq, count: 1 });
    }
  }

  // Compute routed SVG curves for mention edges using numeric coordinates so vertical shifting is exact.
  let minY = 0;
  let maxY = FLOW_PAD_Y * 2 + (maxDepth + 1) * FLOW_NODE_HEIGHT + maxDepth * FLOW_ROW_GAP;
  let peerArcIndex = 0;

  interface RawMentionEdge {
    id: string;
    from: string;
    to: string;
    seq: number;
    count: number;
    sx: number;
    sy: number;
    c1x: number;
    c1y: number;
    c2x: number;
    c2y: number;
    tx: number;
    ty: number;
    labelX: number;
    labelY: number;
    isLatest: boolean;
    isHierarchyPair: boolean;
  }

  const rawMentionEdges: RawMentionEdge[] = [];
  for (const { from, to, seq, count: edgeCount } of pairMap.values()) {
    const src = nodeByName.get(from);
    const dst = nodeByName.get(to);
    if (!src || !dst) continue;

    const directHierarchy = isHierarchyPair(from, to);
    const hasReverse = pairMap.has(`${to}->${from}`);

    let sx: number;
    let sy: number;
    let c1x: number;
    let c1y: number;
    let c2x: number;
    let c2y: number;
    let tx: number;
    let ty: number;
    let labelX: number;
    let labelY: number;

    const draggedPair = hasOffsets && (nodeOffsets.has(from) || nodeOffsets.has(to));
    const relation: "same" | "down" | "up" = draggedPair
      ? src.y + src.height <= dst.y + 8
        ? "down"
        : dst.y + dst.height <= src.y + 8
          ? "up"
          : "same"
      : src.depth === dst.depth
        ? "same"
        : src.depth < dst.depth
          ? "down"
          : "up";

    if (relation === "same") {
      // Peer-to-peer on the same layer: arch cleanly below (or above for reverse) to avoid overlapping cards.
      const leftToRight = src.x < dst.x;
      const archLift = 26 + (peerArcIndex % 4) * 16;
      peerArcIndex += 1;
      sx = src.x + src.width * (leftToRight ? 0.65 : 0.35);
      tx = dst.x + dst.width * (leftToRight ? 0.35 : 0.65);
      if (leftToRight) {
        sy = src.y + src.height;
        ty = dst.y + dst.height;
        const ctrlY = Math.max(sy, ty) + archLift;
        c1x = sx;
        c1y = ctrlY;
        c2x = tx;
        c2y = ctrlY;
        labelX = (sx + tx) / 2;
        labelY = ctrlY - 4;
        maxY = Math.max(maxY, ctrlY + 24);
      } else {
        sy = src.y;
        ty = dst.y;
        const ctrlY = Math.min(sy, ty) - archLift;
        c1x = sx;
        c1y = ctrlY;
        c2x = tx;
        c2y = ctrlY;
        labelX = (sx + tx) / 2;
        labelY = ctrlY + 6;
        minY = Math.min(minY, ctrlY - 20);
      }
    } else if (relation === "down") {
      // Downward (parent -> child or ancestor -> descendant): offset slightly to the right of hierarchy spine.
      const offset = directHierarchy ? (hasReverse ? 18 : 12) : 0;
      sx = src.x + src.width / 2 + offset;
      sy = src.y + src.height;
      tx = dst.x + dst.width / 2 + offset;
      ty = dst.y;
      const midY = (sy + ty) / 2;
      c1x = sx;
      c1y = midY;
      c2x = tx;
      c2y = midY;
      labelX = (sx + tx) / 2 + (offset > 0 ? 12 : 0);
      labelY = midY;
    } else {
      // Upward (child -> parent or descendant -> ancestor): offset to the left of hierarchy spine.
      const offset = directHierarchy ? (hasReverse ? -18 : -12) : -10;
      sx = src.x + src.width / 2 + offset;
      sy = src.y;
      tx = dst.x + dst.width / 2 + offset;
      ty = dst.y + dst.height;
      const midY = (sy + ty) / 2;
      c1x = sx;
      c1y = midY;
      c2x = tx;
      c2y = midY;
      labelX = (sx + tx) / 2 + (offset < 0 ? -12 : 0);
      labelY = midY;
    }

    rawMentionEdges.push({
      id: `mention:${from}:${to}:${seq}`,
      from,
      to,
      seq,
      count: edgeCount,
      sx,
      sy,
      c1x,
      c1y,
      c2x,
      c2y,
      tx,
      ty,
      labelX,
      labelY,
      isLatest: currentPost != null && seq === currentPost.seq,
      isHierarchyPair: directHierarchy,
    });
  }

  // If any top peer arc extended above y=0 in the base layout, shift all coordinates down smoothly.
  // Skip shifting when nodes have manual drag offsets so dragging a node upward never shifts sibling nodes.
  const shift = !hasOffsets && minY < 0 ? Math.ceil(-minY) : 0;
  if (shift > 0) {
    for (const node of nodes) node.y += shift;
    for (const edge of hierarchyEdges) {
      const parent = nodeByName.get(edge.from)!;
      const child = nodeByName.get(edge.to)!;
      edge.path = routeHierarchyEdge(parent, child);
    }
    maxY += shift;
  }

  const mentionEdges: FlowMentionEdge[] = rawMentionEdges.map((e) => ({
    id: e.id,
    from: e.from,
    to: e.to,
    seq: e.seq,
    count: e.count,
    path: `M ${e.sx} ${e.sy + shift} C ${e.c1x} ${e.c1y + shift}, ${e.c2x} ${e.c2y + shift}, ${e.tx} ${e.ty + shift}`,
    labelX: e.labelX,
    labelY: e.labelY + shift,
    isLatest: e.isLatest,
    isHierarchyPair: e.isHierarchyPair,
  }));

  const totalRootsWidth = Math.max(
    FLOW_NODE_WIDTH,
    roots.reduce((acc, r) => acc + (subtreeWidth.get(r.name) ?? FLOW_NODE_WIDTH), 0) +
      Math.max(0, roots.length - 1) * FLOW_COL_GAP,
  );
  const width = FLOW_PAD_X * 2 + totalRootsWidth;
  const height = Math.max(220, Math.ceil(maxY));

  let bounds: FlowBounds = { x: 0, y: 0, width, height };
  if (hasOffsets && nodes.length > 0) {
    let bx0 = Infinity;
    let by0 = Infinity;
    let bx1 = -Infinity;
    let by1 = -Infinity;
    for (const n of nodes) {
      bx0 = Math.min(bx0, n.x);
      by0 = Math.min(by0, n.y);
      bx1 = Math.max(bx1, n.x + n.width);
      by1 = Math.max(by1, n.y + n.height);
    }
    for (const e of mentionEdges) {
      bx0 = Math.min(bx0, e.labelX - 32);
      bx1 = Math.max(bx1, e.labelX + 32);
      by0 = Math.min(by0, e.labelY - 16);
      by1 = Math.max(by1, e.labelY + 16);
    }
    bounds = {
      x: bx0 - FLOW_PAD_X,
      y: by0 - FLOW_PAD_Y,
      width: Math.max(FLOW_NODE_WIDTH + FLOW_PAD_X * 2, bx1 - bx0 + FLOW_PAD_X * 2),
      height: Math.max(220, by1 - by0 + FLOW_PAD_Y * 2),
    };
  }

  return { mode, nodes, hierarchyEdges, mentionEdges, width, height, bounds };
}
