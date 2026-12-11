import type { AgentEntry, AgentTask, MemoryTier } from "@/bindings";
import type {
  ExecutionTraceGroup,
  ExecutionTraceLane,
  ExecutionTraceLaneTone,
  ExecutionTraceMetric,
  ExecutionTraceStep,
  ExecutionTraceStepStatus,
  InferenceChainColumn,
  InferenceChainEdge,
  InferenceChainMetric,
  InferenceChainNode,
} from "dishui/host";
import { userMessageText } from "../conversation";
import { normalizeTier } from "../memoryLineageGraph";
import { splitLeadingCd } from "../shellCommand";

export type KnowledgeDomain = "memory" | "wiki";
export type KnowledgeOpMode = "read" | "write";

export interface MemoryWeights {
  l1: number;
  l2: number;
  l3: number;
}

export interface MemoryTraceRef {
  nodeId: string;
  key: string;
  tier: MemoryTier;
  confidence: number | null;
  evidenceCount: number | null;
  generalizability: string | null;
  projectName: string | null;
  projectKey: string | null;
  preview: string;
  fullContent?: string;
  tags: string[];
  parentKeys: string[];
  sourceTitles: string[];
  ops: string[];
  autoRecalled: boolean;
  intent: string | null;
  weights: MemoryWeights | null;
  turns: number[];
  toolIds: string[];
}

export interface WikiTraceRef {
  nodeId: string;
  pageId: string | null;
  title: string;
  kind: string | null;
  space: string;
  snippet: string;
  fullContent?: string;
  ops: string[];
  autoRecalled?: boolean;
  turns: number[];
  toolIds: string[];
}

export interface ToolKnowledgeSummary {
  toolId: string;
  entryIndex: number;
  turn: number;
  domain: KnowledgeDomain;
  op: string;
  mode: KnowledgeOpMode;
  autoRecall: boolean;
  count: number;
  tiers: MemoryTier[];
  labels: string[];
  intent: string | null;
  primaryNodeId: string | null;
  nodeIds: string[];
}

export interface TurnKnowledgeSummary {
  turn: number;
  userRowIndex: number | null;
  replyRowIndex: number | null;
  userPrompt: string;
  agentReply: string;
  memories: MemoryTraceRef[];
  wikiPages: WikiTraceRef[];
  tools: ToolKnowledgeSummary[];
  intent: string | null;
  weights: MemoryWeights | null;
  hasAutoRecall: boolean;
}

export interface SessionKnowledgeTrace {
  memories: MemoryTraceRef[];
  wikiPages: WikiTraceRef[];
  turns: TurnKnowledgeSummary[];
  byTurn: Map<number, TurnKnowledgeSummary>;
  byToolId: Map<string, ToolKnowledgeSummary>;
  memoryCallCount: number;
  wikiCallCount: number;
  hasAny: boolean;
}

export interface AgentKnowledgeChainModel {
  columns: InferenceChainColumn[];
  nodes: InferenceChainNode[];
  edges: InferenceChainEdge[];
  metrics: InferenceChainMetric[];
  trace: SessionKnowledgeTrace;
  memoryByNodeId: Map<string, MemoryTraceRef>;
  wikiByNodeId: Map<string, WikiTraceRef>;
  turnByNodeId: Map<string, TurnKnowledgeSummary>;
  outcomeByNodeId: Map<string, TurnKnowledgeSummary>;
}

export type ExecutionStepDetail =
  | {
      kind: "prompt";
      turn: number;
      text: string;
      attachments: string[];
      knowledgeNodeId: string;
    }
  | {
      kind: "reply";
      turn: number;
      text: string;
      knowledgeNodeId: string;
    }
  | {
      kind: "memory";
      turn: number;
      toolId: string;
      summary: ToolKnowledgeSummary;
      memories: MemoryTraceRef[];
      outputPreview: string;
      fullOutput: string;
      knowledgeNodeId: string | null;
    }
  | {
      kind: "wiki";
      turn: number;
      toolId: string;
      summary: ToolKnowledgeSummary;
      wikiPages: WikiTraceRef[];
      outputPreview: string;
      fullOutput: string;
      knowledgeNodeId: string | null;
    }
  | {
      kind: "tool";
      turn: number;
      toolId: string;
      toolKind: string;
      title: string;
      command: string | null;
      status: ExecutionTraceStepStatus;
      locations: string[];
      diffCount: number;
      outputPreview: string;
      fullOutput: string;
      durationMs: number | null;
      knowledgeNodeId: null;
    }
  | {
      kind: "subagent";
      turn: number;
      subagentId: string;
      title: string;
      status: ExecutionTraceStepStatus;
      toolCount: number;
      prompt: string | null;
      reply: string | null;
      error: string | null;
      durationMs: number | null;
      knowledgeNodeId: null;
    };

export interface AgentExecutionTraceModel {
  lanes: ExecutionTraceLane[];
  groups: ExecutionTraceGroup[];
  steps: ExecutionTraceStep[];
  metrics: ExecutionTraceMetric[];
  detailByStepId: Map<string, ExecutionStepDetail>;
  stepIdByKnowledgeNodeId: Map<string, string>;
  totalToolCalls: number;
  regularToolCount: number;
  subagentCount: number;
  memoryStepCount: number;
  wikiStepCount: number;
}

const KNOWLEDGE_TOOL_RE =
  /(?:^|[^a-z0-9]|_)(memory_(?:search|list|save|delete|recall)|wiki_(?:search|read|index|write|neighbors|backlinks|log_tail|lint_report|rename|link_source|source_read))(?=$|[^a-z0-9_])/i;

const WRITE_OPS = new Set([
  "memory_save",
  "memory_delete",
  "wiki_write",
  "wiki_rename",
  "wiki_link_source",
]);

function truncateText(text: string, max: number): string {
  const clean = text.replace(/\s+/g, " ").trim();
  if (clean.length <= max) return clean;
  return `${clean.slice(0, Math.max(1, max - 1))}…`;
}

function asRecord(value: unknown): Record<string, unknown> | null {
  return value && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

function pickString(obj: Record<string, unknown> | null, ...keys: string[]): string | null {
  if (!obj) return null;
  for (const key of keys) {
    const val = obj[key];
    if (typeof val === "string" && val.trim()) return val.trim();
  }
  return null;
}

function pickNumber(obj: Record<string, unknown> | null, ...keys: string[]): number | null {
  if (!obj) return null;
  for (const key of keys) {
    const val = obj[key];
    if (typeof val === "number" && Number.isFinite(val)) return val;
  }
  return null;
}

function parseJsonLoose(raw: string | null | undefined): unknown {
  if (!raw) return null;
  const trimmed = raw.trim();
  if (!trimmed) return null;
  try {
    return JSON.parse(trimmed);
  } catch {
    // Try extracting the outermost JSON object or array if surrounded by wrapper text.
    const firstObj = trimmed.indexOf("{");
    const firstArr = trimmed.indexOf("[");
    const start =
      firstObj >= 0 && (firstArr < 0 || firstObj < firstArr) ? firstObj : firstArr;
    if (start < 0) return null;
    const closeChar = trimmed[start] === "{" ? "}" : "]";
    const end = trimmed.lastIndexOf(closeChar);
    if (end <= start) return null;
    try {
      return JSON.parse(trimmed.slice(start, end + 1));
    } catch {
      return null;
    }
  }
}

function extractTitleHint(title: string): string | null {
  const m = /\(([^)]+)\)/.exec(title);
  if (!m?.[1]) return null;
  const inner = m[1].trim();
  if (!inner) return null;
  const parsed = parseJsonLoose(inner);
  const rec = asRecord(parsed);
  if (rec) {
    return (
      pickString(rec, "page", "title", "key", "q", "query", "id", "new_title") ??
      truncateText(inner, 48)
    );
  }
  return truncateText(inner, 48);
}

