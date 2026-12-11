/** Find in Files types (OpenIDEA `bindings.ts`: `SearchQuery`, `SearchScope`, `SearchEvent`, …). */
import type { IpcPath } from "./core.ts";

export type ProjectFileSet =
  /** "Project Files": everything not excluded. */
  | "all"
  /** "Project Production Files": not under a test root and not a test file. */
  | "production"
  /** "Project Test Files". */
  | "test";

export type SearchScope =
  | { kind: "project" }
  | { kind: "directory"; path: IpcPath }
  | { kind: "files"; paths: IpcPath[] }
  /**
   * IDEA's named scopes over the project's roots ("Project Production Files" …).
   * Walks the project like `project`.
   */
  | { kind: "fileSet"; set: ProjectFileSet }
  /** A custom scope: the project's files matching a pattern (`file:src//*.ts&&!file:*test*`). */
  | { kind: "pattern"; pattern: string };

export type SearchContext =
  | "any"
  | "inComments"
  | "inStringLiterals"
  | "exceptComments"
  | "exceptStringLiterals"
  | "exceptCommentsAndStringLiterals";

export type SearchQuery = {
  pattern: string;
  isRegex: boolean;
  caseSensitive: boolean;
  wholeWord: boolean;
  /**
   * File masks, e.g. `*.kt`, `src/**\/*.ts`; an entry may also be a
   * comma-separated list where `!mask` excludes. Empty = all files.
   */
  include: string[];
  exclude: string[];
  scope: SearchScope;
  /** Stop after this many matches overall (0 = 10 000). */
  maxMatches: number;
  /** Where in the code a match may lie (IDEA's search context filter). */
  context?: SearchContext;
  includeExcluded?: boolean;
  skipLargeFiles?: boolean;
};

export type LineMatch = {
  /** 0-based line. */
  line: number;
  /** Line text, truncated around the match for very long lines. */
  text: string;
  /** UTF-16 column ranges within `text`. */
  ranges: [number, number][];
  /** Column offset of `text` in the real line (non-zero when truncated). */
  textOffset: number;
};

/** All matches in one file; streamed to the UI as they are found. */
export type FileMatches = {
  path: IpcPath;
  relPath: string;
  matches: LineMatch[];
};

export type SearchSummary = {
  files: number;
  matches: number;
  limitHit: boolean;
  cancelled: boolean;
  elapsedMs: number;
};

/** Streamed through `search_start`'s `onEvent` channel; ends with `done`. */
export type SearchEvent = { type: "file"; file: FileMatches } | { type: "done"; summary: SearchSummary };
