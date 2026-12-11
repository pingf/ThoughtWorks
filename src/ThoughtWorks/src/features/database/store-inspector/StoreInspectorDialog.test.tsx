import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import type {
  BuiltinCleanupResult,
  BuiltinCompactResult,
  BuiltinDbInfo,
  BuiltinDiagnosticReport,
  BuiltinQueryResult,
  BuiltinResetResult,
  BuiltinTableSchema,
  BuiltinTableSummary,
} from "@/bindings";
import { StoreInspectorDialog } from "./StoreInspectorDialog";

const mocks = vi.hoisted(() => ({
  databases: vi.fn<() => Promise<{ status: "ok"; data: BuiltinDbInfo[] }>>(),
  tables: vi.fn<(db: string) => Promise<{ status: "ok"; data: BuiltinTableSummary[] }>>(),
  schemaAll: vi.fn<(db: string) => Promise<{ status: "ok"; data: BuiltinTableSchema[] }>>(),
  describe: vi.fn<(db: string, table: string) => Promise<{ status: "ok"; data: BuiltinTableSchema }>>(),
  browse: vi.fn<
    (
      db: string,
      table: string,
      search: string | null,
      orderBy: string | null,
      desc: boolean,
      limit: number | null,
      offset: number | null,
    ) => Promise<{ status: "ok"; data: BuiltinQueryResult }>
  >(),
  insertRow: vi.fn(),
  updateRow: vi.fn(),
  deleteRows: vi.fn(),
  query: vi.fn(),
  checkpoint: vi.fn(),
  compact: vi.fn<(db: string, force: boolean) => Promise<{ status: "ok"; data: BuiltinCompactResult }>>(),
  diagnose: vi.fn<() => Promise<{ status: "ok"; data: BuiltinDiagnosticReport }>>(),
  cleanup: vi.fn<
    (targetIds: string[], compactAfter: boolean) => Promise<{ status: "ok"; data: BuiltinCleanupResult }>
  >(),
  resetToNew: vi.fn<(db: string) => Promise<{ status: "ok"; data: BuiltinResetResult }>>(),
}));

vi.mock("@/platform/ipc", () => ({
  call: async <T,>(p: Promise<{ status: "ok"; data: T } | { status: "error"; error: unknown }>): Promise<T> => {
    const res = await p;
    if (res.status === "error") throw res.error;
    return res.data;
  },
  commands: {
    storeInspectorDatabases: () => mocks.databases(),
    storeInspectorTables: (db: string) => mocks.tables(db),
    storeInspectorSchemaAll: (db: string) => mocks.schemaAll(db),
    storeInspectorDescribe: (db: string, table: string) => mocks.describe(db, table),
    storeInspectorBrowse: (
      db: string,
      table: string,
      search: string | null,
      orderBy: string | null,
      desc: boolean,
      limit: number | null,
      offset: number | null,
    ) => mocks.browse(db, table, search, orderBy, desc, limit, offset),
    storeInspectorInsertRow: (...args: unknown[]) => mocks.insertRow(...args),
    storeInspectorUpdateRow: (...args: unknown[]) => mocks.updateRow(...args),
    storeInspectorDeleteRows: (...args: unknown[]) => mocks.deleteRows(...args),
    storeInspectorQuery: (...args: unknown[]) => mocks.query(...args),
    storeInspectorCheckpoint: (...args: unknown[]) => mocks.checkpoint(...args),
    storeInspectorCompact: (db: string, force: boolean) => mocks.compact(db, force),
    storeInspectorDiagnose: () => mocks.diagnose(),
    storeInspectorCleanup: (targetIds: string[], compactAfter: boolean) =>
      mocks.cleanup(targetIds, compactAfter),
    storeInspectorResetToNew: (db: string) => mocks.resetToNew(db),
  },
}));

const sampleDbs: BuiltinDbInfo[] = [
  {
    id: "app",
    name: "Thought App (thoughtworks.duckdb)",
    path: "/tmp/thoughtworks.duckdb",
    fileSizeBytes: 600_000_000,
    version: "v2.0.1",
    schema: 10,
    readOnly: false,
    fts: false,
    vss: false,
    tableCount: 2,
    totalRows: 5,
    totalBlocks: 2000,
    usedBlocks: 400,
    freeBlocks: 1600,
  },
];

const sampleTables: BuiltinTableSummary[] = [
  {
    name: "agent_memory",
    module: "Shared Memory",
    rowCount: 2,
    columnCount: 3,
    primaryKeys: ["project_key", "key"],
  },
  {
    name: "app_state",
    module: "App & UI State",
    rowCount: 3,
    columnCount: 2,
    primaryKeys: ["key"],
  },
];

