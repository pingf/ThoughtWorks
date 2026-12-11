/** Database commands (OpenIDEA `src-tauri/src/commands/db.rs`, `crates/ide-db`). */
import { domain } from "../runtime/define.ts";
import type { DataSource } from "../types/db.ts";

const { fallible } = domain("db");

export const dbCommands = {
  dbSources: fallible<[], DataSource[]>("db_sources", []),
  dbSaveSources: fallible<[sources: DataSource[]], null>("db_save_sources", ["sources"]),
  /** Test Connection: connects with unsaved settings and returns the server version. */
  dbTest: fallible<[source: DataSource, password: string | null, sshSecret: string | null], string>("db_test", [
    "source",
    "password",
    "sshSecret",
  ]),
  /** Connects (fails with `permissionDenied` when the password is missing or wrong). */
  dbConnect: fallible<[id: string], null>("db_connect", ["id"]),
  dbDisconnect: fallible<[id: string], null>("db_disconnect", ["id"]),
};
