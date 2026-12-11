import type { AgentEntry, ConversationVectorHit, ConversationVectorItem, ConversationVectorResult } from "@/bindings";
import { call, commands, isTauri } from "@/platform/ipc";
import { basename } from "@/platform/project";
import { rowEntries, type ConversationRow } from "./conversationRows";

export type FindMode = "exact" | "vector";

export interface VectorSearchState {
  engine: "neural" | "local";
  model: string | null;
  hits: ConversationVectorHit[];
}

const LOCAL_DIM = 256;
const WINDOW_CHARS = 240;
const WINDOW_STRIDE = 120;

function isCjk(code: number): boolean {
  return (
    (code >= 0x3040 && code <= 0x30ff) ||
    (code >= 0x3400 && code <= 0x4dbf) ||
    (code >= 0x4e00 && code <= 0x9fff) ||
    (code >= 0xac00 && code <= 0xd7af)
  );
}

function splitIdentifier(raw: string): string[] {
  const parts: string[] = [];
  let current = "";
  let prevLower = false;
  for (const ch of raw) {
    if (ch === "_") {
      if (current) parts.push(current.toLowerCase());
      current = "";
      prevLower = false;
      continue;
    }
    const isUpper = ch >= "A" && ch <= "Z";
    const isLower = ch >= "a" && ch <= "z";
    if (isUpper && prevLower && current) {
      parts.push(current.toLowerCase());
      current = "";
    }
    prevLower = isLower;
    current += ch;
  }
  if (current) parts.push(current.toLowerCase());
  return parts;
}

function fnvHash(input: string): number {
  let h = 2166136261;
  for (let i = 0; i < input.length; i++) {
    h ^= input.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  return h >>> 0;
}

function addFeature(out: Float32Array, key: string, weight: number) {
  const h = fnvHash(key);
  const idx = h % out.length;
  const sign = (h & 0x10000) === 0 ? 1 : -1;
  out[idx] = out[idx]! + sign * weight;
}

function embedLocal(text: string): { vec: Float32Array; norm: number } {
  const vec = new Float32Array(LOCAL_DIM);
  let cjkRun = "";
  let wordBuf = "";

  const flushCjk = () => {
    if (!cjkRun) return;
    for (let i = 0; i < cjkRun.length; i++) addFeature(vec, `cu:${cjkRun[i]}`, 1.0);
    for (let i = 0; i + 1 < cjkRun.length; i++) addFeature(vec, `cb:${cjkRun.slice(i, i + 2)}`, 1.6);
    for (let i = 0; i + 2 < cjkRun.length; i++) addFeature(vec, `ct:${cjkRun.slice(i, i + 3)}`, 1.2);
    cjkRun = "";
  };

  const flushWord = () => {
    if (!wordBuf) return;
    for (const sub of splitIdentifier(wordBuf)) {
      if (sub.length < 2) continue;
      addFeature(vec, `w:${sub}`, 1.8);
      for (let i = 0; i + 2 < sub.length; i++) {
        addFeature(vec, `g3:${sub.slice(i, i + 3)}`, 0.65);
      }
    }
    wordBuf = "";
  };

  for (const ch of text) {
    const code = ch.charCodeAt(0);
    if (isCjk(code)) {
      flushWord();
      cjkRun += ch;
    } else if (/[\p{L}\p{N}_]/u.test(ch)) {
      flushCjk();
      wordBuf += ch;
    } else {
      flushCjk();
      flushWord();
    }
  }
  flushCjk();
  flushWord();

  let normSq = 0;
  for (let i = 0; i < vec.length; i++) normSq += vec[i]! * vec[i]!;
  if (normSq <= 1e-12) return { vec, norm: 0 };
  const norm = Math.sqrt(normSq);
  for (let i = 0; i < vec.length; i++) vec[i] = vec[i]! / norm;
  return { vec, norm: 1 };
}

function cosine(a: Float32Array, b: Float32Array): number {
  let dot = 0;
  for (let i = 0; i < a.length; i++) dot += a[i]! * b[i]!;
  return Math.max(-1, Math.min(1, dot));
}

function extractTerms(query: string): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  let word = "";
  let cjk = "";

  const push = (t: string) => {
    if (t && !seen.has(t)) {
      seen.add(t);
      out.push(t);
    }
  };
  const flushCjk = () => {
    if (!cjk) return;
    if (cjk.length === 1) push(cjk);
    else {
      for (let i = 0; i + 1 < cjk.length; i++) push(cjk.slice(i, i + 2));
    }
    cjk = "";
  };

  for (const ch of query) {
    if (isCjk(ch.charCodeAt(0))) {
      if (word) {
        push(word.toLowerCase());
        word = "";
      }
      cjk += ch;
    } else if (/[\p{L}\p{N}_-]/u.test(ch)) {
      flushCjk();
      word += ch;
    } else {
      if (word) {
        push(word.toLowerCase());
        word = "";
      }
      flushCjk();
    }
  }
  if (word) push(word.toLowerCase());
  flushCjk();
  return out;
}

