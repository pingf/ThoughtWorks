/**
 * PostgreSQL psql meta-commands (`\dt`, `\d`, `\l`, `\dn`, `\du`, etc. — plus
 * convenient `/` aliases like `/dt`, `/d`, `/l` at the start of a line) for
 * PostgreSQL DB Consoles:
 * - Catalog & documentation for CodeMirror autocompletion (both command names
 *   and schema/table/view argument completion).
 * - Line-level statement extraction so meta-commands work standalone or mixed
 *   with regular SQL statements without needing a trailing semicolon.
 * - Translation to standard `pg_catalog` queries (matching `psql -E`).
 */
import type { DbCompletion, DbQueryResult, SqlStatement } from "@/platform/ipc";

export type PgCommandArgKind = "none" | "relation" | "table" | "view" | "mview" | "schema" | "database" | "function" | "role" | "extension" | "text";

export interface PgMetaCommandSpec {
  /** Canonical command name without prefix (e.g. `dt`, `d+`, `l`, `conninfo`). */
  name: string;
  /** Optional aliases without prefix (e.g. `list` for `l`, `dg` for `du`). */
  aliases?: readonly string[];
  /** Short argument placeholder shown in completion detail. */
  args?: string;
  /** Short one-line description. */
  summary: string;
  /** Detailed documentation shown in the completion info panel. */
  doc: string;
  /** What kind of database object the first argument refers to (for argument completion). */
  argKind: PgCommandArgKind;
  /** Ranking boost in completion popup. */
  boost?: number;
}

