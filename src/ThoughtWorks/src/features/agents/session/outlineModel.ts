import type { AgentEntry } from "@/bindings";
import { basename } from "@/platform/project";
import { formatSentAt, userMessageText } from "../conversation";
import type { ConversationRow } from "./conversationRows";

export type OutlineFileKind = "edit" | "delete" | "move" | "read" | "search";

export interface OutlineFile {
  path: string;
  name: string;
  kind: OutlineFileKind;
}

export interface OutlineItem {
  id: string;
  kind: "user" | "agent";
  turnNumber: number;
  /** Row index matching `ConversationRow.index` (`data-row-index`) for accurate jump. */
  rowIndex: number;
  /** Initiation timestamp (ms since epoch), if known. */
  timestampMs: number | null;
  /** Concise single-line content summary. */
  summary: string;
  /** Files modified / deleted / moved during this turn. */
  editedFiles: OutlineFile[];
  /** Files read / searched / attached during this turn (excluding edited files). */
  referencedFiles: OutlineFile[];
  /** Count of search/grep tool calls during this turn. */
  searchCalls: number;
  /** Precomputed lowercased text for fast search filtering inside the outline menu. */
  searchableText: string;
}

const MAX_SUMMARY_CHARS = 78;

/** Strips Markdown syntax and collapses whitespace into a concise single-line preview. */
export function summarizeEntryText(raw: string, fallback = ""): string {
  const withoutCodeFences = raw.replace(/```[\s\S]*?```/g, (block) => {
    const first = block
      .replace(/^```[^\n]*\n?/, "")
      .replace(/```$/, "")
      .trim()
      .split("\n")[0];
    return first ? ` ${first} ` : " ";
  });
  const lines = withoutCodeFences
    .split("\n")
    .map((line) =>
      line
        .replace(/^\s*(?:#{1,6}\s+|[-*+]\s+|\d+\.\s+|>\s+)+/, "")
        .replace(/!\[([^\]]*)\]\([^)]*\)/g, "$1")
        .replace(/\[([^\]]+)\]\([^)]*\)/g, "$1")
        .replace(/[*_`~]+/g, "")
        .trim(),
    )
    .filter(Boolean);
  const joined = (lines.slice(0, 2).join(" ") || fallback).replace(/\s+/g, " ").trim();
  if (joined.length <= MAX_SUMMARY_CHARS) return joined;
  return `${joined.slice(0, MAX_SUMMARY_CHARS - 1).trimEnd()}…`;
}

function normalizePath(path: string, cwd: string): string {
  const clean = path.trim();
  if (!cwd) return clean;
  const prefix = cwd.endsWith("/") || cwd.endsWith("\\") ? cwd : `${cwd}/`;
  if (clean.startsWith(prefix)) return clean.slice(prefix.length);
  return clean;
}

function collectToolFiles(
  entry: Extract<AgentEntry, { type: "tool" }>,
  cwd: string,
  edited: Map<string, OutlineFile>,
  referenced: Map<string, OutlineFile>,
): number {
  const searches = entry.kind === "search" ? 1 : 0;
  const kind = entry.kind;
  const addEdited = (rawPath: string, fileKind: "edit" | "delete" | "move") => {
    const path = normalizePath(rawPath, cwd);
    if (!path) return;
    if (!edited.has(path)) {
      edited.set(path, { path, name: basename(path) || path, kind: fileKind });
    }
    referenced.delete(path);
  };
  const addReferenced = (rawPath: string, fileKind: "read" | "search") => {
    const path = normalizePath(rawPath, cwd);
    if (!path || edited.has(path)) return;
    if (!referenced.has(path)) {
      referenced.set(path, { path, name: basename(path) || path, kind: fileKind });
    }
  };

  for (const diff of entry.diffs) {
    if (diff.path) addEdited(diff.path, kind === "delete" ? "delete" : kind === "move" ? "move" : "edit");
  }
  if (kind === "edit" || kind === "delete" || kind === "move") {
    for (const loc of entry.locations) addEdited(loc, kind);
  } else if (kind === "read" || kind === "search") {
    for (const loc of entry.locations) addReferenced(loc, kind);
  } else if (entry.locations.length > 0) {
    for (const loc of entry.locations) addReferenced(loc, "read");
  }
  return searches;
}

/** Maps any entry index to the `ConversationRow.index` that renders it. */
function buildEntryToRowIndex(rows: readonly ConversationRow[]): Map<number, number> {
  const map = new Map<number, number>();
  for (const row of rows) {
    if (row.kind === "entry") {
      map.set(row.index, row.index);
    } else {
      for (let offset = 0; offset < row.entries.length; offset++) {
        map.set(row.index + offset, row.index);
      }
    }
  }
  return map;
}

/**
 * Builds a minimalist chronological outline of every user message and agent reply in the
 * conversation, including initiation time, content summary, and edited/read/searched files.
 */
export function buildConversationOutline(
  entries: readonly AgentEntry[] | null,
  rows: readonly ConversationRow[],
  cwd: string,
): OutlineItem[] {
  if (!entries?.length) return [];
  const rowIndexByEntry = buildEntryToRowIndex(rows);
  const items: OutlineItem[] = [];

  let turnNumber = 0;
  let lastUserSentMs: number | null = null;
  let lastUserDoneMs: number | null = null;

  // Pending agent turn state accumulated across thoughts, tools, and interim/final replies.
  let pendingStartEntry: number | null = null;
  let pendingStartMs: number | null = null;
  let pendingAgentEntry: number | null = null;
  let pendingAgentText = "";
  let pendingEdited = new Map<string, OutlineFile>();
  let pendingReferenced = new Map<string, OutlineFile>();
  let pendingSearches = 0;

  const flushAgentTurn = () => {
    if (pendingStartEntry === null) return;
    const targetEntry = pendingAgentEntry ?? pendingStartEntry;
    const rowIndex = rowIndexByEntry.get(targetEntry) ?? targetEntry;
    const timestampMs = pendingStartMs ?? lastUserSentMs ?? lastUserDoneMs;
    const editedFiles = [...pendingEdited.values()];
    const referencedFiles = [...pendingReferenced.values()];
    const fallbackSummary =
      editedFiles.length > 0
        ? `Updated ${editedFiles[0]!.name}${editedFiles.length > 1 ? ` +${editedFiles.length - 1}` : ""}`
        : referencedFiles.length > 0
          ? `Inspected ${referencedFiles[0]!.name}${referencedFiles.length > 1 ? ` +${referencedFiles.length - 1}` : ""}`
          : pendingSearches > 0
            ? `Searched ${pendingSearches}×`
            : "Agent response";
    const summary = summarizeEntryText(pendingAgentText, fallbackSummary);
    const timeStr = timestampMs != null ? formatSentAt(timestampMs) : "";
    const searchableText = [
      summary,
      timeStr,
      ...editedFiles.map((f) => `${f.name} ${f.path}`),
      ...referencedFiles.map((f) => `${f.name} ${f.path}`),
    ]
      .join(" ")
      .toLowerCase();

    items.push({
      id: `agent-${targetEntry}`,
      kind: "agent",
      turnNumber: Math.max(1, turnNumber),
      rowIndex,
      timestampMs,
      summary,
      editedFiles,
      referencedFiles,
      searchCalls: pendingSearches,
      searchableText,
    });

    pendingStartEntry = null;
    pendingStartMs = null;
    pendingAgentEntry = null;
    pendingAgentText = "";
    pendingEdited = new Map();
    pendingReferenced = new Map();
    pendingSearches = 0;
  };

  for (let i = 0; i < entries.length; i++) {
    const entry = entries[i]!;
    if (entry.type === "user" || (entry.type === "message" && entry.incoming)) {
      flushAgentTurn();
      if (entry.type === "user" && !entry.steered) turnNumber++;
      else if (turnNumber === 0) turnNumber = 1;

      const sentMs = entry.type === "user" ? (entry.sentMs ?? null) : null;
      if (entry.type === "user" && !entry.steered) {
        lastUserSentMs = sentMs;
        lastUserDoneMs = entry.doneMs ?? null;
      }

      const attachments: OutlineFile[] =
        entry.type === "user"
          ? entry.attachments.map((p) => {
              const norm = normalizePath(p, cwd);
              return { path: norm, name: basename(norm) || norm, kind: "read" as const };
            })
          : [];

      const text = entry.type === "user" ? userMessageText(entry.text) : entry.text;
      const summary = summarizeEntryText(
        text,
        attachments.length ? attachments.map((a) => a.name).join(", ") : "Message",
      );
      const timeStr = sentMs != null ? formatSentAt(sentMs) : "";
      const searchableText = [summary, timeStr, ...attachments.map((f) => `${f.name} ${f.path}`)]
        .join(" ")
        .toLowerCase();

      items.push({
        id: `user-${i}`,
        kind: "user",
        turnNumber,
        rowIndex: rowIndexByEntry.get(i) ?? i,
        timestampMs: sentMs,
        summary,
        editedFiles: [],
        referencedFiles: attachments,
        searchCalls: 0,
        searchableText,
      });
      continue;
    }

    // Agent work or reply belonging to the current turn.
    if (entry.type === "thought") {
      if (pendingStartEntry === null) pendingStartEntry = i;
      if (pendingStartMs === null && entry.startedMs != null) pendingStartMs = entry.startedMs;
    } else if (entry.type === "tool") {
      if (pendingStartEntry === null) pendingStartEntry = i;
      if (pendingStartMs === null && entry.startedMs != null) pendingStartMs = entry.startedMs;
      pendingSearches += collectToolFiles(entry, cwd, pendingEdited, pendingReferenced);
    } else if (entry.type === "subagent") {
      if (pendingStartEntry === null) pendingStartEntry = i;
      if (pendingStartMs === null && entry.startedMs != null) pendingStartMs = entry.startedMs;
    } else if (entry.type === "agent" || (entry.type === "message" && !entry.incoming)) {
      if (pendingStartEntry === null) pendingStartEntry = i;
      pendingAgentEntry = i;
      if (entry.text.trim()) pendingAgentText = entry.text;
    } else if (entry.type === "error") {
      if (pendingStartEntry === null) pendingStartEntry = i;
      if (!pendingAgentText) {
        pendingAgentEntry = i;
        pendingAgentText = entry.message;
      }
    }
  }

  flushAgentTurn();
  return items;
}

/** Simple multi-term case-insensitive search filter for the floating outline menu. */
export function filterOutlineItems(items: readonly OutlineItem[], query: string): OutlineItem[] {
  const terms = query
    .trim()
    .toLowerCase()
    .split(/\s+/)
    .filter(Boolean);
  if (!terms.length) return [...items];
  return items.filter((item) => terms.every((term) => item.searchableText.includes(term)));
}
