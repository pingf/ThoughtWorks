/** Document commands (OpenIDEA `src-tauri/src/commands/doc.rs`, `ide-host/src/ops/doc.rs`). */
import { domain } from "../runtime/define.ts";
import type { ChangeSet, DocId } from "../types/core.ts";
import type { DocumentInfo } from "../types/fs.ts";

const { fallible } = domain("doc");

export const docCommands = {
  /**
   * Opens a document. Async: reading and decoding a large file must not block
   * the main thread (synchronous commands run on it).
   */
  docOpen: fallible<[path: string], DocumentInfo>("doc_open", ["path"]),
  docClose: fallible<[doc: DocId], null>("doc_close", ["doc"]),
  /**
   * Applies a CodeMirror change set; returns the new version. Rejects with
   * `outOfSync` when `base_version` is stale; the UI then calls `doc_snapshot`.
   */
  docEdit: fallible<[doc: DocId, baseVersion: number, changes: ChangeSet], number>("doc_edit", [
    "doc",
    "baseVersion",
    "changes",
  ]),
  docSave: fallible<[doc: DocId], null>("doc_save", ["doc"]),
  docSnapshot: fallible<[doc: DocId], DocumentInfo>("doc_snapshot", ["doc"]),
};