export const PG_COMMANDS: readonly PgMetaCommandSpec[] = [
  {
    name: "dt",
    args: "[pattern]",
    summary: "List tables",
    doc: "Lists user tables in the current search path (or matching `[schema.]pattern`).\n\nExamples:\n  \\dt\n  \\dt public.*\n  /dt users*",
    argKind: "table",
    boost: 95,
  },
  {
    name: "dt+",
    args: "[pattern]",
    summary: "List tables with size and description",
    doc: "Lists user tables including persistence, access method, disk size, and table comments.\n\nExamples:\n  \\dt+\n  /dt+ public.*",
    argKind: "table",
    boost: 90,
  },
  {
    name: "dtS",
    args: "[pattern]",
    summary: "List all tables including system catalogs",
    doc: "Lists tables including `pg_catalog` and `information_schema` system tables.",
    argKind: "table",
    boost: 60,
  },
  {
    name: "d",
    args: "[table|pattern]",
    summary: "Describe table, view, sequence, or list all relations",
    doc: "Without arguments, lists all tables, views, materialized views, and sequences.\nWith a table or view name, describes its columns, types, nullability, and defaults.\n\nExamples:\n  \\d\n  \\d users\n  /d public.orders",
    argKind: "relation",
    boost: 98,
  },
  {
    name: "d+",
    args: "[table|pattern]",
    summary: "Describe relation in detail (storage, stats, comments)",
    doc: "Extended version of `\\d`. Shows column storage, compression, statistics target, and comments, or relation sizes when called without a name.",
    argKind: "relation",
    boost: 92,
  },
  {
    name: "l",
    aliases: ["list"],
    args: "[pattern]",
    summary: "List databases",
    doc: "Lists all databases on the PostgreSQL server with owner, encoding, and collation.\n\nExamples:\n  \\l\n  /l",
    argKind: "database",
    boost: 88,
  },
  {
    name: "l+",
    aliases: ["list+"],
    args: "[pattern]",
    summary: "List databases with size and description",
    doc: "Lists all databases including disk size, default tablespace, and comments.",
    argKind: "database",
    boost: 82,
  },
  {
    name: "dn",
    args: "[pattern]",
    summary: "List schemas",
    doc: "Lists schemas (namespaces) in the current database.\n\nExamples:\n  \\dn\n  /dn",
    argKind: "schema",
    boost: 86,
  },
  {
    name: "dn+",
    args: "[pattern]",
    summary: "List schemas with privileges and description",
    doc: "Lists schemas including access privileges and comments.",
    argKind: "schema",
    boost: 78,
  },
  {
    name: "dnS",
    args: "[pattern]",
    summary: "List all schemas including system schemas",
    doc: "Lists all schemas including `pg_catalog` and `information_schema`.",
    argKind: "schema",
    boost: 55,
  },
  {
    name: "du",
    aliases: ["dg"],
    args: "[pattern]",
    summary: "List roles / users",
    doc: "Lists database roles and their attributes (Superuser, Create role, Create DB, Replication, Bypass RLS).",
    argKind: "role",
    boost: 84,
  },
  {
    name: "du+",
    aliases: ["dg+"],
    args: "[pattern]",
    summary: "List roles / users with descriptions",
    doc: "Lists database roles including role descriptions.",
    argKind: "role",
    boost: 75,
  },
  {
    name: "dv",
    args: "[pattern]",
    summary: "List views",
    doc: "Lists views in the current database.",
    argKind: "view",
    boost: 83,
  },
  {
    name: "dv+",
    args: "[pattern]",
    summary: "List views with size and description",
    doc: "Lists views including size and comments.",
    argKind: "view",
    boost: 74,
  },
  {
    name: "dm",
    args: "[pattern]",
    summary: "List materialized views",
    doc: "Lists materialized views in the current database.",
    argKind: "mview",
    boost: 76,
  },
  {
    name: "dm+",
    args: "[pattern]",
    summary: "List materialized views with size and description",
    doc: "Lists materialized views including persistence, disk size, and comments.",
    argKind: "mview",
    boost: 70,
  },
  {
    name: "di",
    args: "[pattern]",
    summary: "List indexes",
    doc: "Lists indexes and their associated tables.",
    argKind: "relation",
    boost: 82,
  },
  {
    name: "di+",
    args: "[pattern]",
    summary: "List indexes with size and description",
    doc: "Lists indexes including disk size, access method, and comments.",
    argKind: "relation",
    boost: 72,
  },
  {
    name: "ds",
    args: "[pattern]",
    summary: "List sequences",
    doc: "Lists sequences in the current database.",
    argKind: "relation",
    boost: 76,
  },
  {
    name: "ds+",
    args: "[pattern]",
    summary: "List sequences with size and description",
    doc: "Lists sequences including persistence, size, and comments.",
    argKind: "relation",
    boost: 68,
  },
  {
    name: "df",
    args: "[pattern]",
    summary: "List functions and procedures",
    doc: "Lists user-defined functions, procedures, aggregates, and window functions.",
    argKind: "function",
    boost: 80,
  },
  {
    name: "df+",
    args: "[pattern]",
    summary: "List functions with language, volatility, and description",
    doc: "Extended function listing including language, volatility, security, and comments.",
    argKind: "function",
    boost: 70,
  },
  {
    name: "da",
    args: "[pattern]",
    summary: "List aggregate functions",
    doc: "Lists aggregate functions.",
    argKind: "function",
    boost: 60,
  },
  {
    name: "dx",
    args: "[pattern]",
    summary: "List installed extensions",
    doc: "Lists installed PostgreSQL extensions with version, schema, and description.",
    argKind: "extension",
    boost: 81,
  },
  {
    name: "dx+",
    args: "[pattern]",
    summary: "List installed extensions and their member objects",
    doc: "Lists installed extensions and the objects belonging to each extension.",
    argKind: "extension",
    boost: 68,
  },
  {
    name: "dT",
    args: "[pattern]",
    summary: "List data types",
    doc: "Lists user-defined data types (enums, composites, domains, ranges).",
    argKind: "none",
    boost: 65,
  },
  {
    name: "dT+",
    args: "[pattern]",
    summary: "List data types with internal name, size, and elements",
    doc: "Extended data type listing including enum elements, size, and description.",
    argKind: "none",
    boost: 58,
  },
  {
    name: "dD",
    args: "[pattern]",
    summary: "List domains",
    doc: "Lists user-defined domains with base type, nullability, default, and check constraints.",
    argKind: "none",
    boost: 55,
  },
  {
    name: "dE",
    args: "[pattern]",
    summary: "List foreign tables",
    doc: "Lists foreign tables.",
    argKind: "relation",
    boost: 55,
  },
  {
    name: "dP",
    args: "[pattern]",
    summary: "List partitioned tables and indexes",
    doc: "Lists partitioned tables and partitioned indexes.",
    argKind: "table",
    boost: 58,
  },
  {
    name: "dp",
    aliases: ["z"],
    args: "[pattern]",
    summary: "List table, view, and sequence access privileges",
    doc: "Shows access privileges (ACLs) on tables, views, and sequences.",
    argKind: "relation",
    boost: 72,
  },
  {
    name: "db",
    args: "[pattern]",
    summary: "List tablespaces",
    doc: "Lists tablespaces and their owners.",
    argKind: "none",
    boost: 56,
  },
  {
    name: "db+",
    args: "[pattern]",
    summary: "List tablespaces with size and options",
    doc: "Lists tablespaces including size, options, and description.",
    argKind: "none",
    boost: 50,
  },
  {
    name: "dy",
    args: "[pattern]",
    summary: "List event triggers",
    doc: "Lists event triggers defined in the database.",
    argKind: "none",
    boost: 48,
  },
  {
    name: "dRp",
    args: "[pattern]",
    summary: "List logical replication publications",
    doc: "Lists publications for logical replication.",
    argKind: "none",
    boost: 48,
  },
  {
    name: "dRs",
    args: "[pattern]",
    summary: "List logical replication subscriptions",
    doc: "Lists subscriptions for logical replication.",
    argKind: "none",
    boost: 48,
  },
  {
    name: "des",
    args: "[pattern]",
    summary: "List foreign servers",
    doc: "Lists foreign servers defined via FDW.",
    argKind: "none",
    boost: 45,
  },
  {
    name: "dew",
    args: "[pattern]",
    summary: "List foreign-data wrappers",
    doc: "Lists foreign-data wrappers.",
    argKind: "none",
    boost: 45,
  },
  {
    name: "sf",
    args: "function_name",
    summary: "Show function definition",
    doc: "Displays the complete `CREATE OR REPLACE FUNCTION` definition for a function.\n\nExample:\n  \\sf my_func",
    argKind: "function",
    boost: 66,
  },
  {
    name: "sv",
    args: "view_name",
    summary: "Show view definition",
    doc: "Displays the `SELECT` query definition of a view.\n\nExample:\n  \\sv active_users",
    argKind: "view",
    boost: 66,
  },
  {
    name: "conninfo",
    summary: "Show current connection information",
    doc: "Displays current database, user, server address, port, and PostgreSQL version.",
    argKind: "none",
    boost: 85,
  },
  {
    name: "c",
    aliases: ["connect"],
    args: "[schema|database]",
    summary: "Switch active console schema / show connection",
    doc: "Switches the active schema (`search_path`) of this console, or shows current connection info when called without arguments.\n\nExamples:\n  \\c public\n  /c my_schema",
    argKind: "schema",
    boost: 80,
  },
  {
    name: "timing",
    args: "[on|off]",
    summary: "Display query timing info",
    doc: "ThoughtWorks DB Console automatically measures and displays execution time for every statement.",
    argKind: "none",
    boost: 55,
  },
  {
    name: "x",
    args: "[on|off|auto]",
    summary: "Expanded display info",
    doc: "Toggle expanded display note (use Transpose in the Results grid toolbar for vertical column view).",
    argKind: "none",
    boost: 52,
  },
  {
    name: "echo",
    args: "text",
    summary: "Print text to Output",
    doc: "Writes the given text to the DB Console Output tab.",
    argKind: "text",
    boost: 50,
  },
  {
    name: "?",
    aliases: ["help", "h"],
    summary: "List supported PostgreSQL meta-commands",
    doc: "Displays a table of all supported PostgreSQL meta-commands (`\\` or `/` prefix).",
    argKind: "none",
    boost: 78,
  },
];

const COMMAND_BY_NAME = new Map<string, PgMetaCommandSpec>();
for (const spec of PG_COMMANDS) {
  COMMAND_BY_NAME.set(spec.name, spec);
  if (spec.aliases) {
    for (const alias of spec.aliases) {
      COMMAND_BY_NAME.set(alias, spec);
    }
  }
}