/**
 * Parses a balanced `{ ... }` JSON object starting at `startIdx` in `text`.
 * Returns `{ end, rec }` when balanced and valid JSON, or `null` otherwise.
 */
function parseBalancedObjectAt(
  text: string,
  startIdx: number,
): { end: number; rec: Record<string, unknown> } | null {
  let depth = 0;
  let inString = false;
  let escaped = false;
  for (let i = startIdx; i < text.length; i++) {
    const ch = text[i]!;
    if (inString) {
      if (escaped) {
        escaped = false;
      } else if (ch === "\\") {
        escaped = true;
      } else if (ch === '"') {
        inString = false;
      }
      continue;
    }
    if (ch === '"') {
      inString = true;
    } else if (ch === "{") {
      depth += 1;
    } else if (ch === "}") {
      depth -= 1;
      if (depth === 0) {
        const slice = text.slice(startIdx, i + 1);
        try {
          const rec = asRecord(JSON.parse(slice));
          return rec ? { end: i, rec } : null;
        } catch {
          return null;
        }
      }
    }
  }
  return null;
}

/**
 * Scans a possibly truncated text blob (e.g. middle-truncated `<truncated N of M bytes ...>`
 * or head/tail-truncated tool output, even when a chunk begins inside a cut-off string literal)
 * and returns every intact JSON object matching `accept`.
 */
