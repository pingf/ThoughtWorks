// @vitest-environment node
import { afterEach, describe, expect, it, vi } from "vitest";
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import {
  SDK_WIT,
  SNAPSHOT,
  apiVersion,
  cargoVersion,
  checkReleaseSnapshot,
  parseVersion,
  prepareRelease,
  setCargoVersion,
  setJsonVersion,
  syncApiSnapshot,
} from "./release-prepare.ts";

const dirs: string[] = [];
afterEach(() => dirs.splice(0).forEach((dir) => rmSync(dir, { recursive: true, force: true })));
const checkout = fileURLToPath(new URL("..", import.meta.url));
const repoRoot = fileURLToPath(new URL("../../..", import.meta.url));
const pkg = (version: string) => `package openidea:plugin@${version};\n`;

function put(root: string, path: string, text: string): void {
  mkdirSync(dirname(join(root, path)), { recursive: true });
  writeFileSync(join(root, path), text);
}

function repo(
  wit: Record<string, string> = { "plugin.wit": pkg("1.4.0"), "types.wit": pkg("1.4.0") },
  snapshot: Record<string, string> = { "plugin.wit": pkg("1.3.0"), "types.wit": pkg("1.3.0") },
): string {
  const root = mkdtempSync(join(tmpdir(), "release-prepare-"));
  dirs.push(root);
  for (const [dir, files] of [
    ["wit", wit],
    [SDK_WIT, wit],
    [SNAPSHOT, snapshot],
  ] as const) {
    mkdirSync(join(root, dir), { recursive: true });
    for (const [name, text] of Object.entries(files)) put(root, `${dir}/${name}`, text);
  }
  put(root, "Cargo.toml", '[workspace.package]\nversion = "0.1.0"\n');
  put(root, "package.json", '{"name":"thoughtworks","version":"0.1.0"}\n');
  put(root, "src-tauri/tauri.conf.json", '{"productName":"ThoughtWorks","version":"0.1.0"}\n');
  put(root, "Cargo.lock", "# fixture lockfile\nversion = 4\n");
  return root;
}

/** Includes mtimes: a rejected preflight must not even rewrite identical contents. */
function files(root: string, path = ""): Record<string, { bytes: string; mtime: number }> {
  const out: Record<string, { bytes: string; mtime: number }> = {};
  for (const entry of readdirSync(join(root, path), { withFileTypes: true })) {
    const name = join(path, entry.name);
    if (entry.isDirectory()) Object.assign(out, files(root, name));
    else
      out[name] = {
        bytes: readFileSync(join(root, name)).toString("base64"),
        mtime: statSync(join(root, name)).mtimeMs,
      };
  }
  return out;
}

function contents(root: string): Record<string, string> {
  return Object.fromEntries(Object.entries(files(root)).map(([path, file]) => [path, file.bytes]));
}

describe("versions", () => {
  it("accepts x.y.z with or without a leading v", () => {
    expect(parseVersion("0.1.38")).toBe("0.1.38");
    expect(parseVersion("v0.1.38")).toBe("0.1.38");
  });

  it.each([undefined, "", "0.1", "01.2.3", "1.02.3", "1.2.03", "1.2.3-rc.1", "1.2.3+build", " 1.2.3", "1.2.3\n"])(
    "rejects malformed release version %s",
    (version) => expect(() => parseVersion(version)).toThrow(),
  );

  it("changes only the workspace version in Cargo.toml", () => {
    const toml = [
      "[workspace]",
      'members = ["crates/*"]',
      "",
      "[workspace.package]",
      'authors = ["a"]',
      'version = "0.1.37"',
      'edition = "2024"',
      "",
      "[workspace.dependencies]",
      'foo = { version = "0.1.37" }',
      "",
    ].join("\n");
    expect(cargoVersion(toml)).toBe("0.1.37");
    const next = setCargoVersion(toml, "0.1.38");
    expect(cargoVersion(next)).toBe("0.1.38");
    expect(next).toContain('foo = { version = "0.1.37" }');
    expect(next.split("\n")).toHaveLength(toml.split("\n").length);
  });

  it("keeps JSON formatting and replaces only the top-level version", () => {
    const json = '{\n  "name": "thoughtworks",\n  "version": "0.1.37",\n  "private": true\n}\n';
    expect(setJsonVersion(json, "0.1.38")).toBe(json.replace("0.1.37", "0.1.38"));
    const compact = '{"nested":{"version":"0.1.37"},"version":"0.1.37"}';
    expect(setJsonVersion(compact, "0.1.38")).toBe('{"nested":{"version":"0.1.37"},"version":"0.1.38"}');
    expect(() => setJsonVersion('{"version":"0.1.0","version":"0.1.0"}', "0.2.0")).toThrow();
  });
});