export interface ParsedPgMetaCommand {
  /** Prefix typed by the user (`\` or `/`). */
  prefix: "\\" | "/";
  /** Raw command token without prefix (e.g. `dt`, `dt+`, `d`, `l`, `?`). */
  rawName: string;
  /** Resolved spec if recognized. */
  spec: PgMetaCommandSpec | null;
  /** Trimmed argument string after the command token. */
  arg: string;
}

/** Matches a line that starts with a PostgreSQL meta-command (`\dt`, `/dt`, `\d+ users`, `\?`). */
const PG_LINE_RE = /^[ \t]*([\\/])([A-Za-z?][A-Za-z0-9_?]*\+?)(?:[ \t]+(.*?))?[ \t]*;?[ \t]*$/;

/** Whether `line` is a PostgreSQL meta-command line (ignores `/*` SQL comments and `//` comments). */
export function isPgMetaCommandLine(line: string): boolean {
  return PG_LINE_RE.test(line);
}

/** Parses a single-line PostgreSQL meta-command, or returns `null` if it's regular SQL. */
export function parsePgMetaCommand(text: string): ParsedPgMetaCommand | null {
  const trimmed = text.trim();
  if (!trimmed || trimmed.includes("\n")) return null;
  const m = PG_LINE_RE.exec(trimmed);
  if (!m) return null;
  const prefix = m[1] as "\\" | "/";
  const rawName = m[2]!;
  const arg = (m[3] ?? "").trim();
  const spec = COMMAND_BY_NAME.get(rawName) ?? COMMAND_BY_NAME.get(rawName.toLowerCase()) ?? null;
  return { prefix, rawName, spec, arg };
}

/**
 * Replaces PostgreSQL meta-command lines with spaces (same length, preserving newlines
 * and UTF-16 offsets) so SQL statement splitting and SQL inspections ignore them.
 */
export function maskPgMetaCommandLines(text: string): string {
  const lines = text.split("\n");
  let changed = false;
  const masked = lines.map((line) => {
    const clean = line.endsWith("\r") ? line.slice(0, -1) : line;
    if (!isPgMetaCommandLine(clean)) return line;
    changed = true;
    const spaces = " ".repeat(clean.length);
    return line.endsWith("\r") ? `${spaces}\r` : spaces;
  });
  return changed ? masked.join("\n") : text;
}

/**
 * Splits a PostgreSQL console's selection (or caret position) into statements,
 * recognizing line-delimited PG meta-commands (`\dt`, `/dt`, `\d users`, ...)
 * alongside regular semicolon-delimited SQL statements.
 */
export async function extractPgConsoleStatements(
  text: string,
  from: number,
  to: number,
  splitSql: (maskedText: string, rangeFrom: number, rangeTo: number) => Promise<SqlStatement[]>,
): Promise<SqlStatement[]> {
  // Single caret position: if on a meta-command line, run just that line.
  if (from === to) {
    const lineStart = text.lastIndexOf("\n", Math.max(0, from - 1)) + 1;
    const nextNl = text.indexOf("\n", from);
    const lineEnd = nextNl === -1 ? text.length : nextNl;
    const rawLine = text.slice(lineStart, lineEnd);
    const cleanLine = rawLine.endsWith("\r") ? rawLine.slice(0, -1) : rawLine;
    if (isPgMetaCommandLine(cleanLine)) {
      const lead = cleanLine.length - cleanLine.trimStart().length;
      const trimmed = cleanLine.trim();
      return [{ from: lineStart + lead, to: lineStart + lead + trimmed.length, text: trimmed }];
    }
    const masked = maskPgMetaCommandLines(text);
    return splitSql(masked, from, to);
  }

  // Range / whole script: collect meta-command lines and SQL gaps between them in order.
  const out: SqlStatement[] = [];
  const masked = maskPgMetaCommandLines(text);
  let sqlChunkStart = from;
  let cursor = text.lastIndexOf("\n", Math.max(0, from - 1)) + 1;

  while (cursor < to) {
    const nextNl = text.indexOf("\n", cursor);
    const lineEnd = nextNl === -1 ? text.length : nextNl;
    const rawLine = text.slice(cursor, lineEnd);
    const cleanLine = rawLine.endsWith("\r") ? rawLine.slice(0, -1) : rawLine;
    const lineFrom = Math.max(cursor, from);
    const lineTo = Math.min(cursor + cleanLine.length, to);
    const slice = text.slice(lineFrom, lineTo);

    if (isPgMetaCommandLine(slice)) {
      if (sqlChunkStart < lineFrom) {
        // oxlint-disable-next-line no-await-in-loop -- statements before each meta-command must preserve source order
        const sqlStmts = await splitSql(masked, sqlChunkStart, lineFrom);
        out.push(...sqlStmts);
      }
      const lead = slice.length - slice.trimStart().length;
      const trimmed = slice.trim();
      out.push({ from: lineFrom + lead, to: lineFrom + lead + trimmed.length, text: trimmed });
      sqlChunkStart = nextNl === -1 ? to : Math.min(to, nextNl + 1);
    }

    if (nextNl === -1) break;
    cursor = nextNl + 1;
  }

  if (sqlChunkStart < to) {
    const sqlStmts = await splitSql(masked, sqlChunkStart, to);
    out.push(...sqlStmts);
  }
  return out;
}

// ---------------------------------------------------------------------------
// SQL translation (pg_catalog queries matching psql -E)
// ---------------------------------------------------------------------------

function sqlLit(value: string): string {
  return `'${value.replace(/'/g, "''")}'`;
}

/** Converts a psql glob pattern (`*`, `?`) to a PostgreSQL `LIKE` pattern. */
function globToLike(pattern: string): string {
  const unquoted = pattern.replace(/^"|"$/g, "");
  return unquoted.replace(/\\/g, "\\\\").replace(/%/g, "\\%").replace(/_/g, "\\_").replace(/\*/g, "%").replace(/\?/g, "_");
}

function splitSchemaPattern(pattern: string): { schemaPattern: string | null; namePattern: string } {
  const trimmed = pattern.trim();
  const dot = trimmed.indexOf(".");
  if (dot < 0) return { schemaPattern: null, namePattern: trimmed };
  return {
    schemaPattern: trimmed.slice(0, dot).trim() || null,
    namePattern: trimmed.slice(dot + 1).trim(),
  };
}

