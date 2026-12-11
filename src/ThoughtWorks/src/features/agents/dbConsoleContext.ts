/**
 * Bridges active Database Query Consoles with the Agent composer and Markdown replies:
 * - Captures active DB console SQL, selection, cursor line, data source, schema, and related tables.
 * - Allows querying related tables (schema, foreign keys, sample rows) directly from the Agent panel.
 * - Prepends structured `<database_console_context>` to Agent prompts when enabled.
 * - Inserts Agent-generated SQL onto a new line below the active DB console's current cursor.
 */
import { create } from "zustand";
import { activeEditor, useEditorRegistry, type TextEditorHandle } from "@/editor/api";
import { call, commands, nextRequestId, type DataSource, type DbDriver } from "@/platform/ipc";
import {
  consoleSchema,
  consoleSource,
  detailsKey,
  loadDetails,
  loadTables,
  sourceById,
  tablesKey,
  useDatabase,
  withConnection,
} from "@/features/database/store";
import { activeSchema, splitTarget } from "@/features/database/model";
import { notifications } from "@/workbench/contributions";
import { tx } from "@/platform/i18n";
import type { AgentPrompt } from "@/bindings";
import { isSlashCommandPrompt } from "./composerModel";

export interface TableQuerySnapshot {
  key: string;
  sourceId: string;
  schema: string;
  table: string;
  columns: Array<{ name: string; type: string; primaryKey?: boolean }>;
  foreignKeys: Array<{ column: string; refTable: string; refColumn: string }>;
  sampleColumns: string[];
  sampleRows: string[][];
  loading?: boolean;
  error?: string | null;
}

export interface ActiveDbConsoleInfo {
  path: string | null;
  handle: TextEditorHandle | null;
  source: DataSource;
  sourceId: string;
  schema: string;
  sql: string;
  selection: string;
  cursorLine: number | null;
  referencedTables: string[];
  availableTables: string[];
}

interface DbAgentContextState {
  /** Whether database context is explicitly enabled/attached to Agent prompts (off by default). */
  enabled: boolean;
  /** Explicitly chosen data source id from the composer `+` menu, if any. */
  selectedSourceId: string | null;
  /** Tables queried/pinned by the user inside Agent for inspection and prompt context. */
  pinnedTables: Record<string, TableQuerySnapshot>;
  /** Currently expanded preview table key in the Agent DB context bar. */
  previewKey: string | null;
}

export const useDbAgentContext = create<DbAgentContextState>(() => ({
  enabled: false,
  selectedSourceId: null,
  pinnedTables: {},
  previewKey: null,
}));

export function setDbAgentContextEnabled(enabled: boolean) {
  useDbAgentContext.setState((s) => ({
    enabled,
    selectedSourceId: enabled ? s.selectedSourceId : null,
    previewKey: enabled ? s.previewKey : null,
  }));
}

export function selectDbAgentSource(sourceId: string | null) {
  if (!sourceId) {
    useDbAgentContext.setState({ enabled: false, selectedSourceId: null, previewKey: null });
    return;
  }
  useDbAgentContext.setState({ enabled: true, selectedSourceId: sourceId });
}

export function setDbAgentPreviewKey(previewKey: string | null) {
  useDbAgentContext.setState({ previewKey });
}

export function unpinDbTable(key: string) {
  useDbAgentContext.setState((s) => {
    const pinnedTables = { ...s.pinnedTables };
    delete pinnedTables[key];
    return { pinnedTables, previewKey: s.previewKey === key ? null : s.previewKey };
  });
}

const SQL_LANGUAGES = new Set([
  "sql",
  "postgresql",
  "postgres",
  "pgsql",
  "mysql",
  "mariadb",
  "sqlite",
  "tsql",
  "plsql",
  "duckdb",
  "clickhouse",
  "snowflake",
  "oracle",
  "hql",
  "bigquery",
]);

/** Whether a Markdown fenced code block language tag represents SQL. */
export function isSqlLanguage(lang: string | null | undefined): boolean {
  return !!lang && SQL_LANGUAGES.has(lang.trim().toLowerCase());
}

const SQL_TABLE_RE =
  /\b(?:from|join|into|update|table|describe|desc)\s+(?:only\s+)?(?:[`"[]?([a-zA-Z_][\w$]*)[`"\]]?\.)?[`"[]?([a-zA-Z_][\w$]*)[`"\]]?/gi;

const SQL_NOISE = new Set([
  "select",
  "where",
  "set",
  "values",
  "as",
  "on",
  "using",
  "lateral",
  "unnest",
  "dual",
]);

/** Extracts referenced table names from SQL text in appearance order. */
export function extractReferencedTables(sql: string): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  SQL_TABLE_RE.lastIndex = 0;
  let m: RegExpExecArray | null;
  while ((m = SQL_TABLE_RE.exec(sql)) !== null) {
    const table = (m[2] ?? "").trim();
    if (!table) continue;
    const lower = table.toLowerCase();
    if (SQL_NOISE.has(lower) || seen.has(lower)) continue;
    seen.add(lower);
    out.push(table);
  }
  return out;
}

function quoteIdent(name: string, driver?: DbDriver): string {
  if (driver === "mysql") {
    return `\`${name.replace(/`/g, "``")}\``;
  }
  return `"${name.replace(/"/g, '""')}"`;
}

