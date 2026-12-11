/**
 * The backend → UI event bus payload (OpenIDEA `ide_core::IdeEvent`,
 * `#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]`),
 * delivered as the single `ide://event` event.
 *
 * This is the subset this package's commands depend on plus the common
 * project-wide ones; names and fields match OpenIDEA exactly. Variants whose
 * payload types are not modelled here (`debug`) are omitted.
 */
import type {
  Diagnostic,
  DocId,
  IpcPath,
  LanguageId,
  RunId,
  ServerId,
  TaskId,
  TerminalId,
  TextChange,
} from "./core.ts";

export type ServerStatus = "starting" | "ready" | "busy" | "crashed" | "stopped" | "missing" | "misconfigured";
export type LspRefreshKind =
  | "inlayHints"
  | "semanticTokens"
  | "codeLens"
  | "inheritance"
  | "flutterOutline"
  | "springBeanMarkers"
  | "springAopMarkers";
export type NotifyLevel = "info" | "warning" | "error";
export type AskpassKind = "secret" | "text" | "confirm";

export type IdeEvent =
  /** Files or directories changed on disk (after debouncing, ignore rules applied). */
  | { type: "fsChanged"; created: IpcPath[]; modified: IpcPath[]; removed: IpcPath[]; ignoreRules?: IpcPath[] }
  /**
   * The backend changed a document (reload from disk, formatting, refactoring).
   * The UI applies `changes` on top of `baseVersion`, yielding `version`.
   */
  | { type: "docPatched"; doc: DocId; baseVersion: number; version: number; changes: TextChange[]; workspaceEdit?: boolean }
  /** A document's dirty flag changed (saved / modified externally). */
  | { type: "docDirty"; doc: DocId; dirty: boolean; version: number }
  /**
   * An open document's language changed (Settings › File Types, Override File
   * Type), or its UI mode (a framework's root marker appeared or went).
   */
  | { type: "docLanguage"; doc: DocId; language: LanguageId; uiMode: string | null }
  /** Full replacement of diagnostics for one file from one producer. */
  | { type: "diagnostics"; path: IpcPath; source: string; items: Diagnostic[] }
  /** Progress of a background task; `fraction` is `null` when indeterminate. */
  | {
      type: "task";
      id: TaskId;
      title: string;
      message: string | null;
      fraction: number | null;
      done: boolean;
      /** The UI may stop it with `cancel_task(id)`. */
      cancellable: boolean;
    }
  /** Project indexing state changed (dumb mode on/off). */
  | { type: "indexState"; indexing: boolean; files: number; symbols: number }
  /** Git status / branch information should be refreshed. */
  | { type: "vcsChanged"; root: IpcPath }
  | { type: "languageServer"; server: ServerId; name: string; label?: string | null; status: ServerStatus; message: string | null }
  | { type: "languageServerRemoved"; server: ServerId }
  | { type: "lspRefresh"; server: ServerId; kind: LspRefreshKind }
  | { type: "terminalExited"; terminal: TerminalId; code: number | null }
  | { type: "runExited"; run: RunId; code: number | null }
  | { type: "notify"; level: NotifyLevel; title: string; body: string | null }
  /** A setting was written; the windows it concerns re-read their effective settings. */
  | { type: "settingsChanged"; key: string }
  /** The project's source / test / resource / excluded roots changed. */
  | { type: "projectRootsChanged"; root: IpcPath }
  /** A child process (`ssh`, `git`) asks for a credential. */
  | { type: "askpass"; id: number; prompt: string; kind: AskpassKind; remember: boolean }
  /** Prompt `id` was answered (in any window) or gave up. */
  | { type: "askpassDone"; id: number }
  /**
   * Not an OpenIDEA backend event: emitted locally by a transport that lost and
   * regained its event stream (HTTP/WebSocket). Re-fetch window state on it.
   */
  | { type: "ide-api:reconnected"; attempt: number };

export type IdeEventType = IdeEvent["type"];
export type EventOf<K extends IdeEventType> = Extract<IdeEvent, { type: K }>;

/** Every `IdeEvent` type this package models (runtime list for contract tests and docs). */
export const IDE_EVENT_TYPES = [
  "fsChanged",
  "docPatched",
  "docDirty",
  "docLanguage",
  "diagnostics",
  "task",
  "indexState",
  "vcsChanged",
  "languageServer",
  "languageServerRemoved",
  "lspRefresh",
  "terminalExited",
  "runExited",
  "notify",
  "settingsChanged",
  "projectRootsChanged",
  "askpass",
  "askpassDone",
  "ide-api:reconnected",
] as const satisfies readonly IdeEventType[];

// Compile-time: the list names every variant.
type Missing = Exclude<IdeEventType, (typeof IDE_EVENT_TYPES)[number]>;
const _exhaustive: [Missing] extends [never] ? true : Missing = true;
void _exhaustive;