function patternFilter(col: string, pattern: string): string {
  const like = globToLike(pattern);
  if (like.includes("%") || like.includes("_")) {
    return `${col} LIKE ${sqlLit(like)} ESCAPE '\\'`;
  }
  return `${col} = ${sqlLit(pattern.replace(/^"|"$/g, ""))}`;
}

function listRelationsSql(relkinds: readonly string[], arg: string, verbose: boolean, includeSystem: boolean): string {
  const kinds = relkinds.map((k) => `'${k}'`).join(", ");
  const where: string[] = [`c.relkind IN (${kinds})`];
  if (!includeSystem) {
    where.push(`n.nspname <> 'pg_catalog'`, `n.nspname <> 'information_schema'`, `n.nspname !~ '^pg_toast'`);
  }
  if (arg) {
    const { schemaPattern, namePattern } = splitSchemaPattern(arg);
    if (schemaPattern) where.push(patternFilter("n.nspname", schemaPattern));
    else if (!includeSystem) where.push(`pg_catalog.pg_table_is_visible(c.oid)`);
    if (namePattern) where.push(patternFilter("c.relname", namePattern));
  } else if (!includeSystem) {
    where.push(`pg_catalog.pg_table_is_visible(c.oid)`);
  }

  const extraCols = verbose
    ? `,
  CASE c.relpersistence WHEN 'p' THEN 'permanent' WHEN 't' THEN 'temporary' WHEN 'u' THEN 'unlogged' END AS "Persistence",
  pg_catalog.pg_size_pretty(pg_catalog.pg_table_size(c.oid)) AS "Size",
  pg_catalog.obj_description(c.oid, 'pg_class') AS "Description"`
    : "";

  return `SELECT
  n.nspname AS "Schema",
  c.relname AS "Name",
  CASE c.relkind
    WHEN 'r' THEN 'table'
    WHEN 'p' THEN 'partitioned table'
    WHEN 'v' THEN 'view'
    WHEN 'm' THEN 'materialized view'
    WHEN 'i' THEN 'index'
    WHEN 'I' THEN 'partitioned index'
    WHEN 'S' THEN 'sequence'
    WHEN 'f' THEN 'foreign table'
    ELSE c.relkind::text
  END AS "Type",
  pg_catalog.pg_get_userbyid(c.relowner) AS "Owner"${extraCols}
FROM pg_catalog.pg_class c
LEFT JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
WHERE ${where.join("\n  AND ")}
ORDER BY 1, 2`;
}

function describeRelationSql(arg: string, verbose: boolean): string {
  const { schemaPattern, namePattern } = splitSchemaPattern(arg);
  const where: string[] = [`a.attnum > 0`, `NOT a.attisdropped`, patternFilter("c.relname", namePattern)];
  if (schemaPattern) {
    where.push(patternFilter("n.nspname", schemaPattern));
  } else {
    where.push(`pg_catalog.pg_table_is_visible(c.oid)`);
  }
  const extraCols = verbose
    ? `,
  CASE a.attstorage WHEN 'p' THEN 'plain' WHEN 'e' THEN 'external' WHEN 'm' THEN 'main' WHEN 'x' THEN 'extended' END AS "Storage",
  pg_catalog.col_description(c.oid, a.attnum) AS "Description"`
    : "";
  return `SELECT
  n.nspname AS "Schema",
  c.relname AS "Relation",
  a.attname AS "Column",
  pg_catalog.format_type(a.atttypid, a.atttypmod) AS "Type",
  CASE WHEN a.attnotnull THEN 'not null' ELSE '' END AS "Nullable",
  COALESCE(pg_catalog.pg_get_expr(d.adbin, d.adrelid), '') AS "Default"${extraCols}
FROM pg_catalog.pg_class c
JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
JOIN pg_catalog.pg_attribute a ON a.attrelid = c.oid
LEFT JOIN pg_catalog.pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
WHERE ${where.join("\n  AND ")}
ORDER BY n.nspname, c.relname, a.attnum`;
}

function listIndexesSql(arg: string, verbose: boolean, includeSystem: boolean): string {
  const where: string[] = [`c.relkind IN ('i', 'I')`];
  if (!includeSystem) {
    where.push(`n.nspname <> 'pg_catalog'`, `n.nspname <> 'information_schema'`, `n.nspname !~ '^pg_toast'`);
  }
  if (arg) {
    const { schemaPattern, namePattern } = splitSchemaPattern(arg);
    if (schemaPattern) where.push(patternFilter("n.nspname", schemaPattern));
    else if (!includeSystem) where.push(`pg_catalog.pg_table_is_visible(c.oid)`);
    if (namePattern) where.push(patternFilter("c.relname", namePattern));
  } else if (!includeSystem) {
    where.push(`pg_catalog.pg_table_is_visible(c.oid)`);
  }
  const extraCols = verbose
    ? `,
  pg_catalog.pg_size_pretty(pg_catalog.pg_table_size(c.oid)) AS "Size",
  pg_catalog.obj_description(c.oid, 'pg_class') AS "Description"`
    : "";
  return `SELECT
  n.nspname AS "Schema",
  c.relname AS "Name",
  CASE c.relkind WHEN 'i' THEN 'index' WHEN 'I' THEN 'partitioned index' END AS "Type",
  pg_catalog.pg_get_userbyid(c.relowner) AS "Owner",
  c2.relname AS "Table"${extraCols}
FROM pg_catalog.pg_class c
LEFT JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
LEFT JOIN pg_catalog.pg_index i ON i.indexrelid = c.oid
LEFT JOIN pg_catalog.pg_class c2 ON i.indrelid = c2.oid
WHERE ${where.join("\n  AND ")}
ORDER BY 1, 2`;
}

