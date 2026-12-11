/**
 * Primitive IPC types shared by every domain.
 *
 * Shapes mirror OpenIDEA's tauri-specta output (`src/bindings.ts`, Apache-2.0)
 * field for field, so a generated `bindings.ts` can replace these definitions.
 */

/** A path field of an IPC type: `/`-separated on every OS (`C:\a\b` → `C:/a/b`). */
export type IpcPath = string;

/** Id of a cancellable request, allocated by the UI (`nextRequestId()`); cancel with `cancel_request`. */
export type RequestId = number;

/** Id of a background task reported through `IdeEvent` `task`. */
export type TaskId = number;

/** An open document buffer. */
export type DocId = number;

/** Language identifier, e.g. `rust`, `typescript`, `kotlin`. Matches LSP `languageId`. */
export type LanguageId = string;

export type ServerId = number;
export type TerminalId = number;
export type RunId = number;
export type DebugSessionId = number;

export type ErrorKind =
  | "notFound"
  | "alreadyExists"
  | "permissionDenied"
  | "invalidInput"
  /** Document version mismatch; the UI must resync the full text. */
  | "outOfSync"
  | "cancelled"
  /** A request or operation exceeded its time limit. */
  | "timedOut"
  /** A required external tool (language server, git, debugger) is unavailable. */
  | "unavailable"
  | "io"
  | "protocol"
  | "internal";

/** Every `ErrorKind`, in declaration order (runtime checks, docs, contract tests). */
export const ERROR_KINDS: readonly ErrorKind[] = Object.freeze([
  "notFound",
  "alreadyExists",
  "permissionDenied",
  "invalidInput",
  "outOfSync",
  "cancelled",
  "timedOut",
  "unavailable",
  "io",
  "protocol",
  "internal",
]);

export type PushRefStatus = "fastForward" | "forced" | "created" | "upToDate" | "deleted";

export type PushRefResult = {
  reference: string;
  status: PushRefStatus;
  commits: number | null;
};

export type PushDivergence = {
  source: string;
  remote: string;
  target: string;
  localTip: string;
  remoteTip: string;
  remoteCommits: number;
};

export type PushReport = {
  remote: string | null;
  refs: PushRefResult[];
};

export type ErrorData =
  | { type: "tool"; tool: string; missing: boolean }
  | { type: "pushRejected"; source: string; upstream: string; divergence: PushDivergence | null; report?: PushReport | null }
  | { type: "pushPartiallyApplied"; report: PushReport }
  | { type: "amendConflict"; commit: string }
  | { type: "javaBuildProblems"; problems: string[] }
  | { type: "remoteBackendBusy" };

/**
 * The single error type that crosses the IPC boundary.
 *
 * Crates keep rich internal errors and convert at their public edge; the UI
 * switches on `kind` and shows `message`.
 */
export type IdeError = {
  kind: ErrorKind;
  message: string;
  data?: ErrorData | null;
};

/** A 0-based line / UTF-16 column position. */
export type Pos = {
  line: number;
  col: number;
};

export type Range = {
  start: Pos;
  end: Pos;
};

/** One replacement in UTF-16 offsets of the original document (CodeMirror semantics). */
export type TextChange = {
  from: number;
  to: number;
  insert: string;
};

/**
 * Ordered, non-overlapping changes, all expressed in the coordinates of the
 * original document (CodeMirror `ChangeSet` semantics).
 */
export type ChangeSet = {
  changes: TextChange[];
};

export type LineEnding = "lf" | "crLf" | "cr";

export type IndentStyle = "space" | "tab";

export type Severity = "error" | "warning" | "info" | "hint";

export type Diagnostic = {
  range: Range;
  severity: Severity;
  message: string;
  /** Producer, e.g. `rust-analyzer`, `eslint`. */
  source: string | null;
  code: string | null;
  unnecessary?: boolean;
  deprecated?: boolean;
  /**
   * Language server (or tool) that reported it, e.g. `basedpyright`; `source`
   * is what the producer calls itself. Inspection profiles key on this.
   */
  server?: string | null;
};

export type LogLevel = "debug" | "info" | "warn" | "error";

/**
 * A value for one streaming argument of a remote command (`data`: JSON text).
 * OpenIDEA's `remote_invoke` frame; the HTTP transport's WebSocket `channel`
 * frame carries `data` as a JSON value instead (see the backend adapter doc).
 */
export type ChannelFrame = {
  id: number;
  data: string;
};