function extractIntactJsonObjects(
  raw: string,
  accept: (rec: Record<string, unknown>) => boolean,
): Record<string, unknown>[] {
  const chunks = raw.split(/<truncated[^>]*>/gi);
  const results: Record<string, unknown>[] = [];
  const startPattern = /(?:^|[\s,[])(?=\{"[a-zA-Z0-9_]+"\s*:)/g;

  for (const chunk of chunks) {
    startPattern.lastIndex = 0;
    let cursorFloor = -1;
    let match: RegExpExecArray | null;
    while ((match = startPattern.exec(chunk)) !== null) {
      const startIdx = match.index + match[0].length;
      if (startIdx <= cursorFloor) continue;
      const parsed = parseBalancedObjectAt(chunk, startIdx);
      if (parsed && accept(parsed.rec)) {
        results.push(parsed.rec);
        cursorFloor = parsed.end;
        startPattern.lastIndex = parsed.end + 1;
      }
    }
  }

  return results;
}

function isMemoryRecordCandidate(rec: Record<string, unknown>): boolean {
  if ("relation" in rec) return false; // Exclude parentRefs entries
  if (!pickString(rec, "key", "memoryKey")) return false;
  return (
    typeof rec.content === "string" ||
    typeof rec.summary === "string" ||
    typeof rec.author === "string" ||
    typeof rec.updatedMs === "number" ||
    Array.isArray(rec.tags)
  );
}

function isWikiRecordCandidate(rec: Record<string, unknown>): boolean {
  if (!pickString(rec, "title", "pageId", "page_id")) return false;
  return (
    typeof rec.pageId === "string" ||
    typeof rec.page_id === "string" ||
    typeof rec.spaceId === "string" ||
    typeof rec.space_id === "string" ||
    typeof rec.snippet === "string" ||
    typeof rec.heading === "string" ||
    typeof rec.rev === "number"
  );
}

function extractIntentLoose(raw: string | null | undefined): string | null {
  if (!raw) return null;
  const m = /"intent"\s*:\s*"([a-zA-Z_-]+)"/.exec(raw);
  return m?.[1]?.toLowerCase() ?? null;
}

function extractWeightsLoose(raw: string | null | undefined): MemoryWeights | null {
  if (!raw) return null;
  const nestedMatch = /"tierWeights"\s*:\s*(\{[^}]+\})/i.exec(raw);
  if (nestedMatch?.[1]) {
    const parsed = asRecord(parseJsonLoose(nestedMatch[1]));
    if (parsed) {
      const l1 = pickNumber(parsed, "l1", "L1");
      const l2 = pickNumber(parsed, "l2", "L2");
      const l3 = pickNumber(parsed, "l3", "L3");
      if (l1 != null || l2 != null || l3 != null) {
        return { l1: l1 ?? 1, l2: l2 ?? 1, l3: l3 ?? 1 };
      }
    }
  }
  const w1 = /"weight_?[Ll]1"\s*:\s*([0-9.]+)/.exec(raw);
  const w2 = /"weight_?[Ll]2"\s*:\s*([0-9.]+)/.exec(raw);
  const w3 = /"weight_?[Ll]3"\s*:\s*([0-9.]+)/.exec(raw);
  if (w1 || w2 || w3) {
    return {
      l1: w1 ? Number(w1[1]) : 1,
      l2: w2 ? Number(w2[1]) : 1,
      l3: w3 ? Number(w3[1]) : 1,
    };
  }
  return null;
}

/** Identifies whether a tool entry queries or updates Shared Memory or LLM Wiki. */
export function classifyKnowledgeTool(
  entry: Extract<AgentEntry, { type: "tool" }>,
): { domain: KnowledgeDomain; op: string; mode: KnowledgeOpMode; autoRecall: boolean } | null {
  const hay = `${entry.title || ""} ${entry.command || ""}`;
  const match = KNOWLEDGE_TOOL_RE.exec(hay);
  if (match?.[1]) {
    const op = match[1].toLowerCase();
    const domain: KnowledgeDomain = op.startsWith("memory_") ? "memory" : "wiki";
    const mode: KnowledgeOpMode = WRITE_OPS.has(op) ? "write" : "read";
    const autoRecall =
      entry.id.startsWith("ta-recall-") ||
      entry.id.startsWith("tw-recall-") ||
      /auto\s*recall/i.test(entry.title || "") ||
      op === "memory_recall";
    return { domain, op, mode, autoRecall };
  }

  // Fallback: detect by output schema when an agent replaces the tool title with a human summary.
  const out = entry.output || "";
  if (out) {
    if (
      (/"tierWeights"\s*:/.test(out) && /"memories"\s*:/.test(out)) ||
      (/"evidenceCount"\s*:/.test(out) && /"parentRefs"\s*:/.test(out)) ||
      (/"autoRecall"\s*:\s*true/.test(out) && /"weightL1"\s*:/.test(out))
    ) {
      const autoRecall =
        entry.id.startsWith("ta-recall-") ||
        entry.id.startsWith("tw-recall-") ||
        /"autoRecall"\s*:\s*true/.test(out);
      return { domain: "memory", op: "memory_search", mode: "read", autoRecall };
    }
    if (
      /"pageId"\s*:/.test(out) &&
      (/"chunkId"\s*:/.test(out) ||
        /"spaceId"\s*:/.test(out) ||
        /"highlights"\s*:/.test(out) ||
        /"autoRecall"\s*:\s*true/.test(out))
    ) {
      const autoRecall =
        entry.id.startsWith("tw-recall-") || /"autoRecall"\s*:\s*true/.test(out);
      return { domain: "wiki", op: "wiki_search", mode: "read", autoRecall };
    }
    if (
      /wiki/i.test(entry.title || "") &&
      (/^\s*#\s*Index\b/m.test(out) || /\[\[[^\]|#]+/.test(out))
    ) {
      return { domain: "wiki", op: "wiki_index", mode: "read", autoRecall: false };
    }
  }
  return null;
}

function makeMemoryNodeId(projectKey: string | null, key: string): string {
  return `mem:${(projectKey || "__default__").toLowerCase()}::${key.toLowerCase()}`;
}

function makeWikiNodeId(space: string, idOrTitle: string): string {
  return `wiki:${(space || "project").toLowerCase()}::${idOrTitle.toLowerCase()}`;
}

function pushUnique<T>(arr: T[], value: T) {
  if (!arr.includes(value)) arr.push(value);
}

function parseWeights(obj: Record<string, unknown> | null): MemoryWeights | null {
  if (!obj) return null;
  const nested = asRecord(obj.tierWeights ?? obj.tier_weights);
  if (nested) {
    const nl1 = pickNumber(nested, "l1", "L1");
    const nl2 = pickNumber(nested, "l2", "L2");
    const nl3 = pickNumber(nested, "l3", "L3");
    if (nl1 != null || nl2 != null || nl3 != null) {
      return { l1: nl1 ?? 1, l2: nl2 ?? 1, l3: nl3 ?? 1 };
    }
  }
  const l1 = pickNumber(obj, "weightL1", "weight_l1");
  const l2 = pickNumber(obj, "weightL2", "weight_l2");
  const l3 = pickNumber(obj, "weightL3", "weight_l3");
  if (l1 == null && l2 == null && l3 == null) return null;
  return { l1: l1 ?? 1, l2: l2 ?? 1, l3: l3 ?? 1 };
}

interface ParsedMemoryHit {
  key: string;
  tier: MemoryTier;
  confidence: number | null;
  evidenceCount: number | null;
  generalizability: string | null;
  projectName: string | null;
  projectKey: string | null;
  preview: string;
  fullContent?: string;
  tags: string[];
  parentKeys: string[];
  sourceTitles: string[];
}

function extractMemoryItem(raw: unknown): ParsedMemoryHit | null {
  const rec = asRecord(raw);
  if (!rec) return null;
  const key = pickString(rec, "key", "memoryKey", "title", "id");
  if (!key) return null;
  const tier = normalizeTier(pickString(rec, "tier") ?? "l1");
  const confidence = pickNumber(rec, "confidence");
  const evidenceCount = pickNumber(rec, "evidenceCount", "evidence_count");
  const generalizability = pickString(rec, "generalizability");
  const projectName = pickString(rec, "projectName", "project_name");
  const projectKey = pickString(rec, "projectKey", "project_key");
  const preview = pickString(rec, "content", "summary", "text", "snippet") ?? "";
  const tags = Array.isArray(rec.tags)
    ? rec.tags.filter((t): t is string => typeof t === "string" && t.trim().length > 0)
    : [];
  const parentRaw = Array.isArray(rec.parentRefs)
    ? rec.parentRefs
    : Array.isArray(rec.parent_refs)
      ? rec.parent_refs
      : [];
  const parentKeys = parentRaw
    .map((p) => {
      if (typeof p === "string") return p.trim();
      return pickString(asRecord(p), "key") ?? "";
    })
    .filter(Boolean);
  const sourceRaw = Array.isArray(rec.sourceRefs)
    ? rec.sourceRefs
    : Array.isArray(rec.source_refs)
      ? rec.source_refs
      : [];
  const sourceTitles = sourceRaw
    .map((s) => {
      const sr = asRecord(s);
      return pickString(sr, "title", "id") ?? "";
    })
    .filter(Boolean);
  return {
    key,
    tier,
    confidence,
    evidenceCount,
    generalizability,
    projectName,
    projectKey,
    preview,
    tags,
    parentKeys,
    sourceTitles,
  };
}

function parseMemoryOutput(
  entry: Extract<AgentEntry, { type: "tool" }>,
  op: string,
): {
  items: ParsedMemoryHit[];
  intent: string | null;
  weights: MemoryWeights | null;
  autoRecall: boolean;
} {
  const parsed = parseJsonLoose(entry.output);
  const rec = asRecord(parsed);
  let intent = pickString(rec, "intent") ?? extractIntentLoose(entry.output);
  const weights = parseWeights(rec) ?? extractWeightsLoose(entry.output);
  const autoRecall = Boolean(
    rec?.autoRecall ||
      /"autoRecall"\s*:\s*true/.test(entry.output || "") ||
      /auto\s*recall/i.test(entry.title || ""),
  );
  if (!intent) {
    const intentMatch = /auto\s*recall\s*·\s*([a-z]+)/i.exec(entry.title || "");
    if (intentMatch?.[1]) intent = intentMatch[1].toLowerCase();
  }

  let rawList: unknown[] = [];
  if (Array.isArray(parsed)) {
    rawList = parsed;
  } else if (rec) {
    if (Array.isArray(rec.items)) rawList = rec.items;
    else if (Array.isArray(rec.memories)) rawList = rec.memories;
    else if (Array.isArray(rec.results)) rawList = rec.results;
    else if (rec.item) rawList = [rec.item];
    else if (rec.memory) rawList = [rec.memory];
    else if (pickString(rec, "key")) rawList = [rec];
  } else if (entry.output) {
    // Handle middle/head/tail-truncated JSON outputs (e.g. Antigravity preview truncation or 64KB tail cap).
    rawList = extractIntactJsonObjects(entry.output, isMemoryRecordCandidate);
  }

  const items: ParsedMemoryHit[] = [];
  for (const item of rawList) {
    const hit = extractMemoryItem(item);
    if (hit) items.push(hit);
  }

  // Fallback for in-flight or heavily truncated outputs where no complete JSON object survived.
  if (items.length === 0) {
    const hint = extractTitleHint(entry.title || "");
    const fallbackKey =
      hint && !/auto\s*recall/i.test(hint)
        ? hint
        : entry.output?.trim()
          ? truncateText(entry.title || op, 48)
          : null;
    if (fallbackKey) {
      items.push({
        key: fallbackKey,
        tier: "l1",
        confidence: null,
        evidenceCount: null,
        generalizability: null,
        projectName: null,
        projectKey: null,
        preview: entry.output ? truncateText(entry.output, 160) : `${op} (${fallbackKey})`,
        tags: [],
        parentKeys: [],
        sourceTitles: [],
      });
    }
  }

  return { items, intent, weights, autoRecall };
}

interface ParsedWikiHit {
  pageId: string | null;
  title: string;
  kind: string | null;
  space: string;
  snippet: string;
  fullContent?: string;
}

function extractWikiItem(raw: unknown, defaultSpace: string): ParsedWikiHit | null {
  const rec = asRecord(raw);
  if (!rec) return null;
  const title = pickString(rec, "title", "new_title", "page", "slug", "name");
  const pageId = pickString(rec, "pageId", "page_id", "id");
  if (!title && !pageId) return null;
  const kind = pickString(rec, "kind");
  const space = pickString(rec, "spaceId", "space_id", "space") ?? defaultSpace;
  const fullBody =
    pickString(rec, "body", "content", "snippet", "summary", "excerpt", "heading") ?? "";
  const snippet =
    pickString(rec, "snippet", "summary", "heading", "body", "excerpt") ?? "";
  return {
    pageId,
    title: title ?? pageId!,
    kind,
    space,
    snippet: truncateText(snippet, 180),
    fullContent: fullBody || snippet,
  };
}

function extractWikiLinksFromMarkdown(raw: string, defaultSpace: string): ParsedWikiHit[] {
  const hits: ParsedWikiHit[] = [];
  const seen = new Set<string>();
  const linkRe = /\[\[([^\]|#]+)(?:#[^\]|]+)?(?:\|([^\]]+))?\]\]/g;
  let m: RegExpExecArray | null;
  while ((m = linkRe.exec(raw)) !== null && hits.length < 10) {
    const title = (m[1] ?? "").trim();
    if (!title || seen.has(title.toLowerCase())) continue;
    seen.add(title.toLowerCase());
    hits.push({
      pageId: null,
      title,
      kind: "page",
      space: defaultSpace,
      snippet: "",
    });
  }
  return hits;
}

function parseWikiOutput(
  entry: Extract<AgentEntry, { type: "tool" }>,
  op: string,
): ParsedWikiHit[] {
  const parsed = parseJsonLoose(entry.output);
  const rec = asRecord(parsed);
  const defaultSpace = pickString(rec, "space", "spaceId", "space_id") ?? "project";

  let rawList: unknown[] = [];
  if (Array.isArray(parsed)) {
    rawList = parsed;
  } else if (rec) {
    if (Array.isArray(rec.hits)) rawList = rec.hits;
    else if (Array.isArray(rec.pages)) rawList = rec.pages;
    else if (Array.isArray(rec.nodes)) rawList = rec.nodes;
    else if (Array.isArray(rec.backlinks)) rawList = rec.backlinks;
    else if (Array.isArray(rec.results)) rawList = rec.results;
    else if (rec.page && typeof rec.page === "object") rawList = [rec.page];
    else if (pickString(rec, "title", "new_title", "pageId", "page_id", "id")) rawList = [rec];
  } else if (entry.output) {
    rawList = extractIntactJsonObjects(entry.output, isWikiRecordCandidate);
  }

  const hits: ParsedWikiHit[] = [];
  for (const item of rawList) {
    const hit = extractWikiItem(item, defaultSpace);
    if (hit) hits.push(hit);
  }

  if (hits.length === 0 && entry.output) {
    const mdHits = extractWikiLinksFromMarkdown(entry.output, defaultSpace);
    if (mdHits.length > 0) return mdHits;
  }

  if (hits.length === 0) {
    const hint = extractTitleHint(entry.title || "");
    if (hint) {
      hits.push({
        pageId: null,
        title: hint,
        kind: op === "wiki_index" ? "index" : "page",
        space: defaultSpace,
        snippet: entry.output ? truncateText(entry.output, 160) : op,
      });
    } else if (op === "wiki_index") {
      hits.push({
        pageId: "index",
        title: "Wiki Index",
        kind: "index",
        space: defaultSpace,
        snippet: entry.output ? truncateText(entry.output, 160) : "wiki_index",
      });
    }
  }

  return hits;
}

/**
 * Extracts structured Memory & LLM Wiki attribution across an entire agent conversation.
 * Works uniformly for ThoughtWorker, Claude Code, Codex, Copilot, Gemini, Cursor, and ACP agents.
 */
export function extractSessionKnowledge(entries: readonly AgentEntry[]): SessionKnowledgeTrace {
  const memoryMap = new Map<string, MemoryTraceRef>();
  const wikiMap = new Map<string, WikiTraceRef>();
  const byTurn = new Map<number, TurnKnowledgeSummary>();
  const byToolId = new Map<string, ToolKnowledgeSummary>();

  let currentTurn = -1;
  let memoryCallCount = 0;
  let wikiCallCount = 0;

  const ensureTurn = (turn: number): TurnKnowledgeSummary => {
    let summary = byTurn.get(turn);
    if (!summary) {
      summary = {
        turn,
        userRowIndex: null,
        replyRowIndex: null,
        userPrompt: "",
        agentReply: "",
        memories: [],
        wikiPages: [],
        tools: [],
        intent: null,
        weights: null,
        hasAutoRecall: false,
      };
      byTurn.set(turn, summary);
    }
    return summary;
  };

  entries.forEach((entry, index) => {
    if (entry.type === "user" && !entry.steered) {
      currentTurn += 1;
      const t = ensureTurn(currentTurn);
      t.userRowIndex = index;
      t.userPrompt = userMessageText(entry.text);
      return;
    }

    const turnKey = Math.max(0, currentTurn);
    if (entry.type === "agent" && entry.text.trim()) {
      const t = ensureTurn(turnKey);
      t.replyRowIndex = index;
      t.agentReply = entry.text;
      return;
    }

    if (entry.type !== "tool") return;
    const classified = classifyKnowledgeTool(entry);
    if (!classified) return;

    const t = ensureTurn(turnKey);
    const { domain, op, mode } = classified;

    if (domain === "memory") {
      memoryCallCount += 1;
      const parsed = parseMemoryOutput(entry, op);
      const isAuto = classified.autoRecall || parsed.autoRecall;
      if (isAuto) t.hasAutoRecall = true;
      if (parsed.intent && !t.intent) t.intent = parsed.intent;
      if (parsed.weights && !t.weights) t.weights = parsed.weights;

      const nodeIds: string[] = [];
      const tiers: MemoryTier[] = [];
      const labels: string[] = [];

      for (const hit of parsed.items) {
        const nodeId = makeMemoryNodeId(hit.projectKey, hit.key);
        let ref = memoryMap.get(nodeId);
        if (!ref) {
          ref = {
            nodeId,
            key: hit.key,
            tier: hit.tier,
            confidence: hit.confidence,
            evidenceCount: hit.evidenceCount,
            generalizability: hit.generalizability,
            projectName: hit.projectName,
            projectKey: hit.projectKey,
            preview: truncateText(hit.preview, 200),
            fullContent: hit.preview,
            tags: [...hit.tags],
            parentKeys: [...hit.parentKeys],
            sourceTitles: [...hit.sourceTitles],
            ops: [op],
            autoRecalled: isAuto,
            intent: parsed.intent,
            weights: parsed.weights,
            turns: [turnKey],
            toolIds: [entry.id],
          };
          memoryMap.set(nodeId, ref);
        } else {
          if (hit.tier === "l3" || (hit.tier === "l2" && ref.tier === "l1")) ref.tier = hit.tier;
          if (hit.confidence != null) ref.confidence = hit.confidence;
          if (hit.evidenceCount != null) ref.evidenceCount = hit.evidenceCount;
          if (hit.generalizability && !ref.generalizability) ref.generalizability = hit.generalizability;
          if (hit.preview && !ref.preview) ref.preview = truncateText(hit.preview, 200);
          if (hit.preview && (!ref.fullContent || hit.preview.length > ref.fullContent.length)) {
            ref.fullContent = hit.preview;
          }
          if (isAuto) ref.autoRecalled = true;
          if (parsed.intent && !ref.intent) ref.intent = parsed.intent;
          if (parsed.weights && !ref.weights) ref.weights = parsed.weights;
          for (const tag of hit.tags) pushUnique(ref.tags, tag);
          for (const pk of hit.parentKeys) pushUnique(ref.parentKeys, pk);
          for (const st of hit.sourceTitles) pushUnique(ref.sourceTitles, st);
          pushUnique(ref.ops, op);
          pushUnique(ref.turns, turnKey);
          pushUnique(ref.toolIds, entry.id);
        }

        pushUnique(nodeIds, nodeId);
        pushUnique(tiers, ref.tier);
        pushUnique(labels, ref.key);
        if (!t.memories.some((m) => m.nodeId === ref.nodeId)) {
          t.memories.push(ref);
        }
      }

      const toolSummary: ToolKnowledgeSummary = {
        toolId: entry.id,
        entryIndex: index,
        turn: turnKey,
        domain: "memory",
        op,
        mode,
        autoRecall: isAuto,
        count: parsed.items.length,
        tiers,
        labels,
        intent: parsed.intent,
        primaryNodeId: nodeIds[0] ?? null,
        nodeIds,
      };
      byToolId.set(entry.id, toolSummary);
      t.tools.push(toolSummary);
    } else {
      wikiCallCount += 1;
      const isWikiAuto = classified.autoRecall || /"autoRecall"\s*:\s*true/.test(entry.output || "");
      if (isWikiAuto) t.hasAutoRecall = true;
      const hits = parseWikiOutput(entry, op);
      const nodeIds: string[] = [];
      const labels: string[] = [];

      for (const hit of hits) {
        const nodeId = makeWikiNodeId(hit.space, hit.pageId || hit.title);
        let ref = wikiMap.get(nodeId);
        if (!ref) {
          ref = {
            nodeId,
            pageId: hit.pageId,
            title: hit.title,
            kind: hit.kind,
            space: hit.space,
            snippet: hit.snippet,
            fullContent: hit.fullContent ?? hit.snippet,
            ops: [op],
            autoRecalled: isWikiAuto,
            turns: [turnKey],
            toolIds: [entry.id],
          };
          wikiMap.set(nodeId, ref);
        } else {
          if (hit.pageId && !ref.pageId) ref.pageId = hit.pageId;
          if (hit.kind && !ref.kind) ref.kind = hit.kind;
          if (hit.snippet && !ref.snippet) ref.snippet = hit.snippet;
          if (hit.fullContent && (!ref.fullContent || hit.fullContent.length > ref.fullContent.length)) {
            ref.fullContent = hit.fullContent;
          }
          if (isWikiAuto) ref.autoRecalled = true;
          pushUnique(ref.ops, op);
          pushUnique(ref.turns, turnKey);
          pushUnique(ref.toolIds, entry.id);
        }

        pushUnique(nodeIds, nodeId);
        pushUnique(labels, ref.title);
        if (!t.wikiPages.some((w) => w.nodeId === ref.nodeId)) {
          t.wikiPages.push(ref);
        }
      }

      const toolSummary: ToolKnowledgeSummary = {
        toolId: entry.id,
        entryIndex: index,
        turn: turnKey,
        domain: "wiki",
        op,
        mode,
        autoRecall: isWikiAuto,
        count: hits.length,
        tiers: [],
        labels,
        intent: null,
        primaryNodeId: nodeIds[0] ?? null,
        nodeIds,
      };
      byToolId.set(entry.id, toolSummary);
      t.tools.push(toolSummary);
    }
  });

  const turns = [...byTurn.values()].sort((a, b) => a.turn - b.turn);
  const memories = [...memoryMap.values()];
  const wikiPages = [...wikiMap.values()];
  const hasAny =
    memories.length > 0 ||
    wikiPages.length > 0 ||
    memoryCallCount > 0 ||
    wikiCallCount > 0;

  return {
    memories,
    wikiPages,
    turns,
    byTurn,
    byToolId,
    memoryCallCount,
    wikiCallCount,
    hasAny,
  };
}

export function turnNodeId(turn: number): string {
  return `turn:${turn}`;
}

export function outcomeNodeId(turn: number): string {
  return `outcome:${turn}`;
}

/**
 * Builds a 4-column DishUI InferenceChain graph for ANY agent conversation:
 * `User Turns` -> `Shared Memory (L1/L2/L3)` -> `LLM Wiki` -> `Agent Outcomes`.
 */
export function buildAgentKnowledgeChainModel(
  _task: AgentTask | null,
  entries: readonly AgentEntry[],
  tx: (s: string) => string = (s) => s,
): AgentKnowledgeChainModel {
  const trace = extractSessionKnowledge(entries);
  const memoryByNodeId = new Map<string, MemoryTraceRef>();
  const wikiByNodeId = new Map<string, WikiTraceRef>();
  const turnByNodeId = new Map<string, TurnKnowledgeSummary>();
  const outcomeByNodeId = new Map<string, TurnKnowledgeSummary>();

  const nodes: InferenceChainNode[] = [];
  const edges: InferenceChainEdge[] = [];
  const edgeSeen = new Set<string>();

  const addEdge = (from: string, to: string, label?: string, weight = 1) => {
    const id = `${from}->${to}`;
    if (edgeSeen.has(id) || from === to) return;
    edgeSeen.add(id);
    edges.push({ id, from, to, label, weight });
  };

  // Focus on turns with knowledge when there are many turns; keep all turns for small sessions.
  const visibleTurns =
    trace.turns.length > 10 && trace.hasAny
      ? trace.turns.filter(
          (t) => t.memories.length > 0 || t.wikiPages.length > 0 || t.tools.length > 0,
        )
      : trace.turns;

  for (const t of visibleTurns) {
    const tId = turnNodeId(t.turn);
    turnByNodeId.set(tId, t);
    const turnLabel = `T${t.turn + 1}`;
    const metaParts: string[] = [];
    if (t.memories.length > 0) metaParts.push(`${t.memories.length} mem`);
    if (t.wikiPages.length > 0) metaParts.push(`${t.wikiPages.length} wiki`);
    if (t.intent) metaParts.push(t.intent);

    nodes.push({
      id: tId,
      columnId: "turns",
      title: t.userPrompt ? `${turnLabel} · ${truncateText(t.userPrompt, 42)}` : turnLabel,
      preview: t.userPrompt ? truncateText(t.userPrompt, 140) : tx("User prompt"),
      meta: metaParts.length > 0 ? metaParts.join(" · ") : tx("Direct turn"),
      tone: "source",
      tags: t.hasAutoRecall ? ["auto-recall"] : [],
    });

    const oId = outcomeNodeId(t.turn);
    outcomeByNodeId.set(oId, t);
    const writes = t.tools.filter((tool) => tool.mode === "write");
    const outcomeTags: string[] = [];
    if (writes.some((w) => w.domain === "memory")) outcomeTags.push("mem-write");
    if (writes.some((w) => w.domain === "wiki")) outcomeTags.push("wiki-write");

    nodes.push({
      id: oId,
      columnId: "outcomes",
      title: t.agentReply
        ? `${turnLabel} · ${truncateText(t.agentReply, 42)}`
        : `${turnLabel} · ${tx("Agent reply")}`,
      preview: t.agentReply
        ? truncateText(t.agentReply, 150)
        : tx("Turn in progress or tool-only turn"),
      meta:
        t.memories.length > 0 || t.wikiPages.length > 0
          ? `${t.memories.length} mem · ${t.wikiPages.length} wiki`
          : tx("No knowledge lookup"),
      tone: t.memories.length > 0 || t.wikiPages.length > 0 ? "l3" : "neutral",
      tags: outcomeTags,
    });

    if (t.memories.length === 0 && t.wikiPages.length === 0) {
      addEdge(tId, oId, tx("direct"), 0.5);
    }
  }

  for (const mem of trace.memories) {
    memoryByNodeId.set(mem.nodeId, mem);
    const metaParts: string[] = [mem.tier.toUpperCase()];
    if (mem.projectName) metaParts.push(mem.projectName);
    if (mem.autoRecalled) metaParts.push(tx("Auto"));
    if (mem.ops.includes("memory_save")) metaParts.push(tx("Saved"));

    const tags = [...mem.tags.slice(0, 2)];
    if (mem.intent && tags.length < 2) tags.push(mem.intent);

    nodes.push({
      id: mem.nodeId,
      columnId: "memory",
      title: mem.key,
      preview: mem.preview || mem.generalizability || undefined,
      meta: metaParts.join(" · "),
      confidence: mem.confidence ?? undefined,
      evidenceCount: mem.evidenceCount ?? undefined,
      tone: mem.tier,
      tags,
    });

    for (const turn of mem.turns) {
      const tId = turnNodeId(turn);
      const oId = outcomeNodeId(turn);
      if (turnByNodeId.has(tId)) {
        const edgeLabel = mem.ops.includes("memory_save")
          ? "save"
          : mem.autoRecalled
            ? "recall"
            : "search";
        addEdge(tId, mem.nodeId, edgeLabel, mem.confidence ?? 0.85);
      }
      if (outcomeByNodeId.has(oId)) {
        addEdge(mem.nodeId, oId, mem.tier.toUpperCase(), mem.confidence ?? 0.85);
      }
    }
  }

  for (const wiki of trace.wikiPages) {
    wikiByNodeId.set(wiki.nodeId, wiki);
    const metaParts: string[] = [wiki.space === "global" ? tx("Global") : tx("Project")];
    if (wiki.kind) metaParts.push(wiki.kind);
    if (wiki.ops.includes("wiki_write")) metaParts.push(tx("Updated"));
    else if (wiki.ops.includes("wiki_read")) metaParts.push(tx("Read"));
    else if (wiki.ops.includes("wiki_search")) metaParts.push(tx("Search"));

    nodes.push({
      id: wiki.nodeId,
      columnId: "wiki",
      title: wiki.title,
      preview: wiki.snippet || undefined,
      meta: metaParts.join(" · "),
      tone: "l1",
      tags: wiki.ops.slice(0, 2).map((o) => o.replace(/^wiki_/, "")),
    });

    for (const turn of wiki.turns) {
      const tId = turnNodeId(turn);
      const oId = outcomeNodeId(turn);
      if (turnByNodeId.has(tId)) {
        const opLabel = wiki.ops[0]?.replace(/^wiki_/, "") ?? "wiki";
        addEdge(tId, wiki.nodeId, opLabel, 0.9);
      }
      if (outcomeByNodeId.has(oId)) {
        addEdge(wiki.nodeId, oId, wiki.ops.includes("wiki_write") ? "write" : "wiki", 0.9);
      }
    }
  }

  // Link Shared Memory -> LLM Wiki when a memory explicitly cites a referenced wiki page.
  for (const mem of trace.memories) {
    if (mem.sourceTitles.length === 0) continue;
    const loweredSources = mem.sourceTitles.map((s) => s.toLowerCase());
    for (const wiki of trace.wikiPages) {
      const titleLower = wiki.title.toLowerCase();
      const idLower = wiki.pageId?.toLowerCase() ?? "";
      if (
        loweredSources.some(
          (src) => src === titleLower || (idLower && src === idLower) || src.includes(titleLower),
        )
      ) {
        addEdge(mem.nodeId, wiki.nodeId, "cites", 0.95);
      }
    }
  }

  const columns: InferenceChainColumn[] = [
    {
      id: "turns",
      label: tx("User Turns"),
      subtitle: tx("Session Prompts"),
      tone: "source",
      metric: String(visibleTurns.length),
    },
    {
      id: "memory",
      label: tx("Shared Memory"),
      subtitle: tx("L1 · L2 · L3 DuckDB"),
      tone: "l2",
      metric: String(trace.memories.length),
    },
    {
      id: "wiki",
      label: tx("LLM Wiki"),
      subtitle: tx("Project & Global"),
      tone: "l1",
      metric: String(trace.wikiPages.length),
    },
    {
      id: "outcomes",
      label: tx("Agent Outcomes"),
      subtitle: tx("Grounded Replies"),
      tone: "l3",
      metric: String(visibleTurns.length),
    },
  ];

  const groundedTurns = trace.turns.filter(
    (t) => t.memories.length > 0 || t.wikiPages.length > 0,
  ).length;

  const metrics: InferenceChainMetric[] = [
    { label: tx("Memory"), value: trace.memories.length, tone: "l2" },
    { label: tx("Wiki"), value: trace.wikiPages.length, tone: "l1" },
    { label: tx("Grounded"), value: `${groundedTurns}/${trace.turns.length}`, tone: "l3" },
    { label: tx("Links"), value: edges.length, tone: "accent" },
  ];

  return {
    columns,
    nodes,
    edges,
    metrics,
    trace,
    memoryByNodeId,
    wikiByNodeId,
    turnByNodeId,
    outcomeByNodeId,
  };
}

function stripTaskCwd(task: AgentTask | null, text: string): string {
  if (!task?.cwd) return text;
  const prefix = task.cwd.endsWith("/") ? task.cwd : `${task.cwd}/`;
  return text.replaceAll(prefix, "");
}

function formatToolDisplayTitle(
  task: AgentTask | null,
  entry: Extract<AgentEntry, { type: "tool" }>,
): string {
  if (entry.kind === "execute") {
    const raw = entry.command || entry.title || entry.kind;
    const { command } = splitLeadingCd(raw);
    return truncateText(stripTaskCwd(task, command), 76);
  }
  const raw = entry.title || entry.kind || "tool";
  return truncateText(stripTaskCwd(task, raw), 76);
}

function mapToolStatus(status: Extract<AgentEntry, { type: "tool" }>["status"]): ExecutionTraceStepStatus {
  if (status === "failed") return "failed";
  if (status === "completed") return "completed";
  if (status === "pending") return "pending";
  return "running";
}

function mapSubagentStatus(
  status: Extract<AgentEntry, { type: "subagent" }>["status"],
): ExecutionTraceStepStatus {
  if (status === "failed" || status === "cancelled") return "failed";
  if (status === "done") return "completed";
  return "running";
}

function classifyRegularToolDisplay(
  kind: string,
  tx: (s: string) => string,
): {
  badge: string;
  tone: ExecutionTraceLaneTone;
  foldable: boolean;
  foldKey: string;
  foldLabel: string;
  milestone: boolean;
} {
  switch (kind) {
    case "read":
      return {
        badge: tx("Read"),
        tone: "neutral",
        foldable: true,
        foldKey: "tool:read",
        foldLabel: tx("Read"),
        milestone: false,
      };
    case "search":
      return {
        badge: tx("Search"),
        tone: "neutral",
        foldable: true,
        foldKey: "tool:search",
        foldLabel: tx("Search"),
        milestone: false,
      };
    case "execute":
      return {
        badge: tx("Run"),
        tone: "warning",
        foldable: true,
        foldKey: "tool:execute",
        foldLabel: tx("Run"),
        milestone: false,
      };
    case "edit":
      return {
        badge: tx("Edit"),
        tone: "warning",
        foldable: false,
        foldKey: "tool:edit",
        foldLabel: tx("Edit"),
        milestone: true,
      };
    case "move":
      return {
        badge: tx("Move"),
        tone: "warning",
        foldable: false,
        foldKey: "tool:move",
        foldLabel: tx("Move"),
        milestone: true,
      };
    case "delete":
      return {
        badge: tx("Delete"),
        tone: "danger",
        foldable: false,
        foldKey: "tool:delete",
        foldLabel: tx("Delete"),
        milestone: true,
      };
    case "fetch":
      return {
        badge: tx("Fetch"),
        tone: "info",
        foldable: true,
        foldKey: "tool:fetch",
        foldLabel: tx("Fetch"),
        milestone: false,
      };
    case "think":
      return {
        badge: tx("Think"),
        tone: "neutral",
        foldable: true,
        foldKey: "tool:think",
        foldLabel: tx("Think"),
        milestone: false,
      };
    default:
      return {
        badge: tx("Tool"),
        tone: "neutral",
        foldable: true,
        foldKey: "tool:other",
        foldLabel: tx("Tool"),
        milestone: false,
      };
  }
}

/**
 * Builds a chronological swimlane `ExecutionTrace` model capturing the exact calling order
 * across Conversation (Prompt/Reply), Shared Memory, LLM Wiki, and Tools/Subagents.
 */
export function buildAgentExecutionTraceModel(
  task: AgentTask | null,
  entries: readonly AgentEntry[],
  trace: SessionKnowledgeTrace,
  tx: (s: string) => string = (s) => s,
): AgentExecutionTraceModel {
  const memoryById = new Map(trace.memories.map((m) => [m.nodeId, m]));
  const wikiById = new Map(trace.wikiPages.map((w) => [w.nodeId, w]));

  const steps: ExecutionTraceStep[] = [];
  const detailByStepId = new Map<string, ExecutionStepDetail>();
  const stepIdByKnowledgeNodeId = new Map<string, string>();
  const groupsByTurn = new Map<
    number,
    {
      turn: number;
      prompt: string;
      memCount: number;
      wikiCount: number;
      toolCount: number;
      durationMs: number | null;
    }
  >();

  let currentTurn = -1;
  let order = 0;
  let conversationStepCount = 0;
  let memoryStepCount = 0;
  let wikiStepCount = 0;
  let regularToolCount = 0;
  let subagentCount = 0;

  const ensureGroup = (turn: number) => {
    let g = groupsByTurn.get(turn);
    if (!g) {
      g = { turn, prompt: "", memCount: 0, wikiCount: 0, toolCount: 0, durationMs: null };
      groupsByTurn.set(turn, g);
    }
    return g;
  };

  entries.forEach((entry, index) => {
    if (entry.type === "user" && !entry.steered) {
      currentTurn += 1;
      const g = ensureGroup(currentTurn);
      const promptText = userMessageText(entry.text);
      g.prompt = promptText;
      if (entry.sentMs != null && entry.doneMs != null && entry.doneMs >= entry.sentMs) {
        g.durationMs = entry.doneMs - entry.sentMs;
      }

      order += 1;
      conversationStepCount += 1;
      const stepId = `step:turn:${currentTurn}`;
      const kNodeId = turnNodeId(currentTurn);
      stepIdByKnowledgeNodeId.set(kNodeId, stepId);

      steps.push({
        id: stepId,
        order,
        laneId: "conversation",
        groupId: kNodeId,
        title: promptText ? truncateText(promptText, 64) : `${tx("User Turn")} T${currentTurn + 1}`,
        preview: promptText.length > 64 ? truncateText(promptText, 130) : undefined,
        badge: `T${currentTurn + 1}`,
        badgeTone: "source",
        tone: "source",
        milestone: true,
        tags: entry.attachments.length > 0 ? [`${entry.attachments.length} ${tx("files")}`] : undefined,
      });

      detailByStepId.set(stepId, {
        kind: "prompt",
        turn: currentTurn,
        text: promptText,
        attachments: entry.attachments,
        knowledgeNodeId: kNodeId,
      });
      return;
    }

    const turnKey = Math.max(0, currentTurn);
    const groupId = turnNodeId(turnKey);
    const g = ensureGroup(turnKey);

    if (entry.type === "tool") {
      const knowledge = trace.byToolId.get(entry.id);
      const status = mapToolStatus(entry.status);
      const durMs =
        entry.startedMs != null && entry.endedMs != null && entry.endedMs >= entry.startedMs
          ? entry.endedMs - entry.startedMs
          : null;

      if (knowledge && knowledge.domain === "memory") {
        order += 1;
        memoryStepCount += 1;
        g.memCount += 1;
        const stepId = `step:tool:${entry.id}:${index}`;
        const memRefs = knowledge.nodeIds
          .map((id) => memoryById.get(id))
          .filter((m): m is MemoryTraceRef => Boolean(m));
        for (const id of knowledge.nodeIds) {
          if (!stepIdByKnowledgeNodeId.has(id)) stepIdByKnowledgeNodeId.set(id, stepId);
        }

        const primaryTier = knowledge.tiers[0];
        const badge = knowledge.autoRecall
          ? tx("Auto")
          : knowledge.mode === "write"
            ? tx("Save")
            : primaryTier
              ? primaryTier.toUpperCase()
              : tx("Memory");
        const badgeTone: ExecutionTraceLaneTone = primaryTier === "l3" ? "warning" : "info";
        const title =
          knowledge.labels.length > 0
            ? `${knowledge.labels.slice(0, 2).join(", ")}${knowledge.labels.length > 2 ? ` +${knowledge.labels.length - 2}` : ""}`
            : knowledge.op;
        const subParts: string[] = [knowledge.op];
        if (knowledge.count > 0) subParts.push(`${knowledge.count} ${tx("hits")}`);
        if (knowledge.intent) subParts.push(knowledge.intent);

        const tags: string[] = [];
        for (const tier of knowledge.tiers.slice(0, 2)) tags.push(tier.toUpperCase());
        if (knowledge.autoRecall) tags.push("auto-recall");
        else if (knowledge.mode === "write") tags.push("write");

        steps.push({
          id: stepId,
          order,
          laneId: "memory",
          groupId,
          title,
          subtitle: subParts.join(" · "),
          preview: memRefs[0]?.preview || undefined,
          badge,
          badgeTone,
          tone: "info",
          status,
          startedMs: entry.startedMs ?? null,
          endedMs: entry.endedMs ?? null,
          durationMs: durMs,
          tags,
          milestone: true,
        });

        detailByStepId.set(stepId, {
          kind: "memory",
          turn: turnKey,
          toolId: entry.id,
          summary: knowledge,
          memories: memRefs,
          outputPreview: truncateText(entry.output || "", 600),
          fullOutput: entry.output || "",
          knowledgeNodeId: knowledge.primaryNodeId,
        });
        return;
      }

      if (knowledge && knowledge.domain === "wiki") {
        order += 1;
        wikiStepCount += 1;
        g.wikiCount += 1;
        const stepId = `step:tool:${entry.id}:${index}`;
        const wikiRefs = knowledge.nodeIds
          .map((id) => wikiById.get(id))
          .filter((w): w is WikiTraceRef => Boolean(w));
        for (const id of knowledge.nodeIds) {
          if (!stepIdByKnowledgeNodeId.has(id)) stepIdByKnowledgeNodeId.set(id, stepId);
        }

        const badge = knowledge.autoRecall
          ? tx("Auto")
          : knowledge.mode === "write"
            ? tx("Write")
            : tx("Wiki");
        const title =
          knowledge.labels.length > 0
            ? `${knowledge.labels.slice(0, 2).join(", ")}${knowledge.labels.length > 2 ? ` +${knowledge.labels.length - 2}` : ""}`
            : knowledge.op;
        const subParts: string[] = [knowledge.op];
        if (knowledge.count > 0) subParts.push(`${knowledge.count} ${tx("pages")}`);

        const wikiOpTag = knowledge.op.replace(/^wiki_/, "");
        const wikiTags = wikiOpTag === knowledge.mode ? [wikiOpTag] : [wikiOpTag, knowledge.mode];

        steps.push({
          id: stepId,
          order,
          laneId: "wiki",
          groupId,
          title,
          subtitle: subParts.join(" · "),
          preview: wikiRefs[0]?.snippet || undefined,
          badge,
          badgeTone: "success",
          tone: "success",
          status,
          startedMs: entry.startedMs ?? null,
          endedMs: entry.endedMs ?? null,
          durationMs: durMs,
          tags: wikiTags,
          milestone: true,
        });

        detailByStepId.set(stepId, {
          kind: "wiki",
          turn: turnKey,
          toolId: entry.id,
          summary: knowledge,
          wikiPages: wikiRefs,
          outputPreview: truncateText(entry.output || "", 600),
          fullOutput: entry.output || "",
          knowledgeNodeId: knowledge.primaryNodeId,
        });
        return;
      }

      // Regular non-knowledge tool call
      order += 1;
      regularToolCount += 1;
      g.toolCount += 1;
      const stepId = `step:tool:${entry.id}:${index}`;
      const display = classifyRegularToolDisplay(entry.kind, tx);
      const cleanTitle = formatToolDisplayTitle(task, entry);
      const shortLocations = entry.locations.map((loc) => stripTaskCwd(task, loc));
      const subtitle =
        shortLocations.length > 0
          ? shortLocations.slice(0, 2).join(", ") +
            (shortLocations.length > 2 ? ` +${shortLocations.length - 2}` : "")
          : entry.diffs.length > 0
            ? `${entry.diffs.length} ${tx("diffs")}`
            : undefined;
      const outputPreview = entry.output ? truncateText(entry.output, 120) : undefined;

      steps.push({
        id: stepId,
        order,
        laneId: "tools",
        groupId,
        title: cleanTitle,
        subtitle: subtitle && subtitle !== cleanTitle ? subtitle : undefined,
        preview: status === "failed" ? outputPreview : undefined,
        badge: display.badge,
        badgeTone: status === "failed" ? "danger" : display.tone,
        tone: status === "failed" ? "danger" : display.tone,
        status,
        startedMs: entry.startedMs ?? null,
        endedMs: entry.endedMs ?? null,
        durationMs: durMs,
        foldable: display.foldable,
        foldKey: display.foldKey,
        foldLabel: display.foldLabel,
        milestone: display.milestone || status === "failed",
      });

      detailByStepId.set(stepId, {
        kind: "tool",
        turn: turnKey,
        toolId: entry.id,
        toolKind: entry.kind,
        title: cleanTitle,
        command: entry.command ?? null,
        status,
        locations: shortLocations,
        diffCount: entry.diffs.length,
        outputPreview: truncateText(entry.output || "", 800),
        fullOutput: entry.output || "",
        durationMs: durMs,
        knowledgeNodeId: null,
      });
      return;
    }

    if (entry.type === "subagent") {
      order += 1;
      subagentCount += 1;
      g.toolCount += 1;
      const stepId = `step:subagent:${entry.id}:${index}`;
      const status = mapSubagentStatus(entry.status);
      const durMs =
        entry.startedMs != null && entry.endedMs != null && entry.endedMs >= entry.startedMs
          ? entry.endedMs - entry.startedMs
          : null;
      const title = truncateText(entry.title || entry.description || entry.id, 72);
      const subParts: string[] = [];
      if (entry.tools > 0) subParts.push(`${entry.tools} ${tx("tools")}`);
      if (entry.activity) subParts.push(truncateText(entry.activity, 48));

      steps.push({
        id: stepId,
        order,
        laneId: "tools",
        groupId,
        title,
        subtitle: subParts.join(" · ") || undefined,
        preview: entry.error
          ? truncateText(entry.error, 120)
          : entry.reply
            ? truncateText(entry.reply, 120)
            : undefined,
        badge: tx("Subagent"),
        badgeTone: status === "failed" ? "danger" : "warning",
        tone: status === "failed" ? "danger" : "warning",
        status,
        startedMs: entry.startedMs ?? null,
        endedMs: entry.endedMs ?? null,
        durationMs: durMs,
        milestone: true,
      });

      detailByStepId.set(stepId, {
        kind: "subagent",
        turn: turnKey,
        subagentId: entry.id,
        title,
        status,
        toolCount: entry.tools,
        prompt: entry.prompt,
        reply: entry.reply,
        error: entry.error,
        durationMs: durMs,
        knowledgeNodeId: null,
      });
      return;
    }

    if (entry.type === "agent" && entry.text.trim()) {
      const text = entry.text.trim();
      const prevStep = steps[steps.length - 1];
      const prevDetail = prevStep ? detailByStepId.get(prevStep.id) : null;
      const kNodeId = outcomeNodeId(turnKey);

      // Merge adjacent agent reply chunks within the same turn when no tool ran in between.
      if (prevStep && prevDetail?.kind === "reply" && prevDetail.turn === turnKey) {
        const merged = `${prevDetail.text}\n${text}`;
        prevDetail.text = merged;
        prevStep.title = truncateText(merged, 64);
        prevStep.preview = merged.length > 64 ? truncateText(merged, 130) : undefined;
        stepIdByKnowledgeNodeId.set(kNodeId, prevStep.id);
        return;
      }

      order += 1;
      conversationStepCount += 1;
      const stepId = `step:reply:${turnKey}:${index}`;
      stepIdByKnowledgeNodeId.set(kNodeId, stepId);

      steps.push({
        id: stepId,
        order,
        laneId: "conversation",
        groupId,
        title: truncateText(text, 64),
        preview: text.length > 64 ? truncateText(text, 130) : undefined,
        badge: tx("Reply"),
        badgeTone: "warning",
        tone: "warning",
        milestone: true,
      });

      detailByStepId.set(stepId, {
        kind: "reply",
        turn: turnKey,
        text,
        knowledgeNodeId: kNodeId,
      });
    }
  });

  const groups: ExecutionTraceGroup[] = [...groupsByTurn.values()]
    .sort((a, b) => a.turn - b.turn)
    .map((g) => {
      const metaParts: string[] = [];
      if (g.memCount > 0) metaParts.push(`${g.memCount} ${tx("Memory")}`);
      if (g.wikiCount > 0) metaParts.push(`${g.wikiCount} ${tx("Wiki")}`);
      if (g.toolCount > 0) metaParts.push(`${g.toolCount} ${tx("Tools")}`);
      return {
        id: turnNodeId(g.turn),
        label: `T${g.turn + 1}`,
        title: g.prompt ? truncateText(g.prompt, 72) : undefined,
        meta: metaParts.join(" · ") || undefined,
        durationMs: g.durationMs,
      };
    });

  const lanes: ExecutionTraceLane[] = [
    {
      id: "conversation",
      label: tx("Turn & Reply"),
      subtitle: tx("Prompt · Outcome"),
      tone: "source",
      count: conversationStepCount,
    },
    {
      id: "memory",
      label: tx("Shared Memory"),
      subtitle: tx("L1 · L2 · L3 DuckDB"),
      tone: "info",
      count: memoryStepCount,
    },
    {
      id: "wiki",
      label: tx("LLM Wiki"),
      subtitle: tx("Project & Global"),
      tone: "success",
      count: wikiStepCount,
    },
    {
      id: "tools",
      label: tx("Tools & Agents"),
      subtitle: tx("Read · Search · Run · Edit"),
      tone: "neutral",
      count: regularToolCount + subagentCount,
    },
  ];

  const totalToolCalls = memoryStepCount + wikiStepCount + regularToolCount + subagentCount;

  const metrics: ExecutionTraceMetric[] = [
    { label: tx("Steps"), value: steps.length, tone: "neutral" },
    { label: tx("Memory"), value: memoryStepCount, tone: "info" },
    { label: tx("Wiki"), value: wikiStepCount, tone: "success" },
    { label: tx("Tools"), value: regularToolCount + subagentCount, tone: "warning" },
  ];

  return {
    lanes,
    groups,
    steps,
    metrics,
    detailByStepId,
    stepIdByKnowledgeNodeId,
    totalToolCalls,
    regularToolCount,
    subagentCount,
    memoryStepCount,
    wikiStepCount,
  };
}