function listDatabasesSql(arg: string, verbose: boolean): string {
  const where = arg ? `\nWHERE ${patternFilter("d.datname", arg)}` : "";
  const extraCols = verbose
    ? `,
  CASE WHEN pg_catalog.has_database_privilege(d.datname, 'CONNECT')
       THEN pg_catalog.pg_size_pretty(pg_catalog.pg_database_size(d.datname))
       ELSE 'No Access' END AS "Size",
  t.spcname AS "Tablespace",
  pg_catalog.shobj_description(d.oid, 'pg_database') AS "Description"`
    : "";
  return `SELECT
  d.datname AS "Name",
  pg_catalog.pg_get_userbyid(d.datdba) AS "Owner",
  pg_catalog.pg_encoding_to_char(d.encoding) AS "Encoding",
  d.datcollate AS "Collate",
  d.datctype AS "Ctype"${extraCols}
FROM pg_catalog.pg_database d
JOIN pg_catalog.pg_tablespace t ON d.dattablespace = t.oid${where}
ORDER BY 1`;
}

function listSchemasSql(arg: string, verbose: boolean, includeSystem: boolean): string {
  const where: string[] = [];
  if (!includeSystem) {
    where.push(`n.nspname !~ '^pg_'`, `n.nspname <> 'information_schema'`);
  }
  if (arg) where.push(patternFilter("n.nspname", arg));
  const extraCols = verbose
    ? `,
  pg_catalog.array_to_string(n.nspacl, E'\\n') AS "Access privileges",
  pg_catalog.obj_description(n.oid, 'pg_namespace') AS "Description"`
    : "";
  return `SELECT
  n.nspname AS "Name",
  pg_catalog.pg_get_userbyid(n.nspowner) AS "Owner"${extraCols}
FROM pg_catalog.pg_namespace n${where.length ? `\nWHERE ${where.join("\n  AND ")}` : ""}
ORDER BY 1`;
}

function listRolesSql(arg: string, verbose: boolean): string {
  const where = arg ? `\nWHERE ${patternFilter("r.rolname", arg)}` : "";
  const extraCols = verbose
    ? `,
  pg_catalog.shobj_description(r.oid, 'pg_authid') AS "Description"`
    : "";
  return `SELECT
  r.rolname AS "Role name",
  concat_ws(', ',
    CASE WHEN r.rolsuper THEN 'Superuser' END,
    CASE WHEN r.rolcreaterole THEN 'Create role' END,
    CASE WHEN r.rolcreatedb THEN 'Create DB' END,
    CASE WHEN NOT r.rolcanlogin THEN 'Cannot login' END,
    CASE WHEN r.rolreplication THEN 'Replication' END,
    CASE WHEN r.rolbypassrls THEN 'Bypass RLS' END
  ) AS "Attributes"${extraCols}
FROM pg_catalog.pg_roles r${where}
ORDER BY 1`;
}

function listFunctionsSql(arg: string, verbose: boolean, includeSystem: boolean, aggregatesOnly = false): string {
  const where: string[] = [];
  if (!includeSystem) {
    where.push(`n.nspname <> 'pg_catalog'`, `n.nspname <> 'information_schema'`);
  }
  if (aggregatesOnly) where.push(`p.prokind = 'a'`);
  if (arg) {
    const { schemaPattern, namePattern } = splitSchemaPattern(arg);
    if (schemaPattern) where.push(patternFilter("n.nspname", schemaPattern));
    else if (!includeSystem) where.push(`pg_catalog.pg_function_is_visible(p.oid)`);
    if (namePattern) where.push(patternFilter("p.proname", namePattern));
  } else if (!includeSystem) {
    where.push(`pg_catalog.pg_function_is_visible(p.oid)`);
  }
  const extraCols = verbose
    ? `,
  l.lanname AS "Language",
  CASE p.provolatile WHEN 'i' THEN 'immutable' WHEN 's' THEN 'stable' WHEN 'v' THEN 'volatile' END AS "Volatility",
  pg_catalog.obj_description(p.oid, 'pg_proc') AS "Description"`
    : "";
  return `SELECT
  n.nspname AS "Schema",
  p.proname AS "Name",
  pg_catalog.pg_get_function_result(p.oid) AS "Result data type",
  pg_catalog.pg_get_function_arguments(p.oid) AS "Argument data types",
  CASE p.prokind WHEN 'a' THEN 'agg' WHEN 'w' THEN 'window' WHEN 'p' THEN 'proc' ELSE 'func' END AS "Type"${extraCols}
FROM pg_catalog.pg_proc p
LEFT JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace
LEFT JOIN pg_catalog.pg_language l ON l.oid = p.prolang${where.length ? `\nWHERE ${where.join("\n  AND ")}` : ""}
ORDER BY 1, 2, 4`;
}

function listExtensionsSql(arg: string, verbose: boolean): string {
  const where = arg ? `\nWHERE ${patternFilter("e.extname", arg)}` : "";
  if (verbose) {
    return `SELECT
  e.extname AS "Extension",
  e.extversion AS "Version",
  n.nspname AS "Schema",
  pg_catalog.pg_describe_object(d.classid, d.objid, 0) AS "Object description"
FROM pg_catalog.pg_extension e
LEFT JOIN pg_catalog.pg_namespace n ON n.oid = e.extnamespace
LEFT JOIN pg_catalog.pg_depend d ON d.refclassid = 'pg_catalog.pg_extension'::pg_catalog.regclass AND d.refobjid = e.oid AND d.deptype = 'e'${where}
ORDER BY 1, 4`;
  }
  return `SELECT
  e.extname AS "Name",
  e.extversion AS "Version",
  n.nspname AS "Schema",
  c.description AS "Description"
FROM pg_catalog.pg_extension e
LEFT JOIN pg_catalog.pg_namespace n ON n.oid = e.extnamespace
LEFT JOIN pg_catalog.pg_description c ON c.objoid = e.oid AND c.classoid = 'pg_catalog.pg_extension'::pg_catalog.regclass${where}
ORDER BY 1`;
}

