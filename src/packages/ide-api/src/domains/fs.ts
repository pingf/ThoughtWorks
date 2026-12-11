/** File-system commands (OpenIDEA `src-tauri/src/commands/fs.rs`, `ide-host/src/ops/fs.rs`). */
import { domain } from "../runtime/define.ts";
import type { FileEntry } from "../types/fs.ts";

const { fallible } = domain("fs");

export const fsCommands = {
  fsReadDir: fallible<[path: string], FileEntry[]>("fs_read_dir", ["path"]),
  /**
   * Creates an empty file; inside a project, honours the EditorConfig
   * `charset` (writes the BOM for `utf-8-bom` / UTF-16).
   */
  fsCreateFile: fallible<[path: string], null>("fs_create_file", ["path"]),
  fsCreateDir: fallible<[path: string], null>("fs_create_dir", ["path"]),
  fsRename: fallible<[from: string, to: string], null>("fs_rename", ["from", "to"]),
  /** Moving to the trash can take a while (large trees): kept off the main thread. */
  fsDelete: fallible<[path: string], null>("fs_delete", ["path"]),
  /**
   * Reads a text file without opening it as a document (previews, quick
   * definition). Prefers the unsaved buffer when the file is open.
   */
  fsReadText: fallible<[path: string], string>("fs_read_text", ["path"]),
};