const memorySchema: BuiltinTableSchema = {
  table: "agent_memory",
  module: "Shared Memory",
  rowCount: 2,
  columns: [
    { name: "project_key", dataType: "VARCHAR", nullable: false, defaultValue: null, primaryKey: true },
    { name: "key", dataType: "VARCHAR", nullable: false, defaultValue: null, primaryKey: true },
    { name: "content", dataType: "VARCHAR", nullable: false, defaultValue: null, primaryKey: false },
  ],
  indexes: [
    { name: "idx_mem_updated", unique: false, sql: "CREATE INDEX idx_mem_updated ON agent_memory (key)" },
  ],
  ddl: "CREATE TABLE agent_memory(project_key VARCHAR, key VARCHAR, content VARCHAR, PRIMARY KEY(project_key, key));",
};

const memoryRows: BuiltinQueryResult = {
  columns: ["project_key", "key", "content"],
  columnTypes: ["VARCHAR", "VARCHAR", "VARCHAR"],
  rows: [
    ["__global__", "ui_framework", "React + DishUI"],
    ["proj-a", "theme", "Paper Scale"],
  ],
  rowIds: [0, 1],
  rowCount: 2,
  totalRows: 2,
  affectedRows: null,
  truncated: false,
  elapsedMs: 1.2,
  isReadOnlyQuery: true,
};

const sampleDiagnosis: BuiltinDiagnosticReport = {
  checkedAtMs: 1_700_000_000_000,
  totalDiskBytes: 1_050_000_000,
  reclaimableEstimateBytes: 930_000_000,
  databases: [
    {
      info: sampleDbs[0]!,
      walSizeBytes: 24_000_000,
      fragmentationRatio: 0.8,
      estimatedDeadBytes: 480_000_000,
      status: "critical",
      recommendCompact: true,
      topTables: [
        { name: "agent_entry", module: "Agent Sessions", rowCount: 1200, estimatedBytes: 80_000_000, cleanable: false },
      ],
      issues: [
        {
          id: "frag:app",
          severity: "critical",
          title: "High block fragmentation (80%)",
          detail: "1600 of 2000 blocks are free.",
          actionKind: "compact",
        },
      ],
    },
  ],
  cleanupTargets: [
    {
      id: "artifact:data:thoughtworks.duckdb.bak-9",
      kind: "artifact_file",
      dbId: null,
      table: null,
      label: "thoughtworks.duckdb.bak-9",
      detail: "/tmp/thoughtworks.duckdb.bak-9",
      estimatedBytes: 450_000_000,
      rowCount: null,
      safeRecommended: true,
    },
    {
      id: "archived_sessions:app",
      kind: "archived_sessions",
      dbId: "app",
      table: "agent_entry",
      label: "app · archived agent sessions",
      detail: "3 archived session(s), 42 entry row(s)",
      estimatedBytes: 12_000_000,
      rowCount: 42,
      safeRecommended: false,
    },
  ],
};

beforeEach(() => {
  vi.clearAllMocks();
  mocks.databases.mockResolvedValue({ status: "ok", data: sampleDbs });
  mocks.tables.mockResolvedValue({ status: "ok", data: sampleTables });
  mocks.schemaAll.mockResolvedValue({ status: "ok", data: [memorySchema] });
  mocks.describe.mockResolvedValue({ status: "ok", data: memorySchema });
  mocks.browse.mockResolvedValue({ status: "ok", data: memoryRows });
  mocks.insertRow.mockResolvedValue({ status: "ok", data: 1 });
  mocks.updateRow.mockResolvedValue({ status: "ok", data: 1 });
  mocks.deleteRows.mockResolvedValue({ status: "ok", data: 1 });
  mocks.query.mockResolvedValue({
    status: "ok",
    data: {
      columns: ["total"],
      columnTypes: ["BIGINT"],
      rows: [["42"]],
      rowIds: [],
      rowCount: 1,
      totalRows: null,
      affectedRows: null,
      truncated: false,
      elapsedMs: 0.7,
      isReadOnlyQuery: true,
    },
  });
  mocks.checkpoint.mockResolvedValue({ status: "ok", data: sampleDbs[0]! });
  mocks.diagnose.mockResolvedValue({ status: "ok", data: sampleDiagnosis });
  mocks.compact.mockResolvedValue({
    status: "ok",
    data: {
      dbId: "app",
      beforeBytes: 600_000_000,
      afterBytes: 45_000_000,
      savedBytes: 555_000_000,
      compacted: true,
      info: { ...sampleDbs[0]!, fileSizeBytes: 45_000_000, freeBlocks: 0 },
    },
  });
  mocks.cleanup.mockResolvedValue({
    status: "ok",
    data: {
      deletedItems: 1,
      deletedRows: 0,
      freedBytes: 450_000_000,
      compactedDbs: [],
      touchedMemory: false,
    },
  });
  mocks.resetToNew.mockResolvedValue({
    status: "ok",
    data: {
      resetDbs: ["app"],
      beforeBytes: 600_000_000,
      afterBytes: 1_800_000,
      freedBytes: 598_200_000,
      databases: [{ ...sampleDbs[0]!, fileSizeBytes: 1_800_000, totalRows: 10, freeBlocks: 0 }],
    },
  });
});

afterEach(() => {
  cleanup();
});