function formatCellValue(cell: unknown): string {
  if (cell === null || cell === undefined) return "NULL";
  if (typeof cell === "string") return cell.length > 80 ? `${cell.slice(0, 77)}…` : cell;
  if (typeof cell === "number" || typeof cell === "boolean") return String(cell);
  if (typeof cell === "object") {
    const rec = cell as Record<string, unknown>;
    if ("value" in rec && rec.value !== undefined) return String(rec.value);
    if (rec.kind === "null") return "NULL";
    try {
      const s = JSON.stringify(cell);
      return s.length > 80 ? `${s.slice(0, 77)}…` : s;
    } catch {
      return String(cell);
    }
  }
  return String(cell);
}

const SQL_FILE_EXT_RE = /\.(?:sql|ddl|psql|pgsql|mysql|hql)$/i;

/** Whether `path` is a real SQL file or an explicitly bound DB console (never `.flow`, `.py`, etc.). */
function isSqlConsolePath(path: string): boolean {
  const db = useDatabase.getState();
  if (path in db.consoles) return true;
  return SQL_FILE_EXT_RE.test(path);
}

/** Finds the active (or most recently opened) DB Query Console editor and its live metadata. */
export function activeDbConsole(): ActiveDbConsoleInfo | null {
  const db = useDatabase.getState();
  const findBound = (
    handle: TextEditorHandle | null | undefined,
  ): { handle: TextEditorHandle; sourceId: string } | null => {
    if (!handle || !isSqlConsolePath(handle.ctx.path)) return null;
    const sid = consoleSource(handle.ctx.path);
    return sid ? { handle, sourceId: sid } : null;
  };

  let bound = findBound(activeEditor());
  if (!bound) {
    const editors = [...useEditorRegistry.getState().editors];
    for (let i = editors.length - 1; i >= 0; i--) {
      bound = findBound(editors[i]);
      if (bound) break;
    }
  }
  if (!bound) return null;

  const { handle, sourceId } = bound;
  const source = sourceById(splitTarget(sourceId).id) ?? sourceById(sourceId);
  if (!source) return null;

  const schema = activeSchema(consoleSchema(handle.ctx.path), db.completion[sourceId]?.defaultSchema);
  const { state } = handle.view;
  const sel = state.selection.main;
  const sql = state.doc.toString();
  const selection = sel.empty ? "" : state.sliceDoc(sel.from, sel.to);
  const cursorLine = state.doc.lineAt(sel.head).number;

  const tableEntry = db.tables[tablesKey(sourceId, schema)];
  const availableTables =
    tableEntry?.status === "ok" ? tableEntry.value.map((t) => t.name) : [];

  const referencedTables = extractReferencedTables(selection || sql);
  return {
    path: handle.ctx.path,
    handle,
    source,
    sourceId,
    schema,
    sql,
    selection,
    cursorLine,
    referencedTables,
    availableTables,
  };
}

/**
 * Resolves the database context to show in `DbConsoleContextBar` and attach to Agent prompts.
 * Prefers a matching open SQL console; falls back to an explicitly chosen data source from the `+` menu.
 */
export function activeDbContextInfo(): ActiveDbConsoleInfo | null {
  const { enabled, selectedSourceId } = useDbAgentContext.getState();
  if (!enabled) return null;

  const consoleInfo = activeDbConsole();
  if (consoleInfo && (!selectedSourceId || splitTarget(consoleInfo.sourceId).id === splitTarget(selectedSourceId).id)) {
    return consoleInfo;
  }

  const db = useDatabase.getState();
  const targetId = selectedSourceId ?? db.sources[0]?.id ?? null;
  if (!targetId) return null;
  const source = sourceById(splitTarget(targetId).id) ?? sourceById(targetId);
  if (!source) return null;

  const schema = activeSchema(undefined, db.completion[targetId]?.defaultSchema);
  const tableEntry = db.tables[tablesKey(targetId, schema)];
  const availableTables = tableEntry?.status === "ok" ? tableEntry.value.map((t) => t.name) : [];

  return {
    path: null,
    handle: null,
    source,
    sourceId: targetId,
    schema,
    sql: "",
    selection: "",
    cursorLine: null,
    referencedTables: [],
    availableTables,
  };
}

