/**
 * Built-in DuckDB Store Inspector Dialog (Cmd+Shift+D / Ctrl+Shift+D).
 *
 * Reuses the Database panel's native components:
 * - `StoreInspectorSqlEditor` (CodeMirror 6 SQL syntax highlighting + DataGrip schema-aware completion)
 * - `DataView` / `Grid` (virtualized rows, resizable columns, Record/Value/Aggregates panel,
 *   JSON value editor, inline editing, TSV/CSV/JSON/SQL extractors, ⌘F search, local column filters)
 * - `CodePreview` (syntax-highlighted line-numbered raw DDL viewer)
 *
 * Plus one-click diagnostics with interactive live compaction (`COPY FROM DATABASE`) and
 * selective deletion of stale backups, stale migration errors, archived sessions, and history/cache tables.
 */
import { useCallback, useEffect, useMemo, useState } from "react";
import clsx from "clsx";
import { Button, Dialog, EmptyState, Icon, IconButton, Input, Spinner, type MenuItem } from "dishui/host";
import type {
  BuiltinCellInput,
  BuiltinColumnSchema,
  BuiltinDbInfo,
  BuiltinDiagnosticReport,
  BuiltinQueryResult,
  BuiltinTableSchema,
  BuiltinTableSummary,
} from "@/bindings";
import { call, commands } from "@/platform/ipc";
import { useTx } from "@/platform/i18n";
import { showError } from "@/workbench/messages";
import { CodePreview } from "../CodePreview";
import {
  copyFormatOf,
  DataView,
  ExtractorSelect,
  PanelToggle,
  type DataPanel,
  type ExtractorMenu,
} from "../DataView";
import type { ExportFormat } from "../export";
import type { GridColumn } from "../Grid";
import type { Cell } from "../model";
import { StoreInspectorSqlEditor } from "./StoreInspectorSqlEditor";
import { closeStoreInspector, useStoreInspector, type StoreInspectorTab } from "./store";
import styles from "./StoreInspectorDialog.module.css";

const PAGE_SIZE = 50;

const MODULE_ORDER: readonly string[] = [
  "Shared Memory",
  "Agent Sessions",
  "Agent Context Vectors",
  "Settings & Config",
  "App & UI State",
  "Knowledge Wiki",
  "Model Gateway",
  "Histories",
  "Local History",
  "Plugins",
  "System",
  "Other",
];

function formatBytes(bytes: number | null | undefined): string {
  if (bytes == null || !Number.isFinite(bytes) || bytes <= 0) return "0 B";
  if (bytes < 1024) return `${Math.round(bytes)} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GB`;
}

function formatCount(n: number | null | undefined): string {
  if (n == null || !Number.isFinite(n)) return "0";
  return Math.round(n).toLocaleString();
}

function errorMessage(err: unknown): string {
  if (err && typeof err === "object" && "message" in err && typeof (err as { message: unknown }).message === "string") {
    return (err as { message: string }).message;
  }
  return err instanceof Error ? err.message : String(err);
}

function isReadOnlyColumnType(dataType: string): boolean {
  const upper = dataType.toUpperCase();
  return upper === "BLOB" || upper.includes("FLOAT[]") || upper.includes("DOUBLE[]") || upper.includes("ARRAY");
}

function isLongTextField(col: BuiltinColumnSchema, currentValue: string): boolean {
  const upper = col.dataType.toUpperCase();
  if (upper.includes("JSON")) return true;
  if (currentValue.length > 80 || currentValue.includes("\n")) return true;
  const lower = col.name.toLowerCase();
  return (
    lower.includes("content") ||
    lower.includes("body") ||
    lower.includes("value") ||
    lower.includes("payload") ||
    lower.includes("json") ||
    lower.includes("text") ||
    lower.includes("sql") ||
    lower.includes("data") ||
    lower.includes("frontmatter")
  );
}

function buildRowKeys(
  schema: BuiltinTableSchema | null,
  browse: BuiltinQueryResult,
  rowIndex: number,
): BuiltinCellInput[] {
  const row = browse.rows[rowIndex] ?? [];
  const rowId = browse.rowIds[rowIndex];
  if (schema) {
    const pkCols = schema.columns.filter((c) => c.primaryKey);
    if (pkCols.length > 0 && pkCols.every((c) => !isReadOnlyColumnType(c.dataType))) {
      const keys: BuiltinCellInput[] = [];
      let valid = true;
      for (const pk of pkCols) {
        const idx = browse.columns.indexOf(pk.name);
        if (idx < 0) {
          valid = false;
          break;
        }
        keys.push({ column: pk.name, value: row[idx] ?? null });
      }
      if (valid) return keys;
    }
  }
  return [{ column: "__rowid__", value: rowId != null ? String(rowId) : null }];
}

interface RowEditorState {
  mode: "insert" | "edit";
  rowIndex: number | null;
  values: Record<string, string>;
  nulls: Record<string, boolean>;
  initialValues: Record<string, string>;
  initialNulls: Record<string, boolean>;
  keys: BuiltinCellInput[];
}

export interface StoreInspectorDialogProps {
  open: boolean;
  onClose: () => void;
  initialDb?: string | null;
  initialTable?: string | null;
  initialTab?: StoreInspectorTab | null;
}

