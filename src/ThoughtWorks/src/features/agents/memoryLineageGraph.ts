import type { MemorySourceRef, MemoryTier, ThoughtMemoryItem } from "@/bindings";
import type {
  InferenceChainColumn,
  InferenceChainEdge,
  InferenceChainMetric,
  InferenceChainNode,
} from "dishui/host";

export interface MemoryChainModel {
  columns: InferenceChainColumn[];
  nodes: InferenceChainNode[];
  edges: InferenceChainEdge[];
  metrics: InferenceChainMetric[];
  memoryByNodeId: Map<string, ThoughtMemoryItem>;
  sourceByNodeId: Map<string, MemorySourceRef>;
}

export function memoryNodeId(projectKey: string | undefined, key: string): string {
  return `mem:${projectKey || "__default__"}::${key.toLowerCase()}`;
}

export function sourceNodeId(ref: MemorySourceRef): string {
  return `src:${(ref.kind || "ref").toLowerCase()}::${(ref.id || ref.title || "source").toLowerCase()}`;
}

export function normalizeTier(tier: MemoryTier | string | undefined): MemoryTier {
  if (tier === "l3") return "l3";
  if (tier === "l2") return "l2";
  return "l1";
}

/**
 * Builds a 4-column cross-tier InferenceChain graph:
 * `Primary Sources` -> `L1 Surface` -> `L2 Patterns` -> `L3 Principles`.
 */
export function buildMemoryChainModel(
  items: readonly ThoughtMemoryItem[],
  tx: (s: string) => string = (s) => s,
): MemoryChainModel {
  const memoryByNodeId = new Map<string, ThoughtMemoryItem>();
  const memoryByKeyFallback = new Map<string, string>();
  const sourceByNodeId = new Map<string, MemorySourceRef>();

  const nodes: InferenceChainNode[] = [];
  const edges: InferenceChainEdge[] = [];
  const edgeSeen = new Set<string>();

  let l1Count = 0;
  let l2Count = 0;
  let l3Count = 0;
  let confSum = 0;

  for (const item of items) {
    const id = memoryNodeId(item.projectKey, item.key);
    memoryByNodeId.set(id, item);
    const keyLower = item.key.toLowerCase();
    if (!memoryByKeyFallback.has(keyLower)) {
      memoryByKeyFallback.set(keyLower, id);
    }
    const tier = normalizeTier(item.tier);
    if (tier === "l3") l3Count++;
    else if (tier === "l2") l2Count++;
    else l1Count++;
    confSum += item.confidence ?? 0.75;

    for (const src of item.sourceRefs ?? []) {
      const sId = sourceNodeId(src);
      if (!sourceByNodeId.has(sId)) {
        sourceByNodeId.set(sId, src);
      }
    }
  }

  // Column 1: Primary source literature nodes
  for (const [sId, src] of sourceByNodeId.entries()) {
    const kindLabel = (src.kind || "source").toUpperCase();
    nodes.push({
      id: sId,
      columnId: "sources",
      title: src.title || src.id || kindLabel,
      preview: src.excerpt || src.uri || undefined,
      meta: src.projectName ? `${kindLabel} · ${src.projectName}` : kindLabel,
      tone: "source",
      tags: [kindLabel.toLowerCase()],
    });
  }

  // Columns 2..4: L1, L2, L3 memory nodes + edges
  for (const item of items) {
    const id = memoryNodeId(item.projectKey, item.key);
    const tier = normalizeTier(item.tier);
    const ev = item.evidenceCount ?? 1;
    const srcCount = item.sourceRefs?.length ?? 0;
    const metaParts = [item.projectName || "Project"];
    if (ev > 1) metaParts.push(`${ev} ev`);
    if (srcCount > 0) metaParts.push(`${srcCount} ref`);

    nodes.push({
      id,
      columnId: tier,
      title: item.key,
      preview: item.content,
      meta: metaParts.join(" · "),
      confidence: item.confidence ?? 0.75,
      evidenceCount: ev,
      tone: tier,
      tags: item.tags?.slice(0, 2) ?? [],
    });

    // Link source literature -> memory (prioritize L1 direct citations, plus web/direct verifications on L2/L3)
    for (const src of item.sourceRefs ?? []) {
      if (tier !== "l1" && src.kind !== "web" && (item.parentRefs?.length ?? 0) > 0) {
        continue;
      }
      const sId = sourceNodeId(src);
      const eid = `${sId}->${id}`;
      if (!edgeSeen.has(eid)) {
        edgeSeen.add(eid);
        edges.push({
          id: eid,
          from: sId,
          to: id,
          label: src.kind === "web" ? "web" : src.kind || "ref",
          weight: 1,
        });
      }
    }

    // Link parent memories -> child memory (L1 -> L2, L2 -> L3)
    for (const parent of item.parentRefs ?? []) {
      const parentKey = parent.key?.trim();
      if (!parentKey) continue;
      const exactId = memoryNodeId(parent.projectKey || item.projectKey, parentKey);
      const fromId = memoryByNodeId.has(exactId)
        ? exactId
        : memoryByKeyFallback.get(parentKey.toLowerCase()) ?? null;
      if (!fromId || fromId === id) continue;
      const eid = `${fromId}->${id}`;
      if (!edgeSeen.has(eid)) {
        edgeSeen.add(eid);
        edges.push({
          id: eid,
          from: fromId,
          to: id,
          label: parent.relation === "abstracted_from" ? "L2→L3" : "L1→L2",
          weight: parent.weight ?? 0.9,
        });
      }
    }
  }

  const avgConf = items.length > 0 ? Math.round((confSum / items.length) * 100) : 0;

  const columns: InferenceChainColumn[] = [
    {
      id: "sources",
      label: tx("Sources"),
      subtitle: tx("Chats · Wiki · Web"),
      tone: "source",
      metric: String(sourceByNodeId.size),
    },
    {
      id: "l1",
      label: tx("L1 Surface"),
      subtitle: tx("Facts & Q&A"),
      tone: "l1",
      metric: String(l1Count),
    },
    {
      id: "l2",
      label: tx("L2 Patterns"),
      subtitle: tx("Verified Synthesis"),
      tone: "l2",
      metric: String(l2Count),
    },
    {
      id: "l3",
      label: tx("L3 Principles"),
      subtitle: tx("Anti-Overfitting Models"),
      tone: "l3",
      metric: String(l3Count),
    },
  ];

  const metrics: InferenceChainMetric[] = [
    { label: "L1", value: l1Count, tone: "l1" },
    { label: "L2", value: l2Count, tone: "l2" },
    { label: "L3", value: l3Count, tone: "l3" },
    { label: tx("Links"), value: edges.length, tone: "accent" },
    { label: tx("Avg Conf"), value: `${avgConf}%`, tone: "neutral" },
  ];

  return { columns, nodes, edges, metrics, memoryByNodeId, sourceByNodeId };
}