function listTypesSql(arg: string, verbose: boolean, includeSystem: boolean): string {
  const where: string[] = [
    `(t.typrelid = 0 OR (SELECT c.relkind = 'c' FROM pg_catalog.pg_class c WHERE c.oid = t.typrelid))`,
    `NOT EXISTS (SELECT 1 FROM pg_catalog.pg_type el WHERE el.oid = t.typelem AND el.typarray = t.oid)`,
  ];
  if (!includeSystem) {
    where.push(`n.nspname <> 'pg_catalog'`, `n.nspname <> 'information_schema'`, `pg_catalog.pg_type_is_visible(t.oid)`);
  }
  if (arg) {
    const { schemaPattern, namePattern } = splitSchemaPattern(arg);
    if (schemaPattern) where.push(patternFilter("n.nspname", schemaPattern));
    if (namePattern) where.push(patternFilter("t.typname", namePattern));
  }
  const extraCols = verbose
    ? `,
  t.typname AS "Internal name",
  CASE WHEN t.typlen < 0 THEN 'var' ELSE t.typlen::text END AS "Size",
  pg_catalog.array_to_string(ARRAY(SELECT e.enumlabel FROM pg_catalog.pg_enum e WHERE e.enumtypid = t.oid ORDER BY e.enumsortorder), E', ') AS "Elements"`
    : "";
  return `SELECT
  n.nspname AS "Schema",
  pg_catalog.format_type(t.oid, NULL) AS "Name"${extraCols},
  pg_catalog.obj_description(t.oid, 'pg_type') AS "Description"
FROM pg_catalog.pg_type t
LEFT JOIN pg_catalog.pg_namespace n ON n.oid = t.typnamespace
WHERE ${where.join("\n  AND ")}
ORDER BY 1, 2`;
}

function listPrivilegesSql(arg: string): string {
  const where: string[] = [
    `c.relkind IN ('r', 'v', 'm', 'S', 'f', 'p')`,
    `n.nspname !~ '^pg_'`,
    `n.nspname <> 'information_schema'`,
  ];
  if (arg) {
    const { schemaPattern, namePattern } = splitSchemaPattern(arg);
    if (schemaPattern) where.push(patternFilter("n.nspname", schemaPattern));
    else where.push(`pg_catalog.pg_table_is_visible(c.oid)`);
    if (namePattern) where.push(patternFilter("c.relname", namePattern));
  } else {
    where.push(`pg_catalog.pg_table_is_visible(c.oid)`);
  }
  return `SELECT
  n.nspname AS "Schema",
  c.relname AS "Name",
  CASE c.relkind WHEN 'r' THEN 'table' WHEN 'v' THEN 'view' WHEN 'm' THEN 'materialized view' WHEN 'S' THEN 'sequence' WHEN 'f' THEN 'foreign table' WHEN 'p' THEN 'partitioned table' END AS "Type",
  pg_catalog.array_to_string(c.relacl, E'\\n') AS "Access privileges"
FROM pg_catalog.pg_class c
LEFT JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
WHERE ${where.join("\n  AND ")}
ORDER BY 1, 2`;
}

function helpResultSet(statement: string): DbQueryResult {
  return {
    statement,
    columns: [
      { name: "Command", typeName: "text" },
      { name: "Slash Alias", typeName: "text" },
      { name: "Arguments", typeName: "text" },
      { name: "Description", typeName: "text" },
    ],
    rows: PG_COMMANDS.map((cmd) => [`\\${cmd.name}`, `/${cmd.name}`, cmd.args ?? null, cmd.summary]),
    truncated: [],
    affected: null,
    hasMore: false,
    elapsedMs: 0,
    executionMs: 0,
  };
}

export type PgMetaCommandAction =
  | { kind: "sql"; sql: string }
  | { kind: "local"; result?: DbQueryResult; message?: string; switchSchema?: string }
  | { kind: "error"; message: string };