describe("StoreInspectorDialog", () => {
  it("groups tables by module and renders rows in reused DataView grid", async () => {
    render(<StoreInspectorDialog open onClose={vi.fn()} />);

    expect(await screen.findByText("Thought App (thoughtworks.duckdb)")).toBeTruthy();
    expect(await screen.findAllByText("Shared Memory")).toBeTruthy();
    expect(screen.getByText("App & UI State")).toBeTruthy();
    expect(await screen.findByText("React + DishUI")).toBeTruthy();
    expect(screen.getByText("Paper Scale")).toBeTruthy();
  });

  it("displays schema columns, indexes, and CodePreview DDL in Schema & Structure tab", async () => {
    render(<StoreInspectorDialog open onClose={vi.fn()} />);
    await screen.findByText("React + DishUI");

    fireEvent.click(screen.getByRole("tab", { name: /Schema & Structure/i }));

    expect(await screen.findByText("idx_mem_updated")).toBeTruthy();
    expect(screen.getAllByText("PK").length).toBe(2);
    expect(screen.getByLabelText("Raw DDL").textContent).toContain("CREATE TABLE agent_memory");
  });

  it("supports inserting a row via the Row Editor sheet", async () => {
    render(<StoreInspectorDialog open onClose={vi.fn()} />);
    await screen.findByText("React + DishUI");

    fireEvent.click(screen.getByRole("button", { name: /Insert Row/i }));
    const sheetInputs = Array.from(document.querySelectorAll("input")).filter(
      (el) => el.type !== "checkbox" && !el.placeholder.includes("Filter"),
    );
    const textareas = document.querySelectorAll("textarea");
    fireEvent.change(sheetInputs[0]!, { target: { value: "__global__" } });
    fireEvent.change(sheetInputs[1]!, { target: { value: "new_key" } });
    fireEvent.change(textareas[0]!, { target: { value: "new value" } });
    fireEvent.click(screen.getByRole("button", { name: /^Save$/i }));

    await waitFor(() => {
      expect(mocks.insertRow).toHaveBeenCalledWith("app", "agent_memory", [
        { column: "project_key", value: "__global__" },
        { column: "key", value: "new_key" },
        { column: "content", value: "new value" },
      ]);
    });
  });

  it("runs custom SQL through CodeMirror SQL Console and displays results in DataView", async () => {
    render(<StoreInspectorDialog open onClose={vi.fn()} />);
    await screen.findByText("React + DishUI");

    fireEvent.click(screen.getByRole("tab", { name: /SQL Console/i }));
    fireEvent.click(screen.getByRole("button", { name: /Run SQL/i }));

    await waitFor(() => {
      expect(mocks.query).toHaveBeenCalled();
    });
    expect(await screen.findByText("42")).toBeTruthy();
  });

  it("diagnoses storage, triggers live compaction, and deletes selected cleanup targets", async () => {
    render(<StoreInspectorDialog open onClose={vi.fn()} />);
    await screen.findByText("React + DishUI");

    fireEvent.click(screen.getByRole("tab", { name: /Diagnostics/i }));
    expect(await screen.findByText("High block fragmentation (80%)")).toBeTruthy();
    expect(screen.getByText("thoughtworks.duckdb.bak-9")).toBeTruthy();

    // 1. Live Compact Now
    fireEvent.click(screen.getByRole("button", { name: /Compact Now/i }));
    await waitFor(() => {
      expect(mocks.compact).toHaveBeenCalledWith("app", true);
    });

    // 2. Selective Delete (safe item pre-checked -> 2-step confirm)
    fireEvent.click(screen.getByRole("button", { name: /Delete Selected/i }));
    fireEvent.click(screen.getByRole("button", { name: /Confirm Delete/i }));
    await waitFor(() => {
      expect(mocks.cleanup).toHaveBeenCalledWith(["artifact:data:thoughtworks.duckdb.bak-9"], true);
    });
  });

  it("opens risk confirmation dialog for Reset to New and requires acknowledgment + typing RESET", async () => {
    render(<StoreInspectorDialog open onClose={vi.fn()} />);
    await screen.findByText("React + DishUI");

    fireEvent.click(screen.getByRole("button", { name: /Reset to New/i }));
    expect(await screen.findByText(/High-Risk Destructive Action/i)).toBeTruthy();

    const confirmBtn = screen.getByRole("button", { name: /Confirm Reset to New/i }) as HTMLButtonElement;
    expect(confirmBtn.disabled).toBe(true);

    // Acknowledgment alone is not enough
    fireEvent.click(screen.getByLabelText(/permanently erase stored data/i));
    expect(confirmBtn.disabled).toBe(true);

    // Typing RESET unlocks confirmation
    fireEvent.change(screen.getByLabelText(/Type RESET to confirm/i), { target: { value: "RESET" } });
    expect(confirmBtn.disabled).toBe(false);

    // Switch scope to All built-in DuckDB databases and confirm
    fireEvent.click(screen.getByLabelText(/All built-in DuckDB databases/i));
    fireEvent.click(confirmBtn);

    await waitFor(() => {
      expect(mocks.resetToNew).toHaveBeenCalledWith("all");
    });
  });
});
