import { describe, expect, it } from "vitest";
import type { DbCompletion, SqlStatement } from "@/platform/ipc";
import {
  extractPgConsoleStatements,
  isPgMetaCommandLine,
  maskPgMetaCommandLines,
  parsePgMetaCommand,
  pgCommandCompletion,
  translatePgMetaCommand,
} from "./pgCommands";

const MODEL: DbCompletion = {
  defaultSchema: "public",
  tables: [
    { schema: "public", name: "users", kind: "table", columns: [] },
    { schema: "public", name: "flowcharts", kind: "table", columns: [] },
    { schema: "public", name: "active_users", kind: "view", columns: [] },
    { schema: "analytics", name: "daily_stats", kind: "materializedView", columns: [] },
    { schema: "audit", name: "events", kind: "table", columns: [] },
  ],
  foreignKeys: [],
};

describe("PostgreSQL meta-commands (\\ and /)", () => {
  it("recognizes \\ and / meta-command lines while ignoring SQL and block comments", () => {
    expect(isPgMetaCommandLine("\\dt")).toBe(true);
    expect(isPgMetaCommandLine("/dt")).toBe(true);
    expect(isPgMetaCommandLine("  /d+ public.users;")).toBe(true);
    expect(isPgMetaCommandLine("\\?")).toBe(true);
    expect(isPgMetaCommandLine("/?")).toBe(true);
    expect(isPgMetaCommandLine("/* comment */")).toBe(false);
    expect(isPgMetaCommandLine("SELECT 10 / 2;")).toBe(false);
    expect(isPgMetaCommandLine("// not a pg command")).toBe(false);
  });

  it("translates \\dt, /dt, \\d, \\l, \\dn, \\du, \\dx, \\conninfo, \\c, and \\?", () => {
    const dt = translatePgMetaCommand(parsePgMetaCommand("/dt")!);
    expect(dt.kind).toBe("sql");
    if (dt.kind === "sql") {
      expect(dt.sql).toContain("c.relkind IN ('r', 'p')");
      expect(dt.sql).toContain("pg_catalog.pg_class");
    }

    const dtPlus = translatePgMetaCommand(parsePgMetaCommand("\\dt+ public.user*")!);
    expect(dtPlus.kind).toBe("sql");
    if (dtPlus.kind === "sql") {
      expect(dtPlus.sql).toContain("pg_size_pretty");
      expect(dtPlus.sql).toContain("n.nspname = 'public'");
      expect(dtPlus.sql).toContain("c.relname LIKE 'user%'");
    }

    const desc = translatePgMetaCommand(parsePgMetaCommand("/d+ flowcharts")!);
    expect(desc.kind).toBe("sql");
    if (desc.kind === "sql") {
      expect(desc.sql).toContain("pg_catalog.pg_attribute");
      expect(desc.sql).toContain("c.relname = 'flowcharts'");
      expect(desc.sql).toContain("col_description");
    }

    const listAll = translatePgMetaCommand(parsePgMetaCommand("\\d")!);
    expect(listAll.kind).toBe("sql");
    if (listAll.kind === "sql") {
      expect(listAll.sql).toContain("c.relkind IN ('r', 'p', 'v', 'm', 'S', 'f')");
    }

    expect(translatePgMetaCommand(parsePgMetaCommand("/l")!).kind).toBe("sql");
    expect(translatePgMetaCommand(parsePgMetaCommand("\\dn+")!).kind).toBe("sql");
    expect(translatePgMetaCommand(parsePgMetaCommand("/du")!).kind).toBe("sql");
    expect(translatePgMetaCommand(parsePgMetaCommand("\\dx")!).kind).toBe("sql");
    expect(translatePgMetaCommand(parsePgMetaCommand("/conninfo")!).kind).toBe("sql");

    const sw = translatePgMetaCommand(parsePgMetaCommand("/c audit")!);
    expect(sw).toMatchObject({ kind: "local", switchSchema: "audit" });

    const help = translatePgMetaCommand(parsePgMetaCommand("/?")!);
    expect(help.kind).toBe("local");
    if (help.kind === "local") {
      expect(help.result?.columns.map((c) => c.name)).toEqual(["Command", "Slash Alias", "Arguments", "Description"]);
      expect(help.result?.rows.length).toBeGreaterThan(20);
    }

    const unknown = translatePgMetaCommand(parsePgMetaCommand("/doesnotexist")!);
    expect(unknown.kind).toBe("error");
  });

  it("masks meta-command lines with spaces while preserving exact offsets", () => {
    const doc = "/dt\nSELECT * FROM users;\n\\d+ users";
    const masked = maskPgMetaCommandLines(doc);
    expect(masked.length).toBe(doc.length);
    expect(masked).toBe("   \nSELECT * FROM users;\n         ");
  });

  it("extracts standalone meta-commands and mixed scripts in order", async () => {
    const doc = "/dt\nSELECT 1;\n\\d users";
    const fakeSplit = async (masked: string, from: number, to: number): Promise<SqlStatement[]> => {
      const slice = masked.slice(from, to).trim();
      if (!slice) return [];
      const idx = masked.indexOf(slice, from);
      return [{ from: idx, to: idx + slice.length, text: slice }];
    };

    // Caret on line 1 (`/dt`)
    const one = await extractPgConsoleStatements(doc, 2, 2, fakeSplit);
    expect(one).toEqual([{ from: 0, to: 3, text: "/dt" }]);

    // Whole script
    const all = await extractPgConsoleStatements(doc, 0, doc.length, fakeSplit);
    expect(all.map((s) => s.text)).toEqual(["/dt", "SELECT 1;", "\\d users"]);
  });

  it("provides autocompletion for both \\ and / commands and object arguments", () => {
    // Prefix `/`
    const slash = pgCommandCompletion("/d", 2, MODEL);
    expect(slash).not.toBeNull();
    expect(slash!.from).toBe(0);
    expect(slash!.options.some((o) => o.label === "/dt")).toBe(true);
    expect(slash!.options.some((o) => o.label === "/d+")).toBe(true);
    expect(slash!.options.some((o) => o.label === "/dn")).toBe(true);

    // Prefix `\`
    const backslash = pgCommandCompletion("\\dt", 3, MODEL);
    expect(backslash).not.toBeNull();
    expect(backslash!.options.map((o) => o.label)).toContain("\\dt");
    expect(backslash!.options.map((o) => o.label)).toContain("\\dt+");

    // Table argument completion after `/d `
    const tableArg = pgCommandCompletion("/d fl", 5, MODEL);
    expect(tableArg).not.toBeNull();
    expect(tableArg!.from).toBe(3);
    expect(tableArg!.options.map((o) => o.label)).toContain("flowcharts");

    // Qualified schema.table completion after `\dt audit.`
    const qualArg = pgCommandCompletion("\\dt audit.", 10, MODEL);
    expect(qualArg).not.toBeNull();
    expect(qualArg!.options.map((o) => o.label)).toEqual(["audit.events"]);

    // View-only completion after `/dv `
    const viewArg = pgCommandCompletion("/dv ", 4, MODEL);
    expect(viewArg).not.toBeNull();
    expect(viewArg!.options.map((o) => o.label)).toContain("active_users");
    expect(viewArg!.options.map((o) => o.label)).not.toContain("users");

    // Schema completion after `\c `
    const schemaArg = pgCommandCompletion("\\c ", 3, MODEL);
    expect(schemaArg).not.toBeNull();
    expect(schemaArg!.options.map((o) => o.label)).toEqual(["public", "analytics", "audit"]);
  });
});