/** Queries a related table's schema, foreign keys, and top sample rows for Agent inspection & prompt context. */
export async function queryRelatedTable(
  sourceId: string,
  schema: string,
  table: string,
  driver?: DbDriver,
  limit = 5,
): Promise<TableQuerySnapshot> {
  const key = detailsKey(sourceId, schema, table);
  const existing = useDbAgentContext.getState().pinnedTables[key];
  const loadingSnap: TableQuerySnapshot = {
    key,
    sourceId,
    schema,
    table,
    columns: existing?.columns ?? [],
    foreignKeys: existing?.foreignKeys ?? [],
    sampleColumns: existing?.sampleColumns ?? [],
    sampleRows: existing?.sampleRows ?? [],
    loading: true,
    error: null,
  };
  useDbAgentContext.setState((s) => ({
    pinnedTables: { ...s.pinnedTables, [key]: loadingSnap },
    previewKey: key,
  }));

  try {
    await loadDetails(sourceId, schema, table);
    const detailsEntry = useDatabase.getState().details[key];
    const details = detailsEntry?.status === "ok" ? detailsEntry.value : null;
    const columns =
      details?.columns.map((c) => ({
        name: c.name,
        type: c.dataType,
        primaryKey: c.primaryKey,
      })) ?? [];
    const foreignKeys =
      details?.foreignKeys.map((fk) => ({
        column: fk.columns.join(", "),
        refTable: fk.refTable,
        refColumn: fk.refColumns.join(", "),
      })) ?? [];

    const qualified = schema
      ? `${quoteIdent(schema, driver)}.${quoteIdent(table, driver)}`
      : quoteIdent(table, driver);
    const queryText = `SELECT * FROM ${qualified}`;
    const outcomes = await withConnection(sourceId, () =>
      call(
        commands.dbExecute(
          nextRequestId(),
          sourceId,
          [{ from: 0, to: queryText.length, text: queryText }],
          0,
          limit,
          schema || null,
          null,
          null,
          null,
        ),
      ),
    );
    const first = outcomes[0];
    const sampleColumns = first?.result?.columns.map((c) => c.name) ?? [];
    const sampleRows =
      first?.result?.rows.slice(0, limit).map((row) => row.map((cell) => formatCellValue(cell))) ?? [];
    const snap: TableQuerySnapshot = {
      key,
      sourceId,
      schema,
      table,
      columns,
      foreignKeys,
      sampleColumns,
      sampleRows,
      loading: false,
      error: first?.error ?? null,
    };
    useDbAgentContext.setState((s) => ({
      pinnedTables: { ...s.pinnedTables, [key]: snap },
      previewKey: key,
    }));
    return snap;
  } catch (err) {
    const snap: TableQuerySnapshot = {
      ...loadingSnap,
      loading: false,
      error: err instanceof Error ? err.message : String(err),
    };
    useDbAgentContext.setState((s) => ({
      pinnedTables: { ...s.pinnedTables, [key]: snap },
      previewKey: key,
    }));
    return snap;
  }
}

/** Ensures the table list for the active DB console's schema is loaded (non-blocking). */
export function ensureActiveDbTablesLoaded(sourceId: string | undefined, schema: string | undefined) {
  if (!sourceId) return;
  const s = schema ?? "";
  const key = tablesKey(sourceId, s);
  if (!useDatabase.getState().tables[key]) {
    void loadTables(sourceId, s).catch(() => {});
  }
}