describe("WIT wire identity", () => {
  it("accepts the upstream namespace, indentation and CRLF", () => {
    expect(apiVersion("// ThoughtWorks\r\n  package openidea:plugin@1.4.0;\r\n")).toBe("1.4.0");
  });

  it.each([
    "package thoughtworks:plugin@1.4.0;",
    "package openidea:other@1.4.0;",
    "package openidea:plugin@1.4;",
    "package openidea:plugin@v1.4.0;",
    "package openidea:plugin@01.4.0;",
    "package openidea:plugin@1.4.0-rc.1;",
    "// package openidea:plugin@1.4.0;",
    pkg("1.4.0") + pkg("1.4.0"),
    "",
  ])("rejects a missing, ambiguous or invalid ABI declaration: %s", (wit) => {
    expect(() => apiVersion(wit)).toThrow();
  });

  it("parses the real host/SDK/frozen WIT and prepares only copies in a temp repo", () => {
    const read = (dir: string): Record<string, string> =>
      Object.fromEntries(
        readdirSync(join(checkout, dir))
          .filter((name) => name.endsWith(".wit"))
          .map((name) => [name, readFileSync(join(checkout, dir, name), "utf8")]),
      );
    const host = read("wit");
    const sdk = read(SDK_WIT);
    const frozen = read(SNAPSHOT);
    expect(Object.keys(host).length).toBeGreaterThan(1);
    expect(sdk).toEqual(host);
    for (const set of [host, frozen]) {
      const version = apiVersion(set["plugin.wit"]!);
      for (const text of Object.values(set)) expect(apiVersion(text)).toBe(version);
    }
    const root = repo(host, frozen);
    const cargo = vi.fn();
    prepareRelease(root, "0.1.1", cargo);
    expect(cargo).toHaveBeenCalledExactlyOnceWith(root);
    expect(() => checkReleaseSnapshot(root)).not.toThrow();
    expect(read("wit")).toEqual(host);
    expect(read(SDK_WIT)).toEqual(sdk);
    expect(read(SNAPSHOT)).toEqual(frozen);
  });
});

describe("plugin API snapshot", () => {
  it("copies a newer API, dropping stale WIT but keeping non-WIT files", () => {
    const root = repo(
      { "plugin.wit": pkg("1.4.0"), "indexing.wit": pkg("1.4.0") },
      { "plugin.wit": pkg("1.3.0"), "old.wit": pkg("1.3.0"), "README.md": "kept" },
    );
    expect(syncApiSnapshot(root)).toEqual({ from: "1.3.0", to: "1.4.0", copied: true });
    expect(readdirSync(join(root, SNAPSHOT)).sort()).toEqual(["README.md", "indexing.wit", "plugin.wit"]);
    expect(apiVersion(readFileSync(join(root, SNAPSHOT, "plugin.wit"), "utf8"))).toBe("1.4.0");
  });

  it("leaves an identical snapshot alone", () => {
    const root = repo({ "plugin.wit": pkg("1.4.0") }, { "plugin.wit": pkg("1.4.0") });
    const before = files(root);
    expect(syncApiSnapshot(root)).toEqual({ from: "1.4.0", to: "1.4.0", copied: false });
    expect(files(root)).toEqual(before);
  });

  it("rejects drift under the same API version without rewriting the snapshot", () => {
    const root = repo({ "plugin.wit": pkg("1.4.0") + "// edited\n" }, { "plugin.wit": pkg("1.4.0") });
    const before = files(root);
    expect(() => syncApiSnapshot(root)).toThrow("frozen snapshot");
    expect(files(root)).toEqual(before);
  });

  it("validates every source before deleting old snapshot files", () => {
    const root = repo();
    put(root, "wit/types.wit", "broken");
    const before = files(root);
    expect(() => syncApiSnapshot(root)).toThrow();
    expect(files(root)).toEqual(before);
  });
});

