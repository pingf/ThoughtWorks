import assert from "node:assert/strict";
import { test } from "node:test";
import { readFileSync } from "node:fs";
import {
  Channel,
  COMMANDS,
  COMMANDS_BY_CMD,
  commandMeta,
  commands,
  createDbVendors,
  DB_VENDORS,
  encodeArgs,
  IDE_EVENT_TYPES,
  isChannel,
  jdbcUrl,
  logQuery,
  LOG_PAGE,
  vendorOf,
  vendorPreset,
} from "../src/index.ts";

const camel = /^[a-z][a-zA-Z0-9]*$/;
const snake = /^[a-z][a-z0-9_]*$/;
const toSnake = (s: string) => s.replace(/[A-Z]/g, (c) => `_${c.toLowerCase()}`);

test("COMMANDS covers every command function, names follow the conventions", () => {
  assert.equal(COMMANDS.length, Object.keys(commands).length);
  for (const c of COMMANDS) {
    assert.match(c.cmd, snake);
    assert.equal(c.cmd, toSnake(c.name), `${c.name} ↔ ${c.cmd}`);
    for (const p of c.params) assert.match(p, camel, `${c.cmd}: ${p}`);
    assert.equal(c.streaming, c.channels.length > 0);
    assert.equal(c.cancellable, c.params.includes("request"));
    assert.equal(COMMANDS_BY_CMD.get(c.cmd), c);
    assert.equal(commandMeta(commands[c.name as keyof typeof commands]), commandMeta(commands[c.name as keyof typeof commands]));
  }
  assert.equal(new Set(COMMANDS.map((c) => c.cmd)).size, COMMANDS.length);
});

test("each function's arity matches its parameter list", () => {
  for (const c of COMMANDS) {
    const f = commands[c.name as keyof typeof commands];
    const meta = commandMeta(f)!;
    assert.deepEqual(meta.params, c.params);
    assert.equal(f.length, 0, "rest parameters: arity is declared by metadata only");
  }
});

/**
 * The ThoughtWorks contract (from `src/ThoughtWorks/src/bindings.ts`): name →
 * [cmd, params, fallible]. Checked against `bindings.ts` directly and against
 * this table always.
 */
const CONTRACT: Record<string, [string, string[], boolean]> = {
  appInfo: ["app_info", [], false],
  openProject: ["open_project", ["path"], true],
  projectCurrent: ["project_current", [], false],
  closeProject: ["close_project", [], false],
  settingsGet: ["settings_get", [], false],
  cancelRequest: ["cancel_request", ["id"], false],
  cancelTask: ["cancel_task", ["id"], false],
  logFrontend: ["log_frontend", ["level", "message"], false],
  fsReadDir: ["fs_read_dir", ["path"], true],
  fsCreateFile: ["fs_create_file", ["path"], true],
  fsCreateDir: ["fs_create_dir", ["path"], true],
  fsRename: ["fs_rename", ["from", "to"], true],
  fsDelete: ["fs_delete", ["path"], true],
  fsReadText: ["fs_read_text", ["path"], true],
  docOpen: ["doc_open", ["path"], true],
  docClose: ["doc_close", ["doc"], true],
  docEdit: ["doc_edit", ["doc", "baseVersion", "changes"], true],
  docSave: ["doc_save", ["doc"], true],
  docSnapshot: ["doc_snapshot", ["doc"], true],
  vcsRoots: ["vcs_roots", [], true],
  vcsBranchInfo: ["vcs_branch_info", ["repo"], true],
  vcsLog: ["vcs_log", ["repo", "query"], true],
  vcsCommitFiles: ["vcs_commit_files", ["repo", "commit"], true],
  vcsBranches: ["vcs_branches", ["repo"], true],
  vcsConfigGet: ["vcs_config_get", ["repo", "key"], true],
  vcsTags: ["vcs_tags", ["repo"], true],
  dbSources: ["db_sources", [], true],
  dbSaveSources: ["db_save_sources", ["sources"], true],
  dbTest: ["db_test", ["source", "password", "sshSecret"], true],
  dbConnect: ["db_connect", ["id"], true],
  dbDisconnect: ["db_disconnect", ["id", "wholeSource"], true],
  searchStart: ["search_start", ["request", "query", "onEvent"], true],
};

test("commands match the ThoughtWorks contract table", () => {
  assert.deepEqual(Object.keys(commands).sort(), Object.keys(CONTRACT).sort());
  for (const c of COMMANDS) {
    const [cmd, params, fallible] = CONTRACT[c.name]!;
    assert.deepEqual([c.cmd, [...c.params], c.fallible], [cmd, params, fallible], c.name);
  }
  assert.deepEqual(COMMANDS_BY_CMD.get("search_start")!.channels, ["onEvent"]);
});

test("commands match src/ThoughtWorks/src/bindings.ts", () => {
  const source = readFileSync(new URL("../../../ThoughtWorks/src/bindings.ts", import.meta.url), "utf8");
  // One entry per command: from `\t<name>: (` up to the next entry (signatures can span lines).
  const body = source.slice(source.indexOf("export const commands = {"), source.indexOf("\n};", source.indexOf("export const commands = {")));
  const entries = new Map<string, string>();
  const starts = [...body.matchAll(/\n\t(\w+): \(/g)];
  starts.forEach((m, i) => entries.set(m[1]!, body.slice(m.index, starts[i + 1]?.index ?? body.length)));
  for (const c of COMMANDS) {
    const line = entries.get(c.name);
    assert.ok(line, `${c.name} missing from bindings.ts`);
    assert.ok(line.includes(`("${c.cmd}"`), `${c.name}: command name`);
    assert.equal(line.includes("typedError<"), c.fallible, `${c.name}: fallible`);
    const sig = /^\n\t\w+: \(([^)]*)\)/.exec(line)![1]!;
    const names = sig ? sig.split(/,\s*(?=\w+:)/).map((p) => p.split(":")[0]!.trim()) : [];
    assert.deepEqual(names, [...c.params], `${c.name}: parameters`);
  }
});