/** Formats the active DB console / selected database source, schema, and queried related tables for an Agent prompt. */
export async function buildDbConsoleContextBlock(): Promise<string | null> {
  const { enabled, pinnedTables } = useDbAgentContext.getState();
  if (!enabled) return null;
  const info = activeDbContextInfo();
  if (!info) return null;

  // Best-effort load column details for tables referenced in the current SQL.
  const toInspect = info.referencedTables.slice(0, 6);
  await Promise.all(
    toInspect.map(async (table) => {
      const k = detailsKey(info.sourceId, info.schema, table);
      if (!useDatabase.getState().details[k]) {
        await Promise.race([
          loadDetails(info.sourceId, info.schema, table).catch(() => {}),
          new Promise<void>((r) => setTimeout(r, 800)),
        ]);
      }
    }),
  );

  const dbState = useDatabase.getState();
  const lines: string[] = [
    "<database_console_context>",
    `Data Source: ${info.source.name} (id: ${info.sourceId}, driver: ${info.source.driver})`,
    ...(info.source.database ? [`Database: ${info.source.database}`] : []),
    ...(info.schema ? [`Active Schema: ${info.schema}`] : []),
    ...(info.cursorLine !== null ? [`Console Cursor Line: ${info.cursorLine}`] : []),
  ];

  if (info.availableTables.length) {
    const shown = info.availableTables.slice(0, 40);
    lines.push(
      `Schema Tables (${info.availableTables.length}): ${shown.join(", ")}${info.availableTables.length > shown.length ? ", …" : ""}`,
    );
  }

  if (info.selection.trim()) {
    lines.push("Selected SQL:", "```sql", info.selection.trim(), "```");
  }
  if (info.sql.trim()) {
    const clipped = info.sql.length > 6000 ? `${info.sql.slice(0, 6000)}\n-- (truncated)` : info.sql;
    lines.push("Current Console SQL:", "```sql", clipped, "```");
  }

  // Include schema metadata for referenced tables and user-queried pinned tables.
  const described = new Set<string>();
  const pinnedForSource = Object.values(pinnedTables).filter((p) => p.sourceId === info.sourceId);

  for (const snap of pinnedForSource) {
    described.add(snap.table.toLowerCase());
    const colDesc = snap.columns
      .map((c) => `${c.name} ${c.type}${c.primaryKey ? " PK" : ""}`)
      .join(", ");
    lines.push(`Table ${snap.schema ? `${snap.schema}.` : ""}${snap.table}: ${colDesc || "(columns unavailable)"}`);
    if (snap.foreignKeys.length) {
      lines.push(
        `  Foreign Keys: ${snap.foreignKeys.map((fk) => `${fk.column} -> ${fk.refTable}(${fk.refColumn})`).join("; ")}`,
      );
    }
    if (snap.sampleColumns.length && snap.sampleRows.length) {
      lines.push(`  Sample Rows (${snap.sampleRows.length}):`);
      lines.push(`    | ${snap.sampleColumns.join(" | ")} |`);
      for (const row of snap.sampleRows) {
        lines.push(`    | ${row.join(" | ")} |`);
      }
    }
  }

  for (const table of toInspect) {
    if (described.has(table.toLowerCase())) continue;
    const entry = dbState.details[detailsKey(info.sourceId, info.schema, table)];
    if (entry?.status !== "ok") continue;
    described.add(table.toLowerCase());
    const colDesc = entry.value.columns
      .map((c) => `${c.name} ${c.dataType}${c.primaryKey ? " PK" : ""}`)
      .join(", ");
    lines.push(`Table ${info.schema ? `${info.schema}.` : ""}${table}: ${colDesc}`);
    if (entry.value.foreignKeys.length) {
      lines.push(
        `  Foreign Keys: ${entry.value.foreignKeys.map((fk) => `${fk.columns.join(", ")} -> ${fk.refTable}(${fk.refColumns.join(", ")})`).join("; ")}`,
      );
    }
  }

  lines.push(
    "Note: Use the built-in database MCP tools (`db_list_sources`, `db_list_tables`, `db_describe_table`, `db_query`) to inspect schemas, related tables, and run SQL queries instead of searching project files. When generating SQL for the user, format it in a ```sql fenced code block so it can be inserted directly into the DB Console.",
    "</database_console_context>",
  );
  return lines.join("\n");
}

/** Synchronous fast-path check for whether `withDbConsoleContext` would attach anything. */
export function hasActiveDbConsoleContext(text: string): boolean {
  if (!useDbAgentContext.getState().enabled || isSlashCommandPrompt(text)) return false;
  return !!activeDbContextInfo();
}

/** Prepends `<database_console_context>` to `prompt` when a DB Query Console is active and enabled. */
export async function withDbConsoleContext(prompt: AgentPrompt): Promise<AgentPrompt> {
  // Never wrap slash commands (e.g. `/compact`, `/clear`) in context blocks — agents only
  // recognize slash commands when the prompt starts directly with `/command`.
  if (isSlashCommandPrompt(prompt.text)) return prompt;
  const ctx = await buildDbConsoleContextBlock();
  if (!ctx) return prompt;
  return {
    ...prompt,
    text: `${ctx}\n\n${prompt.text}`,
  };
}

/**
 * Inserts `sql` onto a new line below the active DB Query Console's current cursor,
 * moves the cursor to the end of the inserted SQL, and focuses the console editor.
 */
export function insertSqlIntoDbConsole(sql: string): boolean {
  const info = activeDbConsole();
  if (!info?.handle) {
    notifications().notify({
      level: "warning",
      title: tx("No active DB Console"),
      body: tx("Open a Database Query Console first to insert SQL."),
    });
    return false;
  }
  const trimmed = sql.trim();
  if (!trimmed) return false;
  const { view } = info.handle;
  const { state } = view;
  const sel = state.selection.main;
  const line = state.doc.lineAt(sel.head);
  const insert = `\n${trimmed}`;
  const from = line.to;
  const cursorTo = from + insert.length;
  view.dispatch({
    changes: { from, to: from, insert },
    selection: { anchor: cursorTo },
    scrollIntoView: true,
  });
  view.focus();
  return true;
}