describe("release preflight", () => {
  const invalid: [string, (root: string) => void][] = [
    ["missing Cargo workspace version", (root) => put(root, "Cargo.toml", "[workspace]\n")],
    ["invalid Cargo version", (root) => put(root, "Cargo.toml", '[workspace.package]\nversion = "oops"\n')],
    ["malformed package JSON", (root) => put(root, "package.json", "{")],
    ["malformed Tauri JSON", (root) => put(root, "src-tauri/tauri.conf.json", "null")],
    ["missing Tauri version", (root) => put(root, "src-tauri/tauri.conf.json", "{}")],
    ["invalid JSON version", (root) => put(root, "package.json", '{"version":"v0.1.0"}')],
    ["duplicate JSON version", (root) => put(root, "package.json", '{"version":"0.1.0","version":"0.1.0"}')],
    ["inconsistent app versions", (root) => put(root, "src-tauri/tauri.conf.json", '{"version":"0.1.1"}')],
    ["missing lockfile", (root) => rmSync(join(root, "Cargo.lock"))],
    ["missing WIT", (root) => rmSync(join(root, "wit/plugin.wit"))],
    ["renamed WIT ABI", (root) => put(root, "wit/plugin.wit", "package thoughtworks:plugin@1.4.0;\n")],
    ["mixed host WIT versions", (root) => put(root, "wit/types.wit", pkg("1.2.0"))],
    ["malformed non-entry WIT", (root) => put(root, "wit/types.wit", "broken")],
    ["non-file WIT entry", (root) => mkdirSync(join(root, "wit/directory.wit"))],
    ["missing SDK WIT", (root) => rmSync(join(root, SDK_WIT, "types.wit"))],
    ["drifting SDK WIT", (root) => put(root, `${SDK_WIT}/types.wit`, pkg("1.4.0") + "// drift\n")],
    ["missing snapshot", (root) => rmSync(join(root, SNAPSHOT, "plugin.wit"))],
    ["invalid snapshot", (root) => put(root, `${SNAPSHOT}/plugin.wit`, "package thoughtworks:plugin@1.3.0;\n")],
    ["mixed snapshot versions", (root) => put(root, `${SNAPSHOT}/types.wit`, pkg("1.2.0"))],
    [
      "same-version frozen drift",
      (root) => {
        for (const name of ["plugin.wit", "types.wit"]) put(root, `${SNAPSHOT}/${name}`, pkg("1.4.0"));
        put(root, `${SNAPSHOT}/types.wit`, pkg("1.4.0") + "// frozen\n");
      },
    ],
    [
      "API downgrade",
      (root) => {
        for (const name of ["plugin.wit", "types.wit"]) put(root, `${SNAPSHOT}/${name}`, pkg("1.5.0"));
      },
    ],
  ];

  it.each(invalid)("rejects %s before any file writes or Cargo invocation", (_name, mutate) => {
    const root = repo();
    mutate(root);
    const before = files(root);
    const cargo = vi.fn();
    expect(() => prepareRelease(root, "0.1.1", cargo)).toThrow();
    expect(cargo).not.toHaveBeenCalled();
    expect(files(root)).toEqual(before);
  });

  it.each([undefined, "bad", "0.1.0", "0.0.9"])("rejects target version %s without writes", (version) => {
    const root = repo();
    const before = files(root);
    const cargo = vi.fn();
    expect(() => prepareRelease(root, version, cargo)).toThrow();
    expect(cargo).not.toHaveBeenCalled();
    expect(files(root)).toEqual(before);
  });

  it("updates all app versions and synchronizes a newer API only in a temp repo", () => {
    const root = repo();
    const cargo = vi.fn((cwd: string) => {
      expect(cargoVersion(readFileSync(join(cwd, "Cargo.toml"), "utf8"))).toBe("0.1.1");
      put(cwd, "Cargo.lock", "# mock cargo output\nversion = 4\n");
    });
    expect(prepareRelease(root, "v0.1.1", cargo)).toEqual({
      from: "0.1.0",
      to: "0.1.1",
      api: { from: "1.3.0", to: "1.4.0", copied: true },
    });
    for (const path of ["package.json", "src-tauri/tauri.conf.json"]) {
      expect(JSON.parse(readFileSync(join(root, path), "utf8")).version).toBe("0.1.1");
    }
    expect(cargo).toHaveBeenCalledExactlyOnceWith(root);
    expect(() => checkReleaseSnapshot(root)).not.toThrow();
  });

  it("restores app files, lockfile and snapshot contents if Cargo fails after changing the lockfile", () => {
    const root = repo();
    const before = contents(root);
    expect(() =>
      prepareRelease(root, "0.1.1", (cwd) => {
        put(cwd, "Cargo.lock", "partial cargo output");
        throw new Error("mock cargo failed");
      }),
    ).toThrow("mock cargo failed");
    expect(contents(root)).toEqual(before);
  });
});