test("IDE_EVENT_TYPES has the OpenIDEA event names", () => {
  for (const t of ["fsChanged", "docPatched", "docDirty", "docLanguage", "diagnostics", "vcsChanged"]) {
    assert.ok((IDE_EVENT_TYPES as readonly string[]).includes(t), t);
  }
});

test("encodeArgs replaces top-level channels by {$channel}", () => {
  const ch = new Channel<number>();
  assert.equal(isChannel(ch), true);
  const { args, channels } = encodeArgs({ request: 1, onEvent: ch, query: { nested: true } });
  assert.deepEqual(args, { request: 1, onEvent: { $channel: ch.id }, query: { nested: true } });
  assert.equal(channels.get(ch.id), ch);
  const custom = encodeArgs({ a: ch }, () => 42);
  assert.deepEqual(custom.args, { a: { $channel: 42 } });
  assert.deepEqual(encodeArgs(undefined).args, undefined);
});

test("isChannel recognises Tauri channels by their __CHANNEL__ serialization", () => {
  const tauriLike = { id: 3, onmessage: () => {}, toJSON: () => "__CHANNEL__:3" };
  assert.equal(isChannel(tauriLike), true);
  assert.equal(isChannel({ id: 3, onmessage: () => {} }), false);
});

test("DB_VENDORS: 22 entries matching ThoughtWorks drivers and presets", () => {
  assert.equal(DB_VENDORS.length, 22);
  assert.equal(new Set(DB_VENDORS.map((v) => v.id)).size, 22);
  const byId = Object.fromEntries(DB_VENDORS.map((v) => [v.id, v]));
  assert.deepEqual(byId.redshift, { id: "redshift", label: "Amazon Redshift", driver: "postgres", defaultPort: 5439, jdbcScheme: "redshift", ssl: "require" });
  assert.equal(byId.sqlite!.defaultPort, null);
  assert.equal(byId.cockroachdb!.defaultPort, 26257);
  assert.equal(byId.oceanbase!.defaultPort, 2881);
  assert.equal(byId.tidb!.defaultPort, 4000);
  assert.equal(byId.yugabytedb!.defaultPort, 5433);
  assert.equal(byId.clickhouse!.defaultPort, 8123);
  assert.equal(byId.oracle!.defaultPort, 1521);
  assert.equal(byId.snowflake!.defaultPort, 443);
  assert.equal(byId.jdbc!.defaultPort, null);
  assert.equal(byId.sqlServer!.jdbcScheme, "sqlserver");
  assert.deepEqual(
    DB_VENDORS.filter((v) => v.ssl).map((v) => v.id),
    ["redshift", "neon", "supabase"],
  );
  for (const d of ["sqlite", "postgres", "mysql", "sqlServer", "clickhouse", "oracle", "snowflake", "jdbc"]) {
    assert.ok(byId[d], `driver entry ${d}`);
  }
  assert.notEqual(createDbVendors(), createDbVendors());
});

test("vendorPreset / vendorOf / jdbcUrl", () => {
  assert.deepEqual(vendorPreset("postgres"), { driver: "postgres", vendor: "", port: 5432 });
  assert.deepEqual(vendorPreset("neon"), { driver: "postgres", vendor: "neon", port: 5432, ssl: "require" });
  assert.deepEqual(vendorPreset("sqlite"), { driver: "sqlite", vendor: "", port: null });
  assert.deepEqual(vendorPreset("oracle"), { driver: "oracle", vendor: "", port: 1521 });
  assert.throws(() => vendorPreset("unknown-vendor"));
  assert.equal(vendorOf({ driver: "mysql", vendor: "tidb" }).id, "tidb");
  assert.equal(vendorOf({ driver: "postgres", vendor: "tidb" }).id, "postgres", "preset must fit the driver");
  assert.equal(vendorOf({ driver: "jdbc", vendor: "duckdb" }).id, "duckdb");
  assert.equal(vendorOf({}).id, "sqlite");
  assert.equal(jdbcUrl({ driver: "postgres", vendor: "cockroachdb", host: "db", database: "app" }), "jdbc:postgresql://db:26257/app");
  assert.equal(jdbcUrl({ driver: "mysql", host: "::1", port: 3307 }), "jdbc:mysql://[::1]:3307");
  assert.equal(jdbcUrl({ driver: "sqlite", file: "/tmp/a.db" }), "jdbc:sqlite:/tmp/a.db");
  assert.equal(jdbcUrl({ driver: "jdbc", url: "jdbc:duckdb:/tmp/a.duckdb" }), "jdbc:duckdb:/tmp/a.duckdb");
});

test("logQuery fills defaults and keeps given fields", () => {
  assert.deepEqual(logQuery(), { branch: null, path: null, author: null, text: null, skip: 0, limit: LOG_PAGE });
  assert.deepEqual(logQuery({ branch: "HEAD", range: "@{u}..HEAD", limit: 0, text: undefined }), {
    branch: "HEAD",
    path: null,
    author: null,
    text: null,
    skip: 0,
    limit: 0,
    range: "@{u}..HEAD",
  });
});