function bestWindowCosine(queryVec: Float32Array, text: string): number {
  const full = embedLocal(text);
  let best = full.norm > 0 ? cosine(queryVec, full.vec) : 0;
  if (text.length <= WINDOW_CHARS) return best;
  let windows = 0;
  for (let start = 0; start < text.length && windows < 24; start += WINDOW_STRIDE, windows++) {
    const end = Math.min(text.length, start + WINDOW_CHARS);
    const w = embedLocal(text.slice(start, end));
    if (w.norm > 0) {
      const c = cosine(queryVec, w.vec);
      if (c > best) best = c;
    }
    if (end === text.length) break;
  }
  return best;
}

/** Pure-TS local semantic vector scoring fallback (used outside Tauri / in tests). */
export function scoreConversationLocally(query: string, items: ConversationVectorItem[]): ConversationVectorResult {
  const trimmed = query.trim();
  if (!trimmed || !items.length) return { engine: "local", model: null, hits: [] };
  const q = embedLocal(trimmed);
  if (q.norm <= 0) return { engine: "local", model: null, hits: [] };

  const qLower = trimmed.toLowerCase();
  const qTerms = extractTerms(trimmed);
  const hits: ConversationVectorHit[] = [];

  for (const item of items) {
    if (!item.text.trim()) continue;
    const bestCos = Math.max(0, bestWindowCosine(q.vec, item.text));
    const lower = item.text.toLowerCase();
    const matchedTerms: string[] = [];
    for (const term of qTerms) {
      if (lower.includes(term)) matchedTerms.push(term);
    }
    const overlapRatio = qTerms.length ? matchedTerms.length / qTerms.length : 0;
    const exactSub = lower.includes(qLower);

    let score = bestCos <= 0.08 && overlapRatio <= 0 ? 0 : Math.min(0.99, Math.max(0, bestCos * 0.72 + overlapRatio * 0.28));
    if (exactSub) {
      score = Math.min(0.99, Math.max(score, 0.82));
    } else if (bestCos >= 0.26) {
      const boosted = Math.min(0.96, 0.35 + bestCos * 0.65);
      score = Math.max(score, boosted * 0.85 + overlapRatio * 0.15);
    }

    if (score >= 0.28) {
      hits.push({
        rowIndex: item.rowIndex,
        score: Math.round(score * 1000) / 1000,
        rawCosine: Math.round(bestCos * 1000) / 1000,
        matchedTerms: matchedTerms.slice(0, 4),
      });
    }
  }

  hits.sort((a, b) => (b.score ?? 0) - (a.score ?? 0) || a.rowIndex - b.rowIndex);
  return { engine: "local", model: null, hits };
}

function entrySearchText(entry: AgentEntry): string {
  switch (entry.type) {
    case "user":
      return [entry.text, ...entry.attachments.map((p) => basename(p))].filter(Boolean).join("\n");
    case "agent":
    case "thought":
    case "message":
      return entry.text;
    case "tool": {
      const paths = [
        ...entry.locations.map((p) => `${basename(p)} ${p}`),
        ...entry.diffs.map((d) => `${basename(d.path)} ${d.path}`),
      ];
      return [entry.title, entry.command ?? "", ...paths, (entry.output ?? "").slice(0, 400)]
        .filter(Boolean)
        .join("\n");
    }
    case "plan":
      return entry.items.map((it) => it.content).join("\n");
    case "subagent":
      return [entry.title ?? "", entry.description ?? "", entry.prompt ?? "", entry.reply ?? ""]
        .filter(Boolean)
        .join("\n");
    case "question":
      return [entry.title, entry.chosen ?? ""].filter(Boolean).join("\n");
    case "permission":
      return [entry.title, entry.chosen ?? ""].filter(Boolean).join("\n");
    case "error":
      return entry.message;
  }
}

/** Extracts searchable text payload for each rendered conversation row. */
export function buildConversationVectorItems(rows: readonly ConversationRow[]): ConversationVectorItem[] {
  const items: ConversationVectorItem[] = [];
  for (const row of rows) {
    const text = rowEntries(row)
      .map(entrySearchText)
      .filter((s) => s.trim().length > 0)
      .join("\n")
      .trim();
    if (!text) continue;
    items.push({ rowIndex: row.index, text: text.slice(0, 4000) });
  }
  return items;
}

/** Runs vector similarity matching across the conversation's rows (backend neural/local or pure-TS fallback). */
export async function searchConversationVectors(
  query: string,
  rows: readonly ConversationRow[],
): Promise<VectorSearchState> {
  const items = buildConversationVectorItems(rows);
  if (!query.trim() || !items.length) return { engine: "local", model: null, hits: [] };

  if (isTauri() && typeof commands.agentConversationVectorSearch === "function") {
    try {
      const res = await call(commands.agentConversationVectorSearch(query, items));
      return {
        engine: res.engine === "neural" ? "neural" : "local",
        model: res.model ?? null,
        hits: res.hits,
      };
    } catch {
      // Fall back transparently to local TS vectors if IPC is unavailable.
    }
  }
  const local = scoreConversationLocally(query, items);
  return { engine: "local", model: null, hits: local.hits };
}
