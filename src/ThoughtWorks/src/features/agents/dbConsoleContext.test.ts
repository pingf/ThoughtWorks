import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { EditorState } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { useEditorRegistry, type TextEditorHandle } from "@/editor/api";
import { detailsKey, tablesKey, useDatabase } from "@/features/database/store";
import {
  activeDbConsole,
  buildDbConsoleContextBlock,
  extractReferencedTables,
  insertSqlIntoDbConsole,
  isSqlLanguage,
  selectDbAgentSource,
  setDbAgentContextEnabled,
  useDbAgentContext,
  withDbConsoleContext,
} from "./dbConsoleContext";

describe("DB Console <-> Agent context & SQL insertion", () => {
  let host: HTMLDivElement;
  let view: EditorView;

  beforeEach(() => {
    host = document.createElement("div");
    document.body.appendChild(host);
    view = new EditorView({
      parent: host,
      state: EditorState.create({
        doc: "SELECT * FROM public.flowcharts f JOIN users u ON f.user_id = u.id;\n-- second line",
        selection: { anchor: 10 }, // line 1
      }),
    });
    const handle = {
      ctx: { path: "/proj/.thoughtworks/consoles/console.sql" },
      view,
    } as unknown as TextEditorHandle;
    useEditorRegistry.setState({ editors: new Set([handle]), active: handle });
    useDatabase.setState({
      sources: [
        {
          id: "pg1",
          name: "localhost",
          driver: "postgres",
          database: "dishui",
          host: "127.0.0.1",
          port: 5432,
        } as never,
      ],
      consoles: { "/proj/.thoughtworks/consoles/console.sql": "pg1" },
      consoleSchemas: { "/proj/.thoughtworks/consoles/console.sql": "dishui.public" },
      tables: {
        [tablesKey("pg1", "dishui.public")]: {
          status: "ok",
          value: [
            { name: "flowcharts", kind: "table" },
            { name: "users", kind: "table" },
          ],
        },
      },
      details: {
        [detailsKey("pg1", "dishui.public", "flowcharts")]: {
          status: "ok",
          value: {
            columns: [
              { name: "id", dataType: "uuid", primaryKey: true, nullable: false, default: null },
              { name: "title", dataType: "text", primaryKey: false, nullable: true, default: null },
            ],
            indexes: [],
            foreignKeys: [
              {
                schema: "public",
                table: "flowcharts",
                columns: ["user_id"],
                refSchema: "public",
                refTable: "users",
                refColumns: ["id"],
              },
            ],
            triggers: [],
          },
        },
      },
    });
    useDbAgentContext.setState({ enabled: true, pinnedTables: {}, previewKey: null });
  });

  afterEach(() => {
    view.destroy();
    host.remove();
    useEditorRegistry.setState({ editors: new Set(), active: null });
    vi.restoreAllMocks();
  });

  it("extracts referenced tables and recognizes SQL fence languages", () => {
    expect(
      extractReferencedTables('SELECT * FROM "public"."orders" o LEFT JOIN `customers` c ON o.cid = c.id'),
    ).toEqual(["orders", "customers"]);
    expect(isSqlLanguage("sql")).toBe(true);
    expect(isSqlLanguage("postgresql")).toBe(true);
    expect(isSqlLanguage("typescript")).toBe(false);
  });

  it("builds <database_console_context> with active SQL, schema, columns, and foreign keys", async () => {
    const ctx = await buildDbConsoleContextBlock();
    expect(ctx).toContain("<database_console_context>");
    expect(ctx).toContain("Data Source: localhost (id: pg1, driver: postgres)");
    expect(ctx).toContain("Active Schema: dishui.public");
    expect(ctx).toContain("Console Cursor Line: 1");
    expect(ctx).toContain("SELECT * FROM public.flowcharts");
    expect(ctx).toContain("Table dishui.public.flowcharts: id uuid PK, title text");
    expect(ctx).toContain("Foreign Keys: user_id -> users(id)");

    const enriched = await withDbConsoleContext({ text: "帮我统计每个用户的流程图数量", images: [] } as never);
    expect(enriched.text).toContain("<database_console_context>");
    expect(enriched.text).toContain("帮我统计每个用户的流程图数量");

    const slash = await withDbConsoleContext({ text: "/compact", images: [] } as never);
    expect(slash.text).toBe("/compact");

    setDbAgentContextEnabled(false);
    expect(await buildDbConsoleContextBlock()).toBeNull();
  });

  it("inserts generated SQL on a new line below the current cursor in the active DB Console", () => {
    const ok = insertSqlIntoDbConsole("SELECT count(*) FROM flowcharts;");
    expect(ok).toBe(true);
    const lines = view.state.doc.toString().split("\n");
    expect(lines[0]).toBe("SELECT * FROM public.flowcharts f JOIN users u ON f.user_id = u.id;");
    expect(lines[1]).toBe("SELECT count(*) FROM flowcharts;");
    expect(lines[2]).toBe("-- second line");
    // Caret moves to the end of the inserted SQL on line 2.
    expect(view.state.doc.lineAt(view.state.selection.main.head).number).toBe(2);
  });

  it("ignores non-SQL files (e.g. .flow) even when a single data source exists, and supports explicit selection", async () => {
    const flowView = new EditorView({
      parent: host,
      state: EditorState.create({ doc: '{"canvases":{"root":{"nodes":[]}}}' }),
    });
    const flowHandle = {
      ctx: { path: "/proj/b.flow" },
      view: flowView,
    } as unknown as TextEditorHandle;
    useEditorRegistry.setState({ editors: new Set([flowHandle]), active: flowHandle });
    useDatabase.setState({ consoles: {} });

    expect(activeDbConsole()).toBeNull();

    setDbAgentContextEnabled(false);
    expect(await buildDbConsoleContextBlock()).toBeNull();

    // Selecting a source from the `+` menu attaches DB metadata without dumping b.flow JSON as SQL.
    selectDbAgentSource("pg1");
    const ctx = await buildDbConsoleContextBlock();
    expect(ctx).toContain("Data Source: localhost (id: pg1, driver: postgres)");
    expect(ctx).not.toContain("canvases");
    expect(ctx).not.toContain("Current Console SQL");

    flowView.destroy();
  });
});
