/**
 * Prepares the release commit: `pnpm release:prepare 0.1.38` sets the app version in
 * Cargo.toml, package.json and src-tauri/tauri.conf.json, refreshes Cargo.lock, and,
 * when wit/ carries a newer plugin API than the released snapshot, copies wit/*.wit
 * over sdk/rust/thoughtworks-plugin/tests/api/released/. All inputs are checked before
 * any write or Cargo invocation; the release workflow requires the synchronized snapshot.
 * Commit the result as `chore: v<version>`. This does not build plugin WASM artifacts.
 */
import { spawnSync } from "node:child_process";
import { readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

export const SDK_WIT = "sdk/rust/thoughtworks-plugin/wit";
export const SNAPSHOT = "sdk/rust/thoughtworks-plugin/tests/api/released";

function stableVersion(version: string): string {
  if (version.trim() !== version || !/^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/.test(version)) {
    throw new Error(`expected a version like 0.1.38, got ${version}`);
  }
  return version;
}

/** `0.1.38` from `0.1.38` or `v0.1.38`; throws for anything else. */
export function parseVersion(arg: string | undefined): string {
  return stableVersion(arg?.replace(/^v/, "") ?? "");
}

function compare(a: string, b: string): number {
  const [x, y] = [a, b].map((v) => v.split(".").map(BigInt));
  for (let i = 0; i < 3; i++) if (x![i] !== y![i]) return x![i]! < y![i]! ? -1 : 1;
  return 0;
}

/** The line index and value of `version` in `[workspace.package]`. */
function workspaceVersionLine(lines: string[]): { index: number; version: string } {
  const sections = lines.flatMap((line, index) => (line.trim() === "[workspace.package]" ? [index] : []));
  if (sections.length !== 1) throw new Error("Cargo.toml: expected one [workspace.package]");
  const versions: { index: number; version: string }[] = [];
  for (let i = sections[0]! + 1; i < lines.length && !lines[i]!.trim().startsWith("["); i++) {
    const match = /^version\s*=\s*"([^"]+)"\s*(?:#.*)?$/.exec(lines[i]!.trim());
    if (match) versions.push({ index: i, version: stableVersion(match[1]!) });
  }
  if (versions.length !== 1) throw new Error("Cargo.toml: expected one version in [workspace.package]");
  return versions[0]!;
}

export function cargoVersion(toml: string): string {
  return workspaceVersionLine(toml.split("\n")).version;
}

export function setCargoVersion(toml: string, version: string): string {
  stableVersion(version);
  const lines = toml.split("\n");
  const { index, version: current } = workspaceVersionLine(lines);
  lines[index] = lines[index]!.replace(`"${current}"`, `"${version}"`);
  return lines.join("\n");
}

function jsonVersion(json: string): string {
  const value: unknown = JSON.parse(json);
  if (!value || typeof value !== "object" || !("version" in value) || typeof value.version !== "string") {
    throw new Error("no top-level version");
  }
  return stableVersion(value.version);
}

/** Replaces only the top-level version, including in compact JSON, keeping formatting. */
export function setJsonVersion(json: string, version: string): string {
  stableVersion(version);
  jsonVersion(json);
  let depth = 0;
  const values: { start: number; end: number }[] = [];
  for (const token of json.matchAll(/"(?:\\.|[^"\\])*"|[{}[\]]/g)) {
    if (token[0] === "{" || token[0] === "[") depth++;
    else if (token[0] === "}" || token[0] === "]") depth--;
    else if (depth === 1 && JSON.parse(token[0]) === "version") {
      const end = token.index + token[0].length;
      const value = /^(\s*:\s*)("(?:\\.|[^"\\])*")/.exec(json.slice(end));
      if (value) values.push({ start: end + value[1]!.length, end: end + value[0].length });
    }
  }
  if (values.length !== 1) throw new Error("expected one top-level JSON version");
  const value = values[0]!;
  return json.slice(0, value.start) + JSON.stringify(version) + json.slice(value.end);
}

/** Product branding must not change the `openidea:plugin` WIT wire identity. */
export function apiVersion(wit: string): string {
  const declarations = [...wit.matchAll(/^\s*package\s+([^;\r\n]+);\s*(?:\/\/[^\r\n]*)?$/gm)];
  const name = declarations[0]?.[1];
  if (declarations.length !== 1 || !name?.startsWith("openidea:plugin@")) {
    throw new Error("expected one `package openidea:plugin@…;` line");
  }
  return stableVersion(name.slice("openidea:plugin@".length));
}

type WitFiles = Map<string, string>;
type ApiChange = { from: string; to: string; copied: boolean };
type ApiPlan = { change: ApiChange; current: WitFiles; previous: WitFiles };

function readWit(root: string, dir: string): { version: string; files: WitFiles } {
  const files: WitFiles = new Map();
  for (const entry of readdirSync(join(root, dir), { withFileTypes: true })) {
    if (!entry.name.endsWith(".wit")) continue;
    if (!entry.isFile()) throw new Error(`${dir}/${entry.name}: expected a regular WIT file`);
    files.set(entry.name, readFileSync(join(root, dir, entry.name), "utf8"));
  }
  const plugin = files.get("plugin.wit");
  if (plugin === undefined) throw new Error(`${dir}: missing plugin.wit`);
  const version = apiVersion(plugin);
  for (const [name, text] of files) {
    if (apiVersion(text) !== version) throw new Error(`${dir}/${name}: API version differs from plugin.wit`);
  }
  return { version, files };
}