describe("release-only snapshot gate", () => {
  it("refuses an unsynchronized development API without modifying files", () => {
    const root = repo();
    const before = files(root);
    expect(() => checkReleaseSnapshot(root)).toThrow("ships without a snapshot");
    expect(files(root)).toEqual(before);
  });

  it("accepts a prepared snapshot without modifying files", () => {
    const root = repo();
    syncApiSnapshot(root);
    const before = files(root);
    expect(() => checkReleaseSnapshot(root)).not.toThrow();
    expect(files(root)).toEqual(before);
  });

  it("does not accept two empty or rebranded package declarations as matching", () => {
    const root = repo({ "plugin.wit": "// missing\n" }, { "plugin.wit": "// missing\n" });
    const before = files(root);
    expect(() => checkReleaseSnapshot(root)).toThrow();
    expect(files(root)).toEqual(before);
  });

  it.each([false, true])("executes the workflow gate only in a temp repo (prepared=%s)", (prepared) => {
    const workspace = mkdtempSync(join(tmpdir(), "release-prepare-ws-"));
    dirs.push(workspace);
    const appDir = join(workspace, "src/ThoughtWorks");
    put(appDir, "wit/plugin.wit", pkg("1.4.0"));
    put(appDir, "wit/types.wit", pkg("1.4.0"));
    put(appDir, `${SDK_WIT}/plugin.wit`, pkg("1.4.0"));
    put(appDir, `${SDK_WIT}/types.wit`, pkg("1.4.0"));
    put(appDir, `${SNAPSHOT}/plugin.wit`, pkg("1.3.0"));
    put(appDir, `${SNAPSHOT}/types.wit`, pkg("1.3.0"));
    put(appDir, "scripts/release-prepare.ts", readFileSync(join(checkout, "scripts/release-prepare.ts"), "utf8"));
    if (prepared) syncApiSnapshot(appDir);
    const workflow = readFileSync(join(repoRoot, ".github/workflows/release.yml"), "utf8");
    const script = /- name: Plugin API snapshot matches wit\/\n[\s\S]*? {10}script: \|\n((?: {12}.*\n)+)/
      .exec(workflow)![1]!
      .replace(/^ {12}/gm, "");
    const before = files(appDir);
    const result = spawnSync(process.execPath, ["--input-type=module", "--eval", script], {
      cwd: workspace,
      env: { ...process.env, GITHUB_WORKSPACE: workspace },
      encoding: "utf8",
      timeout: 10_000,
    });
    expect(result.error).toBeUndefined();
    expect(result.status, result.stderr).toBe(prepared ? 0 : 1);
    if (!prepared) expect(result.stderr).toContain("ships without a snapshot");
    expect(files(appDir)).toEqual(before);
  });

  it("runs the read-only gate before creating the draft release", () => {
    const workflow = readFileSync(join(repoRoot, ".github/workflows/release.yml"), "utf8");
    const gate = workflow.indexOf("- name: Plugin API snapshot matches wit/");
    expect(gate).toBeGreaterThan(0);
    expect(gate).toBeLessThan(workflow.indexOf("- id: release"));
    const block = workflow.slice(gate, workflow.indexOf("- id: plugin-keys", gate));
    expect(block).toContain("`${process.env.GITHUB_WORKSPACE}/src/ThoughtWorks`");
    expect(block).toContain("checkReleaseSnapshot(appDir)");
    expect(block).not.toContain("prepareRelease(");
    expect(block).not.toContain("syncApiSnapshot(");
  });
});