export function StoreInspectorDialog({
  open,
  onClose,
  initialDb = null,
  initialTable = null,
  initialTab = null,
}: StoreInspectorDialogProps) {
  const tx = useTx();

  const [databases, setDatabases] = useState<BuiltinDbInfo[]>([]);
  const [selectedDb, setSelectedDb] = useState<string>(initialDb ?? "app");
  const [tables, setTables] = useState<BuiltinTableSummary[]>([]);
  const [completionSchemas, setCompletionSchemas] = useState<BuiltinTableSchema[]>([]);
  const [selectedTable, setSelectedTable] = useState<string | null>(initialTable);
  const [tableFilter, setTableFilter] = useState("");
  const [collapsedModules, setCollapsedModules] = useState<Set<string>>(() => new Set());

  const [activeTab, setActiveTab] = useState<StoreInspectorTab>(initialTab ?? "data");
  const [refreshNonce, setRefreshNonce] = useState(0);

  // Table Data tab state (backed by Database panel's DataView)
  const [rowSearch, setRowSearch] = useState("");
  const [debouncedRowSearch, setDebouncedRowSearch] = useState("");
  const [sortCol, setSortCol] = useState<string | null>(null);
  const [sortDesc, setSortDesc] = useState(false);
  const [pageOffset, setPageOffset] = useState(0);
  const [browseResult, setBrowseResult] = useState<BuiltinQueryResult | null>(null);
  const [schema, setSchema] = useState<BuiltinTableSchema | null>(null);
  const [dataError, setDataError] = useState<string | null>(null);
  const [dataPanel, setDataPanel] = useState<DataPanel | null>(null);
  const [dataExtractor, setDataExtractor] = useState<ExportFormat>("tsv");
  const [dataFindOpen, setDataFindOpen] = useState(false);

  // Row editor sheet state
  const [editor, setEditor] = useState<RowEditorState | null>(null);
  const [editorError, setEditorError] = useState<string | null>(null);
  const [savingRow, setSavingRow] = useState(false);

  // SQL console state (backed by CodeMirror 6 SQL editor + DataView results)
  const [sqlText, setSqlText] = useState(
    "SELECT table_name, estimated_size, column_count FROM duckdb_tables() WHERE schema_name = 'main' ORDER BY estimated_size DESC;",
  );
  const [sqlLimit, setSqlLimit] = useState(500);
  const [sqlResult, setSqlResult] = useState<BuiltinQueryResult | null>(null);
  const [sqlError, setSqlError] = useState<string | null>(null);
  const [sqlRunning, setSqlRunning] = useState(false);
  const [sqlPanel, setSqlPanel] = useState<DataPanel | null>(null);
  const [sqlExtractor, setSqlExtractor] = useState<ExportFormat>("tsv");
  const [sqlFindOpen, setSqlFindOpen] = useState(false);

  // Diagnostics & selective compact / delete state
  const [diagReport, setDiagReport] = useState<BuiltinDiagnosticReport | null>(null);
  const [diagLoading, setDiagLoading] = useState(false);
  const [diagError, setDiagError] = useState<string | null>(null);
  const [diagNotice, setDiagNotice] = useState<string | null>(null);
  const [selectedCleanIds, setSelectedCleanIds] = useState<Set<string>>(() => new Set());
  const [compactAfterClean, setCompactAfterClean] = useState(true);
  const [confirmClean, setConfirmClean] = useState(false);
  const [cleaningBusy, setCleaningBusy] = useState(false);
  const [compactingDb, setCompactingDb] = useState<string | null>(null);

  // Global status / feedback
  const [dbError, setDbError] = useState<string | null>(null);
  const [globalNotice, setGlobalNotice] = useState<string | null>(null);
  const [checkpointBusy, setCheckpointBusy] = useState(false);
  const [copiedKey, setCopiedKey] = useState<string | null>(null);

  // Reset to New confirmation modal state
  const [resetModalOpen, setResetModalOpen] = useState(false);
  const [resetScope, setResetScope] = useState<"current" | "all">("current");
  const [resetAck, setResetAck] = useState(false);
  const [resetConfirmText, setResetConfirmText] = useState("");
  const [resetting, setResetting] = useState(false);
  const [resetError, setResetError] = useState<string | null>(null);

  // Debounce server row filter
  useEffect(() => {
    const timer = setTimeout(() => {
      setDebouncedRowSearch(rowSearch);
      setPageOffset(0);
    }, 180);
    return () => clearTimeout(timer);
  }, [rowSearch]);

  // Load built-in databases
  useEffect(() => {
    if (!open) return;
    let alive = true;
    void call(commands.storeInspectorDatabases())
      .then((list) => {
        if (!alive) return;
        setDbError(null);
        setDatabases(list);
        setSelectedDb((prev) => {
          if (initialDb && list.some((d) => d.id === initialDb)) return initialDb;
          if (list.some((d) => d.id === prev)) return prev;
          return list[0]?.id ?? "app";
        });
      })
      .catch((err) => {
        if (!alive) return;
        setDbError(errorMessage(err));
      });
    return () => {
      alive = false;
    };
  }, [open, refreshNonce, initialDb]);

  // Load tables + schema completion model for active DB
  useEffect(() => {
    if (!open || !selectedDb) return;
    let alive = true;
    void Promise.all([
      call(commands.storeInspectorTables(selectedDb)),
      call(commands.storeInspectorSchemaAll(selectedDb)),
    ])
      .then(([list, schemas]) => {
        if (!alive) return;
        setTables(list);
        setCompletionSchemas(schemas);
        setSelectedTable((prev) => {
          if (initialTable && list.some((t) => t.name === initialTable)) return initialTable;
          if (prev && list.some((t) => t.name === prev)) return prev;
          return list[0]?.name ?? null;
        });
      })
      .catch((err) => {
        if (!alive) return;
        setDataError(errorMessage(err));
      });
    return () => {
      alive = false;
    };
  }, [open, selectedDb, refreshNonce, initialTable]);

  // Load schema & paginated rows for active table
  useEffect(() => {
    if (!open || !selectedDb || !selectedTable) return;
    let alive = true;
    void Promise.all([
      call(commands.storeInspectorDescribe(selectedDb, selectedTable)),
      call(
        commands.storeInspectorBrowse(
          selectedDb,
          selectedTable,
          debouncedRowSearch || null,
          sortCol,
          sortDesc,
          PAGE_SIZE,
          pageOffset,
        ),
      ),
    ])
      .then(([desc, rows]) => {
        if (!alive) return;
        setDataError(null);
        setSchema(desc);
        setBrowseResult(rows);
      })
      .catch((err) => {
        if (!alive) return;
        setDataError(errorMessage(err));
      });
    return () => {
      alive = false;
    };
  }, [open, selectedDb, selectedTable, debouncedRowSearch, sortCol, sortDesc, pageOffset, refreshNonce]);

  // Auto-run diagnosis when switching to Diagnostics tab if no report yet
  useEffect(() => {
    if (!open || activeTab !== "diagnostics") return;
    let alive = true;
    void call(commands.storeInspectorDiagnose())
      .then((report) => {
        if (!alive) return;
        setDiagError(null);
        setDiagReport(report);
        setSelectedCleanIds(
          new Set(report.cleanupTargets.filter((t) => t.safeRecommended).map((t) => t.id)),
        );
        setConfirmClean(false);
      })
      .catch((err) => {
        if (!alive) return;
        setDiagError(errorMessage(err));
      });
    return () => {
      alive = false;
    };
  }, [open, activeTab, refreshNonce]);

  const activeDbInfo = useMemo(
    () => databases.find((d) => d.id === selectedDb) ?? null,
    [databases, selectedDb],
  );
  const isReadOnlyDb = activeDbInfo?.readOnly ?? false;

  const groupedModules = useMemo(() => {
    const q = tableFilter.trim().toLowerCase();
    const filtered = q
      ? tables.filter(
          (t) =>
            t.name.toLowerCase().includes(q) ||
            t.module.toLowerCase().includes(q) ||
            tx(t.module).toLowerCase().includes(q),
        )
      : tables;

    const map = new Map<string, BuiltinTableSummary[]>();
    for (const t of filtered) {
      const list = map.get(t.module) ?? [];
      list.push(t);
      map.set(t.module, list);
    }

    const keys = [...map.keys()].sort((a, b) => {
      const ia = MODULE_ORDER.indexOf(a);
      const ib = MODULE_ORDER.indexOf(b);
      if (ia !== -1 && ib !== -1) return ia - ib;
      if (ia !== -1) return -1;
      if (ib !== -1) return 1;
      return a.localeCompare(b);
    });

    return keys.map((module) => ({
      module,
      tables: map.get(module) ?? [],
    }));
  }, [tables, tableFilter, tx]);

  const handleSelectDb = useCallback((dbId: string) => {
    setSelectedDb(dbId);
    setSelectedTable(null);
    setSchema(null);
    setBrowseResult(null);
    setPageOffset(0);
    setSortCol(null);
    setSortDesc(false);
    setRowSearch("");
    setDebouncedRowSearch("");
    setEditor(null);
    setSqlResult(null);
    setSqlError(null);
  }, []);

  const handleSelectTable = useCallback((tableName: string) => {
    setSelectedTable(tableName);
    setPageOffset(0);
    setSortCol(null);
    setSortDesc(false);
    setEditor(null);
    setActiveTab((prev) => (prev === "diagnostics" ? "data" : prev));
  }, []);

  const toggleModule = useCallback((mod: string) => {
    setCollapsedModules((prev) => {
      const next = new Set(prev);
      if (next.has(mod)) next.delete(mod);
      else next.add(mod);
      return next;
    });
  }, []);

  const handleSort = useCallback((column: string) => {
    setPageOffset(0);
    setSortCol((prevCol) => {
      if (prevCol !== column) {
        setSortDesc(false);
        return column;
      }
      setSortDesc((prevDesc) => {
        if (!prevDesc) return true;
        setSortCol(null);
        return false;
      });
      return prevCol;
    });
  }, []);

  const handleCheckpoint = useCallback(
    async (dbId?: string) => {
      const targetDb = dbId ?? selectedDb;
      if (!targetDb || checkpointBusy) return;
      setCheckpointBusy(true);
      try {
        const updated = await call(commands.storeInspectorCheckpoint(targetDb));
        setDatabases((prev) => prev.map((d) => (d.id === updated.id ? updated : d)));
        setRefreshNonce((n) => n + 1);
      } catch (err) {
        showError(tx("Checkpoint"), errorMessage(err));
      } finally {
        setCheckpointBusy(false);
      }
    },
    [selectedDb, checkpointBusy, tx],
  );

  const handleRunDiagnosis = useCallback(async () => {
    setActiveTab("diagnostics");
    if (diagLoading) return;
    setDiagLoading(true);
    setDiagError(null);
    setDiagNotice(null);
    try {
      const report = await call(commands.storeInspectorDiagnose());
      setDiagReport(report);
      setSelectedCleanIds(
        new Set(report.cleanupTargets.filter((t) => t.safeRecommended).map((t) => t.id)),
      );
      setConfirmClean(false);
    } catch (err) {
      setDiagError(errorMessage(err));
    } finally {
      setDiagLoading(false);
    }
  }, [diagLoading]);

  const handleCompactDb = useCallback(
    async (dbId: string, force: boolean) => {
      if (compactingDb) return;
      setCompactingDb(dbId);
      setDiagError(null);
      setDiagNotice(null);
      try {
        const res = await call(commands.storeInspectorCompact(dbId, force));
        setDatabases((prev) => prev.map((d) => (d.id === res.info.id ? res.info : d)));
        if (res.compacted) {
          setDiagNotice(
            `${res.info.name}: ${formatBytes(res.beforeBytes)} → ${formatBytes(res.afterBytes)} (${tx("Saved")} ${formatBytes(res.savedBytes)})`,
          );
        } else {
          setDiagNotice(`${res.info.name}: ${tx("Already compact; no space reclaimed.")}`);
        }
        setRefreshNonce((n) => n + 1);
      } catch (err) {
        setDiagError(errorMessage(err));
      } finally {
        setCompactingDb(null);
      }
    },
    [compactingDb, tx],
  );

  const handleExecuteCleanup = useCallback(async () => {
    if (cleaningBusy || selectedCleanIds.size === 0) return;
    if (!confirmClean) {
      setConfirmClean(true);
      return;
    }
    setCleaningBusy(true);
    setDiagError(null);
    setDiagNotice(null);
    try {
      const res = await call(
        commands.storeInspectorCleanup([...selectedCleanIds], compactAfterClean),
      );
      const compactedSuffix = res.compactedDbs.length
        ? ` · ${tx("Compacted")}: ${res.compactedDbs.join(", ")}`
        : "";
      setDiagNotice(
        `${tx("Cleaned")} ${res.deletedItems} · ${formatCount(res.deletedRows)} ${tx("rows")} · ${tx("Freed")} ${formatBytes(res.freedBytes)}${compactedSuffix}`,
      );
      setConfirmClean(false);
      setRefreshNonce((n) => n + 1);
    } catch (err) {
      setDiagError(errorMessage(err));
    } finally {
      setCleaningBusy(false);
    }
  }, [cleaningBusy, selectedCleanIds, confirmClean, compactAfterClean, tx]);

  const copyText = useCallback((key: string, text: string) => {
    void navigator.clipboard?.writeText(text);
    setCopiedKey(key);
    setTimeout(() => {
      setCopiedKey((curr) => (curr === key ? null : curr));
    }, 1400);
  }, []);

  const openResetModal = useCallback(() => {
    setResetScope("current");
    setResetAck(false);
    setResetConfirmText("");
    setResetError(null);
    setResetModalOpen(true);
  }, []);

  const handleConfirmResetToNew = useCallback(async () => {
    if (resetting) return;
    const target = resetScope === "all" ? "all" : selectedDb;
    if (!target) return;
    setResetting(true);
    setResetError(null);
    try {
      const res = await call(commands.storeInspectorResetToNew(target));
      setResetModalOpen(false);
      setEditor(null);
      setSqlResult(null);
      setSqlError(null);
      setPageOffset(0);
      const notice = `${tx("Reset completed")} (${res.resetDbs.join(", ")}) · ${formatBytes(res.beforeBytes)} → ${formatBytes(res.afterBytes)} (${tx("Freed")} ${formatBytes(res.freedBytes)})`;
      setGlobalNotice(notice);
      setDiagNotice(notice);
      setRefreshNonce((n) => n + 1);
    } catch (err) {
      setResetError(errorMessage(err));
    } finally {
      setResetting(false);
    }
  }, [resetting, resetScope, selectedDb, tx]);

  const openInsertEditor = useCallback(() => {
    if (!schema) return;
    const values: Record<string, string> = {};
    const nulls: Record<string, boolean> = {};
    for (const col of schema.columns) {
      values[col.name] = "";
      nulls[col.name] = col.nullable && col.defaultValue == null;
    }
    setEditorError(null);
    setEditor({
      mode: "insert",
      rowIndex: null,
      values,
      nulls,
      initialValues: { ...values },
      initialNulls: { ...nulls },
      keys: [],
    });
  }, [schema]);

  const openEditEditor = useCallback(
    (rowIndex: number) => {
      if (!schema || !browseResult) return;
      const row = browseResult.rows[rowIndex];
      if (!row) return;
      const values: Record<string, string> = {};
      const nulls: Record<string, boolean> = {};
      for (const col of schema.columns) {
        const colIdx = browseResult.columns.indexOf(col.name);
        const cell = colIdx >= 0 ? row[colIdx] : null;
        values[col.name] = cell ?? "";
        nulls[col.name] = cell == null;
      }
      setEditorError(null);
      setEditor({
        mode: "edit",
        rowIndex,
        values,
        nulls,
        initialValues: { ...values },
        initialNulls: { ...nulls },
        keys: buildRowKeys(schema, browseResult, rowIndex),
      });
    },
    [schema, browseResult],
  );

  const handleSaveEditor = useCallback(async () => {
    if (!editor || !schema || !selectedTable || savingRow) return;
    setSavingRow(true);
    setEditorError(null);
    try {
      if (editor.mode === "insert") {
        const inputs: BuiltinCellInput[] = [];
        for (const col of schema.columns) {
          if (isReadOnlyColumnType(col.dataType)) continue;
          const isNull = !!editor.nulls[col.name];
          const val = editor.values[col.name] ?? "";
          if (col.defaultValue != null && !isNull && val === "") continue;
          inputs.push({ column: col.name, value: isNull ? null : val });
        }
        await call(commands.storeInspectorInsertRow(selectedDb, selectedTable, inputs));
      } else {
        const updates: BuiltinCellInput[] = [];
        for (const col of schema.columns) {
          if (isReadOnlyColumnType(col.dataType)) continue;
          const isNull = !!editor.nulls[col.name];
          const wasNull = !!editor.initialNulls[col.name];
          const val = editor.values[col.name] ?? "";
          const prevVal = editor.initialValues[col.name] ?? "";
          if (isNull !== wasNull || (!isNull && val !== prevVal)) {
            updates.push({ column: col.name, value: isNull ? null : val });
          }
        }
        if (updates.length > 0) {
          await call(commands.storeInspectorUpdateRow(selectedDb, selectedTable, editor.keys, updates));
        }
      }
      setEditor(null);
      setRefreshNonce((n) => n + 1);
    } catch (err) {
      setEditorError(errorMessage(err));
    } finally {
      setSavingRow(false);
    }
  }, [editor, schema, selectedDb, selectedTable, savingRow]);

  const handleInlineCellEdit = useCallback(
    async (rowIdx: number, colIdx: number, nextValue: Cell) => {
      if (!browseResult || !selectedTable || isReadOnlyDb) return;
      const colName = browseResult.columns[colIdx];
      const colType = browseResult.columnTypes[colIdx] ?? "";
      if (!colName || isReadOnlyColumnType(colType)) return;
      const keys = buildRowKeys(schema, browseResult, rowIdx);
      try {
        await call(
          commands.storeInspectorUpdateRow(selectedDb, selectedTable, keys, [
            { column: colName, value: nextValue },
          ]),
        );
        setRefreshNonce((n) => n + 1);
      } catch (err) {
        showError(tx("Edit Row"), errorMessage(err));
      }
    },
    [browseResult, selectedTable, isReadOnlyDb, schema, selectedDb, tx],
  );

  const handleDeleteRows = useCallback(
    async (rowIndices: number[]) => {
      if (!browseResult || !selectedTable || isReadOnlyDb || rowIndices.length === 0) return;
      const keySets = rowIndices.map((idx) => buildRowKeys(schema, browseResult, idx));
      try {
        await call(commands.storeInspectorDeleteRows(selectedDb, selectedTable, keySets));
        setRefreshNonce((n) => n + 1);
      } catch (err) {
        showError(tx("Delete Selected"), errorMessage(err));
      }
    },
    [browseResult, selectedTable, isReadOnlyDb, schema, selectedDb, tx],
  );

  const executeCustomSql = useCallback(
    async (overrideSql?: string) => {
      const statement = (overrideSql ?? sqlText).trim();
      if (!statement || !selectedDb || sqlRunning) return;
      setSqlRunning(true);
      setSqlError(null);
      try {
        const res = await call(commands.storeInspectorQuery(selectedDb, statement, sqlLimit));
        setSqlResult(res);
        if (!res.isReadOnlyQuery) {
          setRefreshNonce((n) => n + 1);
        }
      } catch (err) {
        setSqlResult(null);
        setSqlError(errorMessage(err));
      } finally {
        setSqlRunning(false);
      }
    },
    [sqlText, selectedDb, sqlLimit, sqlRunning],
  );

  const applySnippet = useCallback(
    (snippet: string) => {
      setSqlText(snippet);
      void executeCustomSql(snippet);
    },
    [executeCustomSql],
  );

  // Build DataView GridColumn descriptors for Data tab
  const dataGridColumns = useMemo<readonly GridColumn[]>(() => {
    if (!browseResult) return [];
    const byName = new Map(schema?.columns.map((c) => [c.name, c]) ?? []);
    return browseResult.columns.map((name, idx) => {
      const meta = byName.get(name);
      return {
        name,
        type: browseResult.columnTypes[idx] ?? meta?.dataType ?? "",
        primaryKey: meta?.primaryKey ?? false,
        nullable: meta?.nullable ?? true,
        default: meta?.defaultValue ?? null,
      };
    });
  }, [browseResult, schema]);

  const dataValue = useCallback(
    (row: number, col: number): Cell => browseResult?.rows[row]?.[col] ?? null,
    [browseResult],
  );

  const dataExtractorMenu = useMemo<ExtractorMenu>(
    () => ({
      value: dataExtractor,
      onChange: setDataExtractor,
      table: () =>
        browseResult && selectedTable
          ? {
              table: selectedTable,
              driver: "postgres",
              columns: dataGridColumns.map((c) => ({
                name: c.name,
                type: c.type,
                primaryKey: c.primaryKey,
              })),
              rows: browseResult.rows,
            }
          : null,
    }),
    [dataExtractor, browseResult, selectedTable, dataGridColumns],
  );

  const dataRowMenu = useCallback(
    (rows: number[]): MenuItem[] => {
      if (isReadOnlyDb || rows.length === 0) return [];
      const items: MenuItem[] = [];
      if (rows.length === 1) {
        items.push({
          label: tx("Edit Row"),
          icon: "edit",
          run: () => openEditEditor(rows[0]!),
        });
      }
      items.push({
        label: `${tx("Delete Selected")} (${rows.length})`,
        icon: "trash",
        run: () => void handleDeleteRows(rows),
      });
      return items;
    },
    [isReadOnlyDb, tx, openEditEditor, handleDeleteRows],
  );

  // Build DataView GridColumn descriptors for SQL Console results
  const sqlGridColumns = useMemo<readonly GridColumn[]>(() => {
    if (!sqlResult) return [];
    return sqlResult.columns.map((name, idx) => ({
      name,
      type: sqlResult.columnTypes[idx] ?? "",
    }));
  }, [sqlResult]);

  const sqlValue = useCallback(
    (row: number, col: number): Cell => sqlResult?.rows[row]?.[col] ?? null,
    [sqlResult],
  );

  const sqlExtractorMenu = useMemo<ExtractorMenu>(
    () => ({
      value: sqlExtractor,
      onChange: setSqlExtractor,
      table: () =>
        sqlResult
          ? {
              table: selectedTable ?? "query_result",
              driver: "postgres",
              columns: sqlGridColumns.map((c) => ({ name: c.name, type: c.type })),
              rows: sqlResult.rows,
            }
          : null,
    }),
    [sqlExtractor, sqlResult, selectedTable, sqlGridColumns],
  );

  const quotedTable = selectedTable ? `"${selectedTable.replace(/"/g, '""')}"` : null;
  const totalRows = browseResult?.totalRows ?? 0;

  const selectedCleanBytes = useMemo(() => {
    if (!diagReport) return 0;
    let total = 0;
    for (const t of diagReport.cleanupTargets) {
      if (selectedCleanIds.has(t.id)) total += t.estimatedBytes ?? 0;
    }
    return total;
  }, [diagReport, selectedCleanIds]);

  return (
    <Dialog
      open={open}
      onClose={onClose}
      title={tx("Built-in DuckDB Inspector")}
      width={1160}
      buttons={[{ label: tx("Close"), onClick: onClose }]}
    >
      <div className={styles.dialogBody}>
        {/* Top Database Bar */}
        <div className={styles.dbBar}>
          <div className={styles.dbTabs} role="tablist" aria-label={tx("Built-in DuckDB Inspector")}>
            {databases.map((db) => (
              <button
                key={db.id}
                type="button"
                role="tab"
                aria-selected={db.id === selectedDb}
                className={clsx(styles.dbTab, db.id === selectedDb && styles.dbTabActive)}
                onClick={() => handleSelectDb(db.id)}
              >
                <Icon name="database" size={13} />
                <span>{db.name}</span>
                <span className={styles.dbTabMeta}>{formatBytes(db.fileSizeBytes)}</span>
              </button>
            ))}
          </div>

          <div className={styles.dbStats}>
            {activeDbInfo && (
              <>
                <span className={styles.statChip}>DuckDB {activeDbInfo.version}</span>
                <span className={styles.statChip}>
                  {activeDbInfo.tableCount} {tx("tables")} · {formatCount(activeDbInfo.totalRows)} {tx("rows")}
                </span>
                {activeDbInfo.fts && <span className={clsx(styles.statChip, styles.statChipAccent)}>FTS</span>}
                {activeDbInfo.vss && <span className={clsx(styles.statChip, styles.statChipAccent)}>VSS</span>}
                {activeDbInfo.readOnly && <span className={styles.statChip}>{tx("Read-only")}</span>}
              </>
            )}
            <Button
              size="small"
              variant={activeTab === "diagnostics" ? "primary" : "secondary"}
              onClick={() => void handleRunDiagnosis()}
            >
              {diagLoading ? <Spinner size={12} /> : <Icon name="warning" size={12} />}
              {tx("Diagnose")}
            </Button>
            <Button
              size="small"
              variant="secondary"
              disabled={!activeDbInfo || isReadOnlyDb || checkpointBusy}
              onClick={() => void handleCheckpoint()}
            >
              {checkpointBusy ? <Spinner size={12} /> : <Icon name="db-sort" size={12} />}
              {tx("Checkpoint")}
            </Button>
            <Button
              size="small"
              variant="destructive"
              disabled={!activeDbInfo || isReadOnlyDb}
              onClick={openResetModal}
            >
              <Icon name="trash" size={12} />
              {tx("Reset to New")}
            </Button>
            <IconButton
              icon="refresh"
              title={tx("Refresh")}
              aria-label={tx("Refresh")}
              size="small"
              onClick={() => setRefreshNonce((n) => n + 1)}
            />
          </div>
        </div>

        {/* File Path & Storage Block Telemetry */}
        {activeDbInfo && (
          <div className={styles.dbPathRow}>
            <span className={styles.dbPathText} title={activeDbInfo.path}>
              {activeDbInfo.path || ":memory:"}
            </span>
            <div className={styles.dbPathRight}>
              {(activeDbInfo.totalBlocks ?? 0) > 0 && (
                <span>
                  {formatCount(activeDbInfo.usedBlocks)}/{formatCount(activeDbInfo.totalBlocks)} {tx("blocks")}
                  {(activeDbInfo.freeBlocks ?? 0) > 0
                    ? ` (${formatCount(activeDbInfo.freeBlocks)} ${tx("free")})`
                    : ""}
                </span>
              )}
              {activeDbInfo.path && (
                <Button
                  variant="ghost"
                  size="small"
                  className={styles.snippetChip}
                  onClick={() => copyText("db-path", activeDbInfo.path)}
                >
                  {copiedKey === "db-path" ? tx("Copied") : tx("Copy Path")}
                </Button>
              )}
            </div>
          </div>
        )}

        {dbError && <div className={styles.errorBanner}>{dbError}</div>}
        {globalNotice && <div className={styles.successBanner}>{globalNotice}</div>}

        {/* Split Workspace: Module Explorer + Main Inspector Pane */}
        <div className={styles.workspace}>
          {/* Left Module-Grouped Table Sidebar */}
          <aside className={styles.sidebar}>
            <div className={styles.sidebarSearch}>
              <Icon name="search" size={13} />
              <input
                type="text"
                className={styles.sidebarSearchInput}
                placeholder={tx("Filter tables or modules…")}
                value={tableFilter}
                onChange={(e) => setTableFilter(e.target.value)}
              />
            </div>

            <div className={styles.moduleList}>
              {groupedModules.length === 0 ? (
                <EmptyState icon="database" title={tx("No tables found")} />
              ) : (
                groupedModules.map((group) => {
                  const collapsed = collapsedModules.has(group.module);
                  return (
                    <div key={group.module} className={styles.moduleGroup}>
                      <button
                        type="button"
                        className={styles.moduleHeader}
                        onClick={() => toggleModule(group.module)}
                      >
                        <span className={styles.moduleHeaderLeft}>
                          <Icon name={collapsed ? "chevron-right" : "chevron-down"} size={11} />
                          <span className={styles.moduleTitle}>{tx(group.module)}</span>
                        </span>
                        <span className={styles.moduleCount}>{group.tables.length}</span>
                      </button>

                      {!collapsed &&
                        group.tables.map((t) => (
                          <button
                            key={t.name}
                            type="button"
                            className={clsx(styles.tableItem, selectedTable === t.name && styles.tableItemActive)}
                            onClick={() => handleSelectTable(t.name)}
                          >
                            <span className={styles.tableItemLeft}>
                              <Icon name="db-table" size={13} />
                              <span className={styles.tableName} title={t.name}>
                                {t.name}
                              </span>
                            </span>
                            <span className={styles.rowBadge}>{formatCount(t.rowCount)}</span>
                          </button>
                        ))}
                    </div>
                  );
                })
              )}
            </div>
          </aside>

          {/* Right Tabbed Inspector Pane */}
          <section className={styles.mainPane}>
            <div className={styles.paneHeader}>
              <div className={styles.paneTitleGroup}>
                <Icon
                  name={
                    activeTab === "sql"
                      ? "db-console"
                      : activeTab === "schema"
                        ? "db-schema"
                        : activeTab === "diagnostics"
                          ? "warning"
                          : "db-table"
                  }
                  size={15}
                />
                <span className={styles.paneTitle}>
                  {activeTab === "diagnostics"
                    ? tx("Storage Diagnostics & Cleanup")
                    : (selectedTable ?? activeDbInfo?.name ?? tx("Built-in DuckDB Inspector"))}
                </span>
                {activeTab !== "diagnostics" && schema && (
                  <>
                    <span className={styles.modulePill}>{tx(schema.module)}</span>
                    <span className={styles.dbTabMeta}>
                      {formatCount(schema.rowCount)} {tx("rows")}
                    </span>
                  </>
                )}
              </div>

              <div className={styles.tabBar} role="tablist">
                <button
                  type="button"
                  role="tab"
                  aria-selected={activeTab === "data"}
                  className={clsx(styles.tabBtn, activeTab === "data" && styles.tabBtnActive)}
                  onClick={() => setActiveTab("data")}
                >
                  <Icon name="db-table" size={12} />
                  {tx("Data")}
                </button>
                <button
                  type="button"
                  role="tab"
                  aria-selected={activeTab === "schema"}
                  className={clsx(styles.tabBtn, activeTab === "schema" && styles.tabBtnActive)}
                  onClick={() => setActiveTab("schema")}
                >
                  <Icon name="db-schema" size={12} />
                  {tx("Schema & Structure")}
                </button>
                <button
                  type="button"
                  role="tab"
                  aria-selected={activeTab === "sql"}
                  className={clsx(styles.tabBtn, activeTab === "sql" && styles.tabBtnActive)}
                  onClick={() => setActiveTab("sql")}
                >
                  <Icon name="db-console" size={12} />
                  {tx("SQL Console")}
                </button>
                <button
                  type="button"
                  role="tab"
                  aria-selected={activeTab === "diagnostics"}
                  className={clsx(styles.tabBtn, activeTab === "diagnostics" && styles.tabBtnActive)}
                  onClick={() => setActiveTab("diagnostics")}
                >
                  <Icon name="warning" size={12} />
                  {tx("Diagnostics")}
                </button>
              </div>
            </div>

            <div className={styles.paneBody}>
              {/* ── TAB 1: DATA (Reuses Database panel's DataView / Grid) ── */}
              {activeTab === "data" && (
                <>
                  {!selectedTable ? (
                    <EmptyState icon="db-table" title={tx("Select a table to inspect")} />
                  ) : (
                    <>
                      <div className={styles.dataToolbar}>
                        <div className={styles.toolbarLeft}>
                          <div className={styles.filterInputWrap}>
                            <Icon name="search" size={12} />
                            <input
                              type="text"
                              className={styles.sidebarSearchInput}
                              placeholder={tx("Filter rows…")}
                              value={rowSearch}
                              onChange={(e) => setRowSearch(e.target.value)}
                            />
                          </div>
                          <Button
                            size="small"
                            variant="primary"
                            disabled={isReadOnlyDb || !schema}
                            onClick={openInsertEditor}
                          >
                            <Icon name="plus" size={12} />
                            {tx("Insert Row")}
                          </Button>
                        </div>

                        <div className={styles.toolbarRight}>
                          <IconButton
                            icon="search"
                            title={tx("Find in Grid")}
                            aria-label={tx("Find in Grid")}
                            size="small"
                            onClick={() => setDataFindOpen((v) => !v)}
                          />
                          <ExtractorSelect value={dataExtractor} onChange={setDataExtractor} />
                          <PanelToggle panel={dataPanel} onChange={setDataPanel} />
                        </div>
                      </div>

                      {dataError && <div className={styles.errorBanner}>{dataError}</div>}

                      {!browseResult ? (
                        <div className={styles.loadingCenter}>
                          <Spinner size={14} />
                          <span>{tx("Loading table…")}</span>
                        </div>
                      ) : browseResult.rows.length === 0 ? (
                        <EmptyState icon="db-table" title={tx("No rows in this table")} />
                      ) : (
                        <div className={styles.dataViewHost}>
                          <DataView
                            columns={dataGridColumns}
                            rowCount={browseResult.rows.length}
                            value={dataValue}
                            firstRowNumber={pageOffset + 1}
                            driver="postgres"
                            editable={!isReadOnlyDb}
                            onEdit={(r, c, v) => void handleInlineCellEdit(r, c, v)}
                            sort={sortCol ? [{ column: sortCol, descending: sortDesc }] : []}
                            onSort={(col) => handleSort(col)}
                            rowMenu={dataRowMenu}
                            panel={dataPanel}
                            onPanelChange={setDataPanel}
                            copyFormat={copyFormatOf(dataExtractor)}
                            extractor={dataExtractorMenu}
                            searchOpen={dataFindOpen}
                            onSearchOpenChange={setDataFindOpen}
                            aria-label={selectedTable}
                          />
                        </div>
                      )}

                      {browseResult && (
                        <div className={styles.pagerBar}>
                          <span>
                            {totalRows > 0
                              ? `${pageOffset + 1}–${pageOffset + browseResult.rows.length} / ${formatCount(totalRows)} ${tx("rows")}`
                              : `0 ${tx("rows")}`}{" "}
                            · {(browseResult.elapsedMs ?? 0).toFixed(1)} ms
                          </span>
                          <div className={styles.pagerControls}>
                            <Button
                              size="small"
                              variant="secondary"
                              disabled={pageOffset === 0}
                              onClick={() => setPageOffset((p) => Math.max(0, p - PAGE_SIZE))}
                            >
                              {tx("Previous")}
                            </Button>
                            <Button
                              size="small"
                              variant="secondary"
                              disabled={!browseResult.truncated}
                              onClick={() => setPageOffset((p) => p + PAGE_SIZE)}
                            >
                              {tx("Next")}
                            </Button>
                          </div>
                        </div>
                      )}
                    </>
                  )}
                </>
              )}

              {/* ── TAB 2: SCHEMA & STRUCTURE (Reuses Database panel's CodePreview) ── */}
              {activeTab === "schema" && (
                <>
                  {!schema ? (
                    <EmptyState icon="db-schema" title={tx("Select a table to inspect")} />
                  ) : (
                    <div className={styles.schemaScroll}>
                      <div className={styles.sectionCard}>
                        <div className={styles.sectionHeader}>
                          <span>
                            {tx("Columns")} ({schema.columns.length})
                          </span>
                        </div>
                        <table className={styles.dataTable}>
                          <thead>
                            <tr>
                              <th>{tx("Name")}</th>
                              <th>{tx("Type")}</th>
                              <th>{tx("Primary Key")}</th>
                              <th>{tx("Nullable")}</th>
                              <th>{tx("Default")}</th>
                            </tr>
                          </thead>
                          <tbody>
                            {schema.columns.map((col) => (
                              <tr key={col.name}>
                                <td>{col.name}</td>
                                <td>
                                  <span className={styles.typeBadge}>{col.dataType}</span>
                                </td>
                                <td>
                                  {col.primaryKey ? (
                                    <span className={styles.pkBadge}>
                                      <Icon name="db-column-key" size={11} />
                                      PK
                                    </span>
                                  ) : (
                                    "—"
                                  )}
                                </td>
                                <td>{col.nullable ? tx("Yes") : tx("No")}</td>
                                <td>{col.defaultValue ?? <span className={styles.nullVal}>—</span>}</td>
                              </tr>
                            ))}
                          </tbody>
                        </table>
                      </div>

                      <div className={styles.sectionCard}>
                        <div className={styles.sectionHeader}>
                          <span>
                            {tx("Indexes")} ({schema.indexes.length})
                          </span>
                        </div>
                        {schema.indexes.length === 0 ? (
                          <div className={styles.emptyText}>{tx("No secondary indexes on this table.")}</div>
                        ) : (
                          <table className={styles.dataTable}>
                            <thead>
                              <tr>
                                <th>{tx("Name")}</th>
                                <th>{tx("Unique")}</th>
                                <th>SQL</th>
                              </tr>
                            </thead>
                            <tbody>
                              {schema.indexes.map((idx) => (
                                <tr key={idx.name}>
                                  <td>{idx.name}</td>
                                  <td>{idx.unique ? tx("Yes") : tx("No")}</td>
                                  <td title={idx.sql}>{idx.sql}</td>
                                </tr>
                              ))}
                            </tbody>
                          </table>
                        )}
                      </div>

                      <div className={styles.sectionCard}>
                        <div className={styles.sectionHeader}>
                          <span>{tx("Raw DDL")}</span>
                          {schema.ddl && (
                            <Button
                              size="small"
                              variant="secondary"
                              onClick={() => copyText("ddl", schema.ddl ?? "")}
                            >
                              <Icon name={copiedKey === "ddl" ? "check" : "copy"} size={12} />
                              {copiedKey === "ddl" ? tx("Copied") : tx("Copy DDL")}
                            </Button>
                          )}
                        </div>
                        {schema.ddl ? (
                          <CodePreview
                            text={schema.ddl}
                            sql
                            className={styles.ddlCodePreview}
                            aria-label={tx("Raw DDL")}
                          />
                        ) : (
                          <div className={styles.emptyText}>{tx("No DDL available for this table.")}</div>
                        )}
                      </div>
                    </div>
                  )}
                </>
              )}

              {/* ── TAB 3: SQL CONSOLE (CodeMirror 6 Highlight + Autocomplete + DataView Results) ── */}
              {activeTab === "sql" && (
                <div className={styles.sqlPane}>
                  <div className={styles.sqlEditorArea}>
                    <div className={styles.snippetBar}>
                      {quotedTable && (
                        <>
                          <Button
                            variant="ghost"
                            size="small"
                            className={styles.snippetChip}
                            onClick={() => applySnippet(`SELECT * FROM ${quotedTable} LIMIT 50;`)}
                          >
                            {tx("Preview Table")}
                          </Button>
                          <Button
                            variant="ghost"
                            size="small"
                            className={styles.snippetChip}
                            onClick={() => applySnippet(`SUMMARIZE ${quotedTable};`)}
                          >
                            {tx("Summarize Table")}
                          </Button>
                        </>
                      )}
                      <Button
                        variant="ghost"
                        size="small"
                        className={styles.snippetChip}
                        onClick={() =>
                          applySnippet(
                            "SELECT table_name, estimated_size, column_count, index_count FROM duckdb_tables() WHERE schema_name = 'main' ORDER BY estimated_size DESC;",
                          )
                        }
                      >
                        {tx("Table Sizes")}
                      </Button>
                      <Button
                        variant="ghost"
                        size="small"
                        className={styles.snippetChip}
                        onClick={() => applySnippet("CALL pragma_database_size();")}
                      >
                        {tx("Database Size")}
                      </Button>
                      <Button
                        variant="ghost"
                        size="small"
                        className={styles.snippetChip}
                        onClick={() =>
                          applySnippet(
                            "SELECT table_name, index_name, is_unique, sql FROM duckdb_indexes() WHERE schema_name = 'main' ORDER BY table_name, index_name;",
                          )
                        }
                      >
                        {tx("All Indexes")}
                      </Button>
                    </div>

                    <StoreInspectorSqlEditor
                      value={sqlText}
                      onChange={setSqlText}
                      onExecute={() => void executeCustomSql()}
                      schemas={completionSchemas}
                      sourceName={activeDbInfo?.name}
                      placeholderText={tx("Write DuckDB SQL… (Ctrl+Space for completion)")}
                      aria-label={tx("SQL Console")}
                    />

                    <div className={styles.sqlControls}>
                      <span className={styles.sqlHint}>{tx("Press Cmd/Ctrl+Enter to run · Ctrl+Space to complete")}</span>
                      <div className={styles.toolbarRight}>
                        <label className={styles.nullToggle}>
                          <span>{tx("Row limit")}:</span>
                          <select
                            value={sqlLimit}
                            onChange={(e) => setSqlLimit(Number(e.target.value))}
                            className={styles.snippetChip}
                          >
                            <option value={100}>100</option>
                            <option value={500}>500</option>
                            <option value={1000}>1000</option>
                          </select>
                        </label>
                        <Button
                          size="small"
                          variant="ghost"
                          onClick={() => {
                            setSqlText("");
                            setSqlResult(null);
                            setSqlError(null);
                          }}
                        >
                          {tx("Clear")}
                        </Button>
                        <Button
                          size="small"
                          variant="primary"
                          disabled={sqlRunning || !sqlText.trim()}
                          onClick={() => void executeCustomSql()}
                        >
                          {sqlRunning ? <Spinner size={12} /> : <Icon name="run" size={12} />}
                          {tx("Run SQL")}
                        </Button>
                      </div>
                    </div>
                  </div>

                  {sqlError && <div className={styles.errorBanner}>{sqlError}</div>}

                  {sqlRunning ? (
                    <div className={styles.loadingCenter}>
                      <Spinner size={14} />
                      <span>{tx("Running query…")}</span>
                    </div>
                  ) : !sqlResult ? (
                    !sqlError && (
                      <EmptyState icon="db-console" title={tx("SQL Console")}>
                        {tx("Run a SQL statement above to inspect results.")}
                      </EmptyState>
                    )
                  ) : (
                    <>
                      <div className={styles.sqlMetaBar}>
                        <span>
                          {sqlResult.isReadOnlyQuery ? tx("Read-only") : tx("Write")} ·{" "}
                          {sqlResult.affectedRows != null
                            ? `${formatCount(sqlResult.affectedRows)} ${tx("affected")}`
                            : `${sqlResult.rowCount} ${tx("rows")}`}
                          {sqlResult.truncated ? ` · ${tx("Truncated")}` : ""} ·{" "}
                          {(sqlResult.elapsedMs ?? 0).toFixed(2)} ms
                        </span>
                        {sqlResult.columns.length > 0 && (
                          <div className={styles.toolbarRight}>
                            <IconButton
                              icon="search"
                              title={tx("Find in Grid")}
                              aria-label={tx("Find in Grid")}
                              size="small"
                              onClick={() => setSqlFindOpen((v) => !v)}
                            />
                            <ExtractorSelect value={sqlExtractor} onChange={setSqlExtractor} />
                            <PanelToggle panel={sqlPanel} onChange={setSqlPanel} />
                          </div>
                        )}
                      </div>

                      {sqlResult.columns.length === 0 ? (
                        <div className={styles.successBanner}>
                          {tx("Statement executed successfully.")}{" "}
                          {sqlResult.affectedRows != null &&
                            `(${formatCount(sqlResult.affectedRows)} ${tx("affected")})`}
                        </div>
                      ) : (
                        <div className={styles.dataViewHost}>
                          <DataView
                            columns={sqlGridColumns}
                            rowCount={sqlResult.rows.length}
                            value={sqlValue}
                            driver="postgres"
                            panel={sqlPanel}
                            onPanelChange={setSqlPanel}
                            copyFormat={copyFormatOf(sqlExtractor)}
                            extractor={sqlExtractorMenu}
                            searchOpen={sqlFindOpen}
                            onSearchOpenChange={setSqlFindOpen}
                            aria-label={tx("SQL query results")}
                          />
                        </div>
                      )}
                    </>
                  )}
                </div>
              )}

              {/* ── TAB 4: ONE-CLICK DIAGNOSTICS & SELECTIVE COMPACT / DELETE ── */}
              {activeTab === "diagnostics" && (
                <div className={styles.diagScroll}>
                  {diagError && <div className={styles.errorBanner}>{diagError}</div>}
                  {diagNotice && <div className={styles.successBanner}>{diagNotice}</div>}

                  {!diagReport ? (
                    <div className={styles.loadingCenter}>
                      <Spinner size={14} />
                      <span>{tx("Running storage diagnosis…")}</span>
                    </div>
                  ) : (
                    <>
                      {/* Summary KPIs */}
                      <div className={styles.kpiGrid}>
                        <div className={styles.kpiCard}>
                          <span className={styles.kpiLabel}>{tx("Total DuckDB Storage")}</span>
                          <span className={styles.kpiValue}>{formatBytes(diagReport.totalDiskBytes)}</span>
                        </div>
                        <div className={styles.kpiCard}>
                          <span className={styles.kpiLabel}>{tx("Estimated Reclaimable")}</span>
                          <span
                            className={clsx(
                              styles.kpiValue,
                              (diagReport.reclaimableEstimateBytes ?? 0) > 1024 * 1024 && styles.kpiAccent,
                            )}
                          >
                            {formatBytes(diagReport.reclaimableEstimateBytes)}
                          </span>
                        </div>
                        <div className={styles.kpiCard}>
                          <span className={styles.kpiLabel}>{tx("Databases Needing Compaction")}</span>
                          <span className={styles.kpiValue}>
                            {diagReport.databases.filter((d) => d.recommendCompact).length} /{" "}
                            {diagReport.databases.length}
                          </span>
                        </div>
                        <div className={styles.kpiCard}>
                          <span className={styles.kpiLabel}>{tx("Cleanable Targets")}</span>
                          <span className={styles.kpiValue}>{diagReport.cleanupTargets.length}</span>
                        </div>
                      </div>

                      {/* Per-Database Health & Live Compaction */}
                      <div className={styles.diagDbGrid}>
                        {diagReport.databases.map((dbDiag) => {
                          const totalBlocks = dbDiag.info.totalBlocks ?? 0;
                          const usedBlocks = dbDiag.info.usedBlocks ?? 0;
                          const freeBlocks = dbDiag.info.freeBlocks ?? 0;
                          const usedPct = totalBlocks > 0 ? Math.min(100, (usedBlocks / totalBlocks) * 100) : 0;
                          const freePct = totalBlocks > 0 ? Math.min(100 - usedPct, (freeBlocks / totalBlocks) * 100) : 0;
                          const isCompacting = compactingDb === dbDiag.info.id;
                          return (
                            <div key={dbDiag.info.id} className={styles.diagDbCard}>
                              <div className={styles.diagDbTop}>
                                <div className={styles.diagDbTitleRow}>
                                  <Icon name="database" size={14} />
                                  <span className={styles.diagDbName}>{dbDiag.info.name}</span>
                                  <span
                                    className={clsx(
                                      styles.statusPill,
                                      dbDiag.status === "critical"
                                        ? styles.statusCritical
                                        : dbDiag.status === "warning"
                                          ? styles.statusWarning
                                          : styles.statusHealthy,
                                    )}
                                  >
                                    {dbDiag.status === "critical"
                                      ? tx("Critical")
                                      : dbDiag.status === "warning"
                                        ? tx("Needs Attention")
                                        : tx("Healthy")}
                                  </span>
                                </div>

                                <div className={styles.toolbarRight}>
                                  <Button
                                    size="small"
                                    variant={dbDiag.recommendCompact ? "primary" : "secondary"}
                                    disabled={dbDiag.info.readOnly || !!compactingDb}
                                    onClick={() => void handleCompactDb(dbDiag.info.id, true)}
                                  >
                                    {isCompacting ? <Spinner size={12} /> : <Icon name="db-sort" size={12} />}
                                    {tx("Compact Now")}
                                  </Button>
                                  <Button
                                    size="small"
                                    variant="secondary"
                                    disabled={dbDiag.info.readOnly || checkpointBusy}
                                    onClick={() => void handleCheckpoint(dbDiag.info.id)}
                                  >
                                    {tx("Checkpoint")}
                                  </Button>
                                </div>
                              </div>

                              <div className={styles.blockBarTrack}>
                                <div className={styles.blockBarUsed} style={{ width: `${usedPct}%` }} />
                                <div className={styles.blockBarFree} style={{ width: `${freePct}%` }} />
                              </div>

                              <div className={styles.diagMetaRow}>
                                <span>
                                  {tx("Size")}: {formatBytes(dbDiag.info.fileSizeBytes)} (WAL:{" "}
                                  {formatBytes(dbDiag.walSizeBytes)}) · {dbDiag.info.tableCount} {tx("tables")} ·{" "}
                                  {formatCount(dbDiag.info.totalRows)} {tx("rows")}
                                </span>
                                <span>
                                  {formatCount(usedBlocks)}/{formatCount(totalBlocks)} {tx("blocks")} ·{" "}
                                  {Math.round((dbDiag.fragmentationRatio ?? 0) * 100)}% {tx("free")} (~
                                  {formatBytes(dbDiag.estimatedDeadBytes)})
                                </span>
                              </div>

                              {dbDiag.issues.length > 0 && (
                                <div className={styles.issueList}>
                                  {dbDiag.issues.map((issue) => (
                                    <div key={issue.id} className={styles.issueItem}>
                                      <Icon name="warning" size={13} />
                                      <div className={styles.issueText}>
                                        <span className={styles.issueTitle}>{issue.title}</span>
                                        <span className={styles.issueDetail}>{issue.detail}</span>
                                      </div>
                                    </div>
                                  ))}
                                </div>
                              )}

                              {dbDiag.topTables.length > 0 && (
                                <div className={styles.topTablesRow}>
                                  {dbDiag.topTables.slice(0, 5).map((t) => (
                                    <Button
                                      key={t.name}
                                      variant="ghost"
                                      size="small"
                                      className={styles.snippetChip}
                                      onClick={() => {
                                        handleSelectDb(dbDiag.info.id);
                                        handleSelectTable(t.name);
                                      }}
                                    >
                                      {t.name}: {formatCount(t.rowCount)} ({formatBytes(t.estimatedBytes)})
                                    </Button>
                                  ))}
                                </div>
                              )}
                            </div>
                          );
                        })}
                      </div>

                      {/* Selective Delete / Cleanup Checklist */}
                      <div className={styles.sectionCard}>
                        <div className={styles.sectionHeader}>
                          <span>
                            {tx("Selective Cleanup & Deletion")} ({diagReport.cleanupTargets.length})
                          </span>
                          <div className={styles.toolbarRight}>
                            <Button
                              variant="ghost"
                              size="small"
                              className={styles.snippetChip}
                              onClick={() => {
                                setConfirmClean(false);
                                setSelectedCleanIds(
                                  new Set(
                                    diagReport.cleanupTargets
                                      .filter((t) => t.safeRecommended)
                                      .map((t) => t.id),
                                  ),
                                );
                              }}
                            >
                              {tx("Select Safe Only")}
                            </Button>
                            <Button
                              variant="ghost"
                              size="small"
                              className={styles.snippetChip}
                              onClick={() => {
                                setConfirmClean(false);
                                setSelectedCleanIds(new Set(diagReport.cleanupTargets.map((t) => t.id)));
                              }}
                            >
                              {tx("Select All")}
                            </Button>
                            <Button
                              variant="ghost"
                              size="small"
                              className={styles.snippetChip}
                              onClick={() => {
                                setConfirmClean(false);
                                setSelectedCleanIds(new Set());
                              }}
                            >
                              {tx("Clear")}
                            </Button>
                          </div>
                        </div>

                        {diagReport.cleanupTargets.length === 0 ? (
                          <div className={styles.emptyText}>
                            {tx("No stale backup files, migration errors, or cleanable targets detected.")}
                          </div>
                        ) : (
                          <>
                            <div className={styles.cleanupList}>
                              {diagReport.cleanupTargets.map((target) => {
                                const checked = selectedCleanIds.has(target.id);
                                return (
                                  <label key={target.id} className={styles.cleanupRow}>
                                    <div className={styles.cleanupLeft}>
                                      <input
                                        type="checkbox"
                                        checked={checked}
                                        onChange={(e) => {
                                          setConfirmClean(false);
                                          setSelectedCleanIds((prev) => {
                                            const next = new Set(prev);
                                            if (e.target.checked) next.add(target.id);
                                            else next.delete(target.id);
                                            return next;
                                          });
                                        }}
                                      />
                                      <div className={styles.cleanupText}>
                                        <div className={styles.cleanupTitleRow}>
                                          <span>{target.label}</span>
                                          {target.safeRecommended && (
                                            <span className={clsx(styles.statusPill, styles.statusHealthy)}>
                                              {tx("Safe to Delete")}
                                            </span>
                                          )}
                                        </div>
                                        <span className={styles.cleanupDetail} title={target.detail}>
                                          {target.detail}
                                        </span>
                                      </div>
                                    </div>
                                    <div className={styles.cleanupRight}>
                                      {target.rowCount != null && (
                                        <span className={styles.dbTabMeta}>
                                          {formatCount(target.rowCount)} {tx("rows")}
                                        </span>
                                      )}
                                      <span>{formatBytes(target.estimatedBytes)}</span>
                                    </div>
                                  </label>
                                );
                              })}
                            </div>

                            <div className={styles.cleanupFooter}>
                              <label className={styles.nullToggle}>
                                <input
                                  type="checkbox"
                                  checked={compactAfterClean}
                                  onChange={(e) => setCompactAfterClean(e.target.checked)}
                                />
                                <span>{tx("Compact affected databases after delete")}</span>
                              </label>

                              <div className={styles.toolbarRight}>
                                <span className={styles.dbTabMeta}>
                                  {selectedCleanIds.size} {tx("selected")} · ~{formatBytes(selectedCleanBytes)}
                                </span>
                                <Button
                                  size="small"
                                  variant={confirmClean ? "destructive" : "secondary"}
                                  disabled={selectedCleanIds.size === 0 || cleaningBusy}
                                  onClick={() => void handleExecuteCleanup()}
                                >
                                  {cleaningBusy ? <Spinner size={12} /> : <Icon name="trash" size={12} />}
                                  {confirmClean
                                    ? `${tx("Confirm Delete")} (${selectedCleanIds.size})`
                                    : `${tx("Delete Selected")} (${selectedCleanIds.size})`}
                                </Button>
                                {confirmClean && (
                                  <Button size="small" variant="ghost" onClick={() => setConfirmClean(false)}>
                                    {tx("Cancel")}
                                  </Button>
                                )}
                              </div>
                            </div>
                          </>
                        )}
                      </div>
                    </>
                  )}
                </div>
              )}
            </div>
          </section>
        </div>

        {/* Inline Row Editor Sheet Overlay (Insert / Full Row Edit) */}
        {editor && schema && (
          <div className={styles.sheetBackdrop} onClick={() => setEditor(null)}>
            <div className={styles.sheetPanel} onClick={(e) => e.stopPropagation()}>
              <div className={styles.sheetHeader}>
                <span className={styles.sheetTitle}>
                  {editor.mode === "insert" ? tx("Insert Row") : tx("Edit Row")} — {schema.table}
                </span>
                <IconButton
                  icon="close"
                  title={tx("Close")}
                  aria-label={tx("Close")}
                  size="small"
                  onClick={() => setEditor(null)}
                />
              </div>

              {editorError && <div className={styles.errorBanner}>{editorError}</div>}

              <div className={styles.sheetBody}>
                {schema.columns.map((col) => {
                  const ro = isReadOnlyColumnType(col.dataType);
                  const isNull = !!editor.nulls[col.name];
                  const val = editor.values[col.name] ?? "";
                  const isJson = col.dataType.toUpperCase().includes("JSON");
                  const longField = isLongTextField(col, val);

                  return (
                    <div key={col.name} className={styles.fieldGroup}>
                      <div className={styles.fieldLabelRow}>
                        <span className={styles.fieldLabelLeft}>
                          {col.primaryKey && <Icon name="db-column-key" size={12} />}
                          <span>{col.name}</span>
                          <span className={styles.typeBadge}>{col.dataType}</span>
                        </span>

                        <div className={styles.fieldControls}>
                          {isJson && !isNull && !ro && (
                            <Button
                              variant="ghost"
                              size="small"
                              className={styles.snippetChip}
                              onClick={() => {
                                try {
                                  const formatted = JSON.stringify(JSON.parse(val), null, 2);
                                  setEditor((prev) =>
                                    prev ? { ...prev, values: { ...prev.values, [col.name]: formatted } } : prev,
                                  );
                                } catch {
                                  // keep raw text when invalid JSON
                                }
                              }}
                            >
                              {tx("Format JSON")}
                            </Button>
                          )}
                          {col.nullable && !ro && (
                            <label className={styles.nullToggle}>
                              <input
                                type="checkbox"
                                checked={isNull}
                                onChange={(e) => {
                                  const checked = e.target.checked;
                                  setEditor((prev) =>
                                    prev ? { ...prev, nulls: { ...prev.nulls, [col.name]: checked } } : prev,
                                  );
                                }}
                              />
                              <span>NULL</span>
                            </label>
                          )}
                        </div>
                      </div>

                      {ro ? (
                        <div className={styles.readonlyHint}>
                          {tx("Binary and vector columns cannot be edited in the form editor; use SQL Console instead.")}
                        </div>
                      ) : longField ? (
                        <textarea
                          className={styles.fieldTextarea}
                          disabled={isNull}
                          value={isNull ? "" : val}
                          placeholder={
                            col.defaultValue != null
                              ? `${tx("Leave blank to use default")}: ${col.defaultValue}`
                              : undefined
                          }
                          onChange={(e) => {
                            const nextVal = e.target.value;
                            setEditor((prev) =>
                              prev ? { ...prev, values: { ...prev.values, [col.name]: nextVal } } : prev,
                            );
                          }}
                        />
                      ) : (
                        <Input
                          disabled={isNull}
                          value={isNull ? "" : val}
                          placeholder={
                            col.defaultValue != null
                              ? `${tx("Leave blank to use default")}: ${col.defaultValue}`
                              : undefined
                          }
                          onChange={(e) => {
                            const nextVal = e.target.value;
                            setEditor((prev) =>
                              prev ? { ...prev, values: { ...prev.values, [col.name]: nextVal } } : prev,
                            );
                          }}
                        />
                      )}
                    </div>
                  );
                })}
              </div>

              <div className={styles.sheetFooter}>
                <Button variant="ghost" onClick={() => setEditor(null)}>
                  {tx("Cancel")}
                </Button>
                <Button variant="primary" disabled={savingRow} onClick={() => void handleSaveEditor()}>
                  {savingRow && <Spinner size={12} />}
                  {tx("Save")}
                </Button>
              </div>
            </div>
          </div>
        )}
      </div>

      {/* High-Risk Confirmation Dialog for Reset to New */}
      <Dialog
        open={resetModalOpen}
        onClose={() => {
          if (!resetting) setResetModalOpen(false);
        }}
        title={tx("Reset DuckDB to Fresh Install State")}
        width={540}
        footer={
          <div style={{ display: "flex", justifyContent: "flex-end", gap: "var(--space-2)" }}>
            <Button
              variant="secondary"
              data-autofocus
              disabled={resetting}
              onClick={() => setResetModalOpen(false)}
            >
              {tx("Cancel")}
            </Button>
            <Button
              variant="destructive"
              disabled={!resetAck || resetConfirmText.trim().toUpperCase() !== "RESET" || resetting}
              onClick={() => void handleConfirmResetToNew()}
            >
              {resetting ? tx("Resetting…") : tx("Confirm Reset to New")}
            </Button>
          </div>
        }
      >
        <div className={styles.resetModalBody}>
          <div className={styles.resetWarningBox}>
            <span className={styles.resetWarningIcon}>
              <Icon name="warning" size={16} />
            </span>
            <div className={styles.resetWarningContent}>
              <span className={styles.resetWarningTitle}>
                {tx("High-Risk Destructive Action — Cannot Be Undone")}
              </span>
              <span className={styles.resetWarningDesc}>
                {tx(
                  "This resets the selected built-in DuckDB database(s) back to ThoughtWorks' fresh-install state: all existing rows, WAL logs, and stale backups are removed, and empty initial tables are recreated.",
                )}
              </span>
            </div>
          </div>

          <div className={styles.resetScopeGroup} role="radiogroup" aria-label={tx("Reset scope")}>
            <label
              className={clsx(
                styles.resetScopeOption,
                resetScope === "current" && styles.resetScopeOptionActive,
              )}
            >
              <input
                type="radio"
                name="duckdb-reset-scope"
                checked={resetScope === "current"}
                onChange={() => setResetScope("current")}
              />
              <div className={styles.resetScopeText}>
                <span className={styles.resetScopeTitle}>
                  {tx("Current database only")}: {activeDbInfo?.name ?? selectedDb}
                </span>
                <span className={styles.resetScopeMeta}>
                  {formatBytes(activeDbInfo?.fileSizeBytes)} · {formatCount(activeDbInfo?.totalRows)} {tx("rows")}
                </span>
              </div>
            </label>

            <label
              className={clsx(
                styles.resetScopeOption,
                resetScope === "all" && styles.resetScopeOptionActive,
              )}
            >
              <input
                type="radio"
                name="duckdb-reset-scope"
                checked={resetScope === "all"}
                onChange={() => setResetScope("all")}
              />
              <div className={styles.resetScopeText}>
                <span className={styles.resetScopeTitle}>
                  {tx("All built-in DuckDB databases")} ({databases.length})
                </span>
                <span className={styles.resetScopeMeta}>
                  {databases.map((d) => d.id).join(", ")} ·{" "}
                  {formatBytes(databases.reduce((acc, d) => acc + (d.fileSizeBytes ?? 0), 0))}
                </span>
              </div>
            </label>
          </div>

          <ul className={styles.resetRiskList}>
            <li>{tx("Saved settings, configuration documents, and UI/window layout state will be cleared.")}</li>
            <li>{tx("Agent sessions, conversation histories, Shared Memory, and vectorized Agent Context will be erased.")}</li>
            <li>{tx("Knowledge Wiki pages, local history metadata, query/HTTP histories, and plugin data will be wiped.")}</li>
          </ul>

          {resetError && <div className={styles.errorBanner}>{resetError}</div>}

          <div className={styles.resetConfirmBox}>
            <label className={styles.nullToggle}>
              <input
                type="checkbox"
                checked={resetAck}
                onChange={(e) => setResetAck(e.target.checked)}
              />
              <span>
                {tx("I understand this will permanently erase stored data and cannot be undone.")}
              </span>
            </label>

            <span className={styles.resetConfirmLabel}>{tx("Type RESET to confirm")}</span>
            <Input
              value={resetConfirmText}
              placeholder="RESET"
              aria-label={tx("Type RESET to confirm")}
              onChange={(e) => setResetConfirmText(e.target.value)}
            />
          </div>
        </div>
      </Dialog>
    </Dialog>
  );
}

export function StoreInspectorOverlay() {
  const open = useStoreInspector((s) => s.open);
  const initialDb = useStoreInspector((s) => s.initialDb);
  const initialTable = useStoreInspector((s) => s.initialTable);
  const initialTab = useStoreInspector((s) => s.initialTab);
  return (
    <StoreInspectorDialog
      open={open}
      initialDb={initialDb}
      initialTable={initialTable}
      initialTab={initialTab}
      onClose={closeStoreInspector}
    />
  );
}