function sameWit(a: WitFiles, b: WitFiles): boolean {
  return a.size === b.size && [...a].every(([name, text]) => b.get(name) === text);
}

export function edit(path: string, change: (text: string) => string) {
  const before = readFileSync(path, "utf8");
  const after = change(before);
  if (after === before) throw new Error(`${path}: nothing changed`);
  writeFileSync(path, after);
}

function planApiSnapshot(root: string): ApiPlan {
  const current = readWit(root, "wit");
  const sdk = readWit(root, SDK_WIT);
  const previous = readWit(root, SNAPSHOT);
  if (!sameWit(current.files, sdk.files)) throw new Error(`${SDK_WIT}: differs from host wit/`);
  if (compare(current.version, previous.version) < 0) {
    throw new Error(`plugin API ${current.version} is older than released snapshot ${previous.version}`);
  }
  if (current.version === previous.version && !sameWit(current.files, previous.files)) {
    throw new Error(`plugin API ${current.version} differs from its frozen snapshot; bump the API version first`);
  }
  return {
    change: { from: previous.version, to: current.version, copied: current.version !== previous.version },
    current: current.files,
    previous: previous.files,
  };
}

function writeSnapshot(root: string, files: WitFiles, stale: WitFiles): void {
  for (const name of stale.keys()) if (!files.has(name)) rmSync(join(root, SNAPSHOT, name), { force: true });
  for (const [name, text] of files) writeFileSync(join(root, SNAPSHOT, name), text);
}

/** Read-only release-tag gate. A newer development API is allowed until preparing a release. */
export function checkReleaseSnapshot(root: string): void {
  const { change } = planApiSnapshot(root);
  if (change.copied) {
    throw new Error(
      `plugin API ${change.to} ships without a snapshot (${SNAPSHOT} is ${change.from}); run release:prepare before tagging`,
    );
  }
}

/** Validates every WIT input before replacing the snapshot; preserves non-WIT files. */
export function syncApiSnapshot(root: string): ApiChange {
  const plan = planApiSnapshot(root);
  if (plan.change.copied) writeSnapshot(root, plan.current, plan.previous);
  return plan.change;
}

/** The callback is injected so tests never spawn Cargo or operate on the real checkout. */
export function prepareRelease(root: string, arg: string | undefined, refreshCargo: (root: string) => void) {
  const version = parseVersion(arg);
  const before = new Map(
    ["Cargo.toml", "package.json", "src-tauri/tauri.conf.json", "Cargo.lock"].map((path) => [
      path,
      readFileSync(join(root, path), "utf8"),
    ]),
  );
  const current = cargoVersion(before.get("Cargo.toml")!);
  if (compare(version, current) <= 0) throw new Error(`${version} is not newer than the current ${current}`);
  const updates = new Map([["Cargo.toml", setCargoVersion(before.get("Cargo.toml")!, version)]]);
  for (const path of ["package.json", "src-tauri/tauri.conf.json"]) {
    const text = before.get(path)!;
    if (jsonVersion(text) !== current) throw new Error(`${path}: version does not match Cargo.toml (${current})`);
    updates.set(path, setJsonVersion(text, version));
  }
  const api = planApiSnapshot(root);

  // No input reads or validation are deferred until after this point. Keep the original
  // files for rollback if Cargo fails, including a lockfile it may already have rewritten.
  let snapshotStarted = false;
  try {
    for (const [path, text] of updates) writeFileSync(join(root, path), text);
    refreshCargo(root);
    if (api.change.copied) {
      snapshotStarted = true;
      writeSnapshot(root, api.current, api.previous);
    }
  } catch (error) {
    for (const [path, text] of before) writeFileSync(join(root, path), text);
    if (snapshotStarted) writeSnapshot(root, api.previous, api.current);
    throw error;
  }
  return { from: current, to: version, api: api.change };
}

function main() {
  const root = fileURLToPath(new URL("..", import.meta.url));
  const { from, to, api } = prepareRelease(root, process.argv[2], (cwd) => {
    const cargo = spawnSync("cargo", ["update", "--workspace"], { cwd, stdio: "inherit" });
    if (cargo.status !== 0) throw new Error("cargo update --workspace failed");
  });
  console.log(`version ${from} -> ${to} (Cargo.toml, Cargo.lock, package.json, tauri.conf.json)`);
  console.log(
    api.copied
      ? `plugin API ${api.from} -> ${api.to}: copied wit/*.wit to ${SNAPSHOT}/`
      : `plugin API ${api.to}: unchanged since the last release`,
  );
  console.log(`next: rebuild plugin WASM and fingerprints, then commit as "chore: v${to}" and tag v${to}`);
}

if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) {
  try {
    main();
  } catch (error) {
    console.error(`release:prepare: ${error instanceof Error ? error.message : String(error)}`);
    process.exit(1);
  }
}