/** Translates a parsed PostgreSQL meta-command into a SQL query or local console action. */
export function translatePgMetaCommand(parsed: ParsedPgMetaCommand): PgMetaCommandAction {
  const { rawName, arg } = parsed;
  const verbose = rawName.endsWith("+");
  const base = verbose ? rawName.slice(0, -1) : rawName;

  switch (base) {
    case "?":
    case "help":
    case "h":
      return { kind: "local", result: helpResultSet(`${parsed.prefix}${rawName}`) };

    case "echo":
      return { kind: "local", message: arg };

    case "timing":
      return {
        kind: "local",
        message: "Query timing is enabled automatically in ThoughtWorks DB Console.",
      };

    case "x":
      return {
        kind: "local",
        message: "Use the Transpose button in the Results grid toolbar for expanded (vertical) row display.",
      };

    case "conninfo":
      return {
        kind: "sql",
        sql: `SELECT
  current_database() AS "Database",
  current_user AS "User",
  COALESCE(inet_server_addr()::text, 'local') AS "Host",
  inet_server_port() AS "Port",
  current_schema() AS "Schema",
  version() AS "Version"`,
      };

    case "c":
    case "connect":
      if (!arg) {
        return {
          kind: "sql",
          sql: `SELECT current_database() AS "Database", current_user AS "User", current_schema() AS "Schema"`,
        };
      }
      return {
        kind: "local",
        switchSchema: arg.replace(/^"|"$/g, ""),
        message: `Switched console active schema to ${arg}`,
      };

    case "d":
      if (!arg) return { kind: "sql", sql: listRelationsSql(["r", "p", "v", "m", "S", "f"], "", verbose, false) };
      if (arg.includes("*") || arg.includes("?")) {
        return { kind: "sql", sql: listRelationsSql(["r", "p", "v", "m", "S", "f"], arg, verbose, false) };
      }
      return { kind: "sql", sql: describeRelationSql(arg, verbose) };

    case "dt":
      return { kind: "sql", sql: listRelationsSql(["r", "p"], arg, verbose, false) };
    case "dtS":
      return { kind: "sql", sql: listRelationsSql(["r", "p"], arg, verbose, true) };

    case "dv":
      return { kind: "sql", sql: listRelationsSql(["v"], arg, verbose, false) };
    case "dvS":
      return { kind: "sql", sql: listRelationsSql(["v"], arg, verbose, true) };

    case "dm":
      return { kind: "sql", sql: listRelationsSql(["m"], arg, verbose, false) };
    case "dmS":
      return { kind: "sql", sql: listRelationsSql(["m"], arg, verbose, true) };

    case "ds":
      return { kind: "sql", sql: listRelationsSql(["S"], arg, verbose, false) };
    case "dsS":
      return { kind: "sql", sql: listRelationsSql(["S"], arg, verbose, true) };

    case "dE":
      return { kind: "sql", sql: listRelationsSql(["f"], arg, verbose, false) };

    case "dP":
      return { kind: "sql", sql: listRelationsSql(["p", "I"], arg, verbose, false) };

    case "di":
      return { kind: "sql", sql: listIndexesSql(arg, verbose, false) };
    case "diS":
      return { kind: "sql", sql: listIndexesSql(arg, verbose, true) };

    case "l":
    case "list":
      return { kind: "sql", sql: listDatabasesSql(arg, verbose) };

    case "dn":
      return { kind: "sql", sql: listSchemasSql(arg, verbose, false) };
    case "dnS":
      return { kind: "sql", sql: listSchemasSql(arg, verbose, true) };

    case "du":
    case "dg":
      return { kind: "sql", sql: listRolesSql(arg, verbose) };

    case "df":
      return { kind: "sql", sql: listFunctionsSql(arg, verbose, false) };
    case "dfS":
      return { kind: "sql", sql: listFunctionsSql(arg, verbose, true) };

    case "da":
      return { kind: "sql", sql: listFunctionsSql(arg, verbose, false, true) };

    case "dx":
      return { kind: "sql", sql: listExtensionsSql(arg, verbose) };

    case "dT":
      return { kind: "sql", sql: listTypesSql(arg, verbose, false) };
    case "dTS":
      return { kind: "sql", sql: listTypesSql(arg, verbose, true) };

    case "dD":
      return {
        kind: "sql",
        sql: `SELECT
  n.nspname AS "Schema",
  t.typname AS "Name",
  pg_catalog.format_type(t.typbasetype, t.typtypmod) AS "Type",
  CASE WHEN t.typnotnull THEN 'not null' ELSE '' END AS "Nullable",
  COALESCE(t.typdefault, '') AS "Default"
FROM pg_catalog.pg_type t
LEFT JOIN pg_catalog.pg_namespace n ON n.oid = t.typnamespace
WHERE t.typtype = 'd'
  AND n.nspname <> 'pg_catalog'
  AND n.nspname <> 'information_schema'${arg ? `\n  AND ${patternFilter("t.typname", arg)}` : ""}
ORDER BY 1, 2`,
      };

    case "dp":
    case "z":
      return { kind: "sql", sql: listPrivilegesSql(arg) };

    case "db": {
      const extraCols = verbose
        ? `,
  pg_catalog.pg_size_pretty(pg_catalog.pg_tablespace_size(t.oid)) AS "Size",
  t.spcoptions AS "Options",
  pg_catalog.shobj_description(t.oid, 'pg_tablespace') AS "Description"`
        : "";
      return {
        kind: "sql",
        sql: `SELECT
  t.spcname AS "Name",
  pg_catalog.pg_get_userbyid(t.spcowner) AS "Owner",
  pg_catalog.pg_tablespace_location(t.oid) AS "Location"${extraCols}
FROM pg_catalog.pg_tablespace t${arg ? `\nWHERE ${patternFilter("t.spcname", arg)}` : ""}
ORDER BY 1`,
      };
    }

    case "dy":
      return {
        kind: "sql",
        sql: `SELECT
  evtname AS "Name",
  evtevent AS "Event",
  pg_catalog.pg_get_userbyid(evtowner) AS "Owner",
  evtenabled AS "Enabled",
  evtfoid::regproc AS "Function"
FROM pg_catalog.pg_event_trigger${arg ? `\nWHERE ${patternFilter("evtname", arg)}` : ""}
ORDER BY 1`,
      };

    case "dRp":
      return {
        kind: "sql",
        sql: `SELECT
  pubname AS "Name",
  pg_catalog.pg_get_userbyid(pubowner) AS "Owner",
  puballtables AS "All tables",
  pubinsert AS "Inserts",
  pubupdate AS "Updates",
  pubdelete AS "Deletes"
FROM pg_catalog.pg_publication${arg ? `\nWHERE ${patternFilter("pubname", arg)}` : ""}
ORDER BY 1`,
      };

    case "dRs":
      return {
        kind: "sql",
        sql: `SELECT
  subname AS "Name",
  pg_catalog.pg_get_userbyid(subowner) AS "Owner",
  subenabled AS "Enabled",
  subpublications AS "Publications"
FROM pg_catalog.pg_subscription${arg ? `\nWHERE ${patternFilter("subname", arg)}` : ""}
ORDER BY 1`,
      };

    case "des":
      return {
        kind: "sql",
        sql: `SELECT
  s.srvname AS "Name",
  pg_catalog.pg_get_userbyid(s.srvowner) AS "Owner",
  f.fdwname AS "Foreign-data wrapper"
FROM pg_catalog.pg_foreign_server s
JOIN pg_catalog.pg_foreign_data_wrapper f ON f.oid = s.srvfdw${arg ? `\nWHERE ${patternFilter("s.srvname", arg)}` : ""}
ORDER BY 1`,
      };

    case "dew":
      return {
        kind: "sql",
        sql: `SELECT
  fdwname AS "Name",
  pg_catalog.pg_get_userbyid(fdwowner) AS "Owner",
  fdwhandler::regproc AS "Handler",
  fdwvalidator::regproc AS "Validator"
FROM pg_catalog.pg_foreign_data_wrapper${arg ? `\nWHERE ${patternFilter("fdwname", arg)}` : ""}
ORDER BY 1`,
      };

    case "sf":
      if (!arg) return { kind: "error", message: `\\sf requires a function name (e.g. \\sf my_function)` };
      return {
        kind: "sql",
        sql: `SELECT pg_catalog.pg_get_functiondef(p.oid) AS "Definition"
FROM pg_catalog.pg_proc p
JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace
WHERE ${patternFilter("p.proname", splitSchemaPattern(arg).namePattern)}${
          splitSchemaPattern(arg).schemaPattern
            ? `\n  AND ${patternFilter("n.nspname", splitSchemaPattern(arg).schemaPattern!)}`
            : `\n  AND pg_catalog.pg_function_is_visible(p.oid)`
        }`,
      };

    case "sv":
      if (!arg) return { kind: "error", message: `\\sv requires a view name (e.g. \\sv my_view)` };
      return {
        kind: "sql",
        sql: `SELECT pg_catalog.pg_get_viewdef(c.oid, true) AS "Definition"
FROM pg_catalog.pg_class c
JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
WHERE c.relkind IN ('v', 'm')
  AND ${patternFilter("c.relname", splitSchemaPattern(arg).namePattern)}${
          splitSchemaPattern(arg).schemaPattern
            ? `\n  AND ${patternFilter("n.nspname", splitSchemaPattern(arg).schemaPattern!)}`
            : `\n  AND pg_catalog.pg_table_is_visible(c.oid)`
        }`,
      };

    default:
      return {
        kind: "error",
        message: `Unknown PostgreSQL meta-command: ${parsed.prefix}${rawName}. Run \\? or /? to list supported commands.`,
      };
  }
}

