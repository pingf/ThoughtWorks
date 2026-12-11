/** File-system and document types (OpenIDEA `bindings.ts`: `FileEntry`, `DocumentInfo`, `EditorConfigProps`). */
import type { DocId, IndentStyle, IpcPath, LanguageId, LineEnding } from "./core.ts";

export type EntryKind = "file" | "dir" | "symlink";

export type FileEntry = {
  name: string;
  path: IpcPath;
  kind: EntryKind;
  size: number;
  /** Milliseconds since the Unix epoch. */
  mtimeMs: number | null;
  /** Matched by .gitignore or the exclude settings. */
  ignored: boolean;
  /** Matched by the exclude settings (IDEA's "excluded": dimmed, excluded-folder icon). */
  excluded: boolean;
  hidden: boolean;
  /**
   * For symlinks: what the link points to (`None` when dangling); `None`
   * for other entries.
   */
  targetKind?: EntryKind | null;
};

export type EditorConfigProps = {
  indentStyle: IndentStyle | null;
  /** Columns per indentation level (`indent_size = tab` resolves to `tab_width`). */
  indentSize: number | null;
  tabWidth: number | null;
  endOfLine: LineEnding | null;
  /** `utf-8`, `utf-8-bom`, `utf-16le`, `utf-16be` or `latin1`. */
  charset: string | null;
  trimTrailingWhitespace: boolean | null;
  insertFinalNewline: boolean | null;
  maxLineLength: number | null;
};

/** What the UI needs to show an opened document. */
export type DocumentInfo = {
  id: DocId;
  path: IpcPath;
  text: string;
  version: number;
  language: LanguageId;
  encoding: string;
  hasBom: boolean;
  lineEnding: LineEnding;
  readOnly: boolean;
  dirty: boolean;
  canReloadEncoding: boolean;
  /**
   * Larger than `ide_vfs::LARGE_FILE_THRESHOLD`: language servers, syntax
   * structure and folding are disabled; the editor should drop heavy features.
   */
  large?: boolean;
  tooLarge?: boolean;
  /** Effective `.editorconfig` properties, when any section applies. */
  editorconfig?: EditorConfigProps | null;
  /**
   * Set for read-only virtual documents (library classes a language server
   * provides, e.g. `jdt://…`); `path` then holds the same URI.
   */
  uri?: string | null;
  /**
   * CodeMirror mode replacing the language's own one (an Angular project's
   * HTML templates).
   */
  uiMode?: string | null;
};