// ---------------------------------------------------------------------------
// Autocompletion for PostgreSQL meta-commands and their arguments
// ---------------------------------------------------------------------------

export interface PgCommandCompletionOption {
  label: string;
  detail?: string;
  typeText?: string;
  kind: "command" | "table" | "view" | "schema";
  insert?: string;
  boost: number;
  doc?: string;
}

export interface PgCommandCompletionResult {
  from: number;
  options: PgCommandCompletionOption[];
  validFor: RegExp;
}

/**
 * Computes autocompletion candidates for PostgreSQL meta-commands (`\dt`, `/dt`, ...)
 * and their object arguments (`\d users`, `/dt public.orders`, `\c public`, ...).
 */
export function pgCommandCompletion(
  doc: string,
  pos: number,
  model: DbCompletion | null,
): PgCommandCompletionResult | null {
  const lineStart = doc.lastIndexOf("\n", Math.max(0, pos - 1)) + 1;
  const before = doc.slice(lineStart, pos);

  // 1. Command name completion: `\` or `/` followed by optional command letters / `+` / `?`.
  const cmdMatch = /^([ \t]*)([\\/])([A-Za-z0-9_?+]*)$/.exec(before);
  if (cmdMatch) {
    const lead = cmdMatch[1]!;
    const prefix = cmdMatch[2] as "\\" | "/";
    const typed = cmdMatch[3]!.toLowerCase();
    const from = lineStart + lead.length;

    const options: PgCommandCompletionOption[] = [];
    for (const spec of PG_COMMANDS) {
      const names = [spec.name, ...(spec.aliases ?? [])];
      const matched = names.find((n) => n.toLowerCase().startsWith(typed) || n.toLowerCase().includes(typed));
      if (!matched) continue;
      const label = `${prefix}${spec.name}`;
      const needsArgSpace = spec.argKind !== "none" && (spec.name === "sf" || spec.name === "sv" || spec.name === "c" || spec.name === "echo");
      options.push({
        label,
        detail: spec.args ? `${spec.args} — ${spec.summary}` : spec.summary,
        typeText: "psql",
        kind: "command",
        insert: needsArgSpace ? `${label} ` : label,
        boost: (spec.boost ?? 50) + (spec.name.toLowerCase().startsWith(typed) ? 20 : 0),
        doc: spec.doc,
      });
    }
    if (!options.length) return null;
    return {
      from,
      options,
      validFor: /^[\\/][A-Za-z0-9_?+]*$/,
    };
  }

  // 2. Argument completion: `\d <table|schema.table>`, `\dn <schema>`, `\c <schema>`, etc.
  const argMatch = /^[ \t]*[\\/]([A-Za-z]+\+?)[ \t]+([^\s]*)$/.exec(before);
  if (!argMatch || !model) return null;
  const cmdName = argMatch[1]!;
  const argTyped = argMatch[2]!;
  const spec = COMMAND_BY_NAME.get(cmdName) ?? COMMAND_BY_NAME.get(cmdName.toLowerCase());
  if (!spec || spec.argKind === "none" || spec.argKind === "text") return null;

  const from = pos - argTyped.length;
  const lower = argTyped.toLowerCase();
  const options: PgCommandCompletionOption[] = [];
  const schemas = [...new Set([model.defaultSchema, ...model.tables.map((t) => t.schema)].filter(Boolean))];

  if (spec.argKind === "schema") {
    for (const schema of schemas) {
      if (lower && !schema.toLowerCase().includes(lower)) continue;
      options.push({
        label: schema,
        typeText: "schema",
        kind: "schema",
        boost: schema.toLowerCase().startsWith(lower) ? 80 : 50,
      });
    }
  } else if (spec.argKind === "table" || spec.argKind === "view" || spec.argKind === "mview" || spec.argKind === "relation") {
    const dot = argTyped.indexOf(".");
    const schemaPrefix = dot >= 0 ? argTyped.slice(0, dot).toLowerCase() : null;
    const nameQuery = dot >= 0 ? argTyped.slice(dot + 1).toLowerCase() : lower;

    // Also suggest `schema.` when no dot has been typed yet.
    if (schemaPrefix === null) {
      for (const schema of schemas) {
        if (nameQuery && !schema.toLowerCase().includes(nameQuery)) continue;
        options.push({
          label: `${schema}.`,
          detail: "schema",
          typeText: "schema",
          kind: "schema",
          boost: schema === model.defaultSchema ? 65 : 55,
        });
      }
    }

    for (const t of model.tables) {
      if (spec.argKind === "table" && t.kind !== "table") continue;
      if (spec.argKind === "view" && t.kind !== "view") continue;
      if (spec.argKind === "mview" && t.kind !== "materializedView") continue;
      if (schemaPrefix !== null && t.schema.toLowerCase() !== schemaPrefix) continue;
      if (nameQuery && !t.name.toLowerCase().includes(nameQuery)) continue;

      const label = schemaPrefix !== null || t.schema !== model.defaultSchema ? `${t.schema}.${t.name}` : t.name;
      options.push({
        label,
        detail: t.schema,
        typeText: t.kind === "materializedView" ? "mview" : t.kind,
        kind: t.kind === "table" ? "table" : "view",
        boost:
          (t.schema === model.defaultSchema ? 90 : 70) + (t.name.toLowerCase().startsWith(nameQuery) ? 10 : 0),
      });
    }
  }

  if (!options.length) return null;
  return {
    from,
    options,
    validFor: /^[\p{L}\p{N}_$.*?-]*$/u,
  };
}
