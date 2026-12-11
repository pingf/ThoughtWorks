import { spawnSync } from "node:child_process";
import {
  copyFileSync,
  cpSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  renameSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { homedir } from "node:os";
import { basename, dirname, isAbsolute, join, relative, resolve, sep } from "node:path";
import { parseArgs } from "node:util";
import { crc32, deflateRawSync } from "node:zlib";
import { worktreeId, worktreeRoot } from "./dev-session.ts";
import { readLicensePublicKey } from "./license.ts";

const browserPro = "browser-pro";
const defaultPublisher = "thoughtworks";
const idPattern = /^id = "([^"]+)"$/m;
const versionPattern = /^version = "([0-9A-Za-z.+-]+)"$/m;
const wasmPattern = /^wasm = "([^"]+)"$/m;
const cargoPackageNamePattern = /^\s*name\s*=\s*"([^"]+)"/m;
const semverPattern = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$/;
const targetPattern = /^program\.([a-z0-9_-]+) = "([^"]+)"$/gm;
const publisherPattern = /^[a-z0-9][a-z0-9_-]*$/;
const defaultPublisherKey = "~/.thoughtworks/pro/package-signing.key";
const distCargoSizeArgs = [
  "--config",
  'profile.release.opt-level="z"',
  "--config",
  "profile.release.lto=true",
  "--config",
  'profile.release.panic="abort"',
  "--config",
  "profile.release.strip=true",
  "--config",
  "profile.release.codegen-units=1",
];

export type PluginTier = "pro" | "official" | "partner";
export type PluginVersionBump = "patch" | "minor" | "major";

export interface ResolvedPlugin {
  dir: string;
  relPath: string;
  tier: PluginTier;
}

export interface PackOptions {
  plugin: string;
  dev: boolean;
  dist: boolean;
  target: string | undefined;
  allTargets: boolean;
  noIndex: boolean;
  unsigned: boolean;
  publisher: string | undefined;
  license: string | undefined;
  out: string | undefined;
  version: string | undefined;
}

export function isValidPackVersion(version: string): boolean {
  return semverPattern.test(version);
}

export function isVersionBumpSpec(spec: string): spec is PluginVersionBump {
  return spec === "patch" || spec === "minor" || spec === "major";
}

export function bumpPluginSemver(current: string, bump: PluginVersionBump): string {
  if (!isValidPackVersion(current)) {
    throw new Error(`Current plugin version is not valid SemVer: ${current}`);
  }
  const core = current.split(/[-+]/)[0] ?? current;
  const [maj = 0, min = 0, pat = 0] = core.split(".").map((n) => Number.parseInt(n, 10));
  if (bump === "major") return `${maj + 1}.0.0`;
  if (bump === "minor") return `${maj}.${min + 1}.0`;
  return `${maj}.${min}.${pat + 1}`;
}

export function resolveNextPluginVersion(current: string, spec: string): string {
  if (isVersionBumpSpec(spec)) {
    return bumpPluginSemver(current, spec);
  }
  if (!isValidPackVersion(spec)) {
    throw new Error(
      `Invalid --version value "${spec}". Expected patch, minor, major, or semantic version such as 0.2.0 or 0.2.0-beta.1`,
    );
  }
  return spec;
}

export function detectPackageExtension(manifest: string): "thoughtplugin" | "oiplugin" {
  const usesThoughtworksOnly =
    /^\[\[contributes\.sidecars\]\]/m.test(manifest) ||
    /^location\s*=\s*"center-top"/m.test(manifest) ||
    /^engines\.thoughtworks\s*=/m.test(manifest) ||
    /^\[engines\][\s\S]*?^thoughtworks\s*=/m.test(manifest);
  if (usesThoughtworksOnly) return "thoughtplugin";
  const declaresOpenidea =
    /^engines\.openidea\s*=/m.test(manifest) || /^\[engines\][\s\S]*?^openidea\s*=/m.test(manifest);
  return declaresOpenidea ? "oiplugin" : "thoughtplugin";
}

export function defaultPublisherForId(pluginId: string): string {
  const prefix = pluginId.split(".")[0]?.trim() ?? "";
  return prefix || defaultPublisher;
}

export function resolvePluginLocation(spec: string, root = worktreeRoot): ResolvedPlugin {
  const normalized = spec.trim().replaceAll("\\", "/").replace(/^\/+|\/+$/g, "");
  if (!normalized || normalized.split("/").some((part) => part === "" || part === "." || part === "..")) {
    throw new Error(`Invalid plugin path: ${spec}`);
  }
  const pluginsRoot = resolve(root, "plugins");
  const stripped = normalized.startsWith("plugins/") ? normalized.slice("plugins/".length) : normalized;

  const classify = (candidateDir: string): ResolvedPlugin => {
    const abs = resolve(candidateDir);
    const rel = relative(pluginsRoot, abs).split(sep).join("/");
    if (!rel || rel.startsWith("..") || isAbsolute(rel)) {
      throw new Error(`Plugin path must stay inside plugins/: ${spec}`);
    }
    const tierHead = rel.split("/")[0];
    const tier: PluginTier = tierHead === "pro" || tierHead === "official" || tierHead === "partner" ? tierHead : "official";
    return { dir: abs, relPath: rel, tier };
  };

  // 1. Direct path under plugins/ (e.g. "pro/browser-pro", "official/note", "partner/envision/nova-http-server")
  const direct = join(pluginsRoot, stripped);
  if (existsSync(join(direct, "plugin.toml"))) {
    return classify(direct);
  }

  // 2. Bare slug lookup across pro/, official/, partner/<slug>, partner/<vendor>/<slug>
  if (!stripped.includes("/")) {
    const matches: ResolvedPlugin[] = [];
    for (const bucket of ["pro", "official", "partner"] as const) {
      const directBucket = join(pluginsRoot, bucket, stripped);
      if (existsSync(join(directBucket, "plugin.toml"))) {
        matches.push(classify(directBucket));
      }
    }
    const partnerRoot = join(pluginsRoot, "partner");
    if (existsSync(partnerRoot)) {
      for (const vendor of readdirSync(partnerRoot, { withFileTypes: true })) {
        if (!vendor.isDirectory() || vendor.name.startsWith(".")) continue;
        const nested = join(partnerRoot, vendor.name, stripped);
        if (existsSync(join(nested, "plugin.toml"))) {
          matches.push(classify(nested));
        }
      }
    }
    if (matches.length === 1) return matches[0]!;
    if (matches.length > 1) {
      throw new Error(
        `Ambiguous plugin "${spec}". Specify a relative path under plugins/: ${matches.map((m) => m.relPath).join(", ")}`,
      );
    }
  }

  throw new Error(
    `Plugin "${spec}" not found under plugins/ (expected plugins/<tier>/<name>/plugin.toml, e.g. pro/browser-pro, official/note, or partner/envision/nova-http-server)`,
  );
}

export function parsePackArgs(args: string[], supported: string[]): PackOptions {
  const { values, positionals, tokens } = parseArgs({
    args: args.filter(
      (arg, index) => !(arg === "--" && (index === 0 || args[index - 1] === "--dev" || args[index - 1] === "--dist")),
    ),
    options: {
      target: { type: "string" },
      "all-targets": { type: "boolean" },
      dev: { type: "boolean" },
      dist: { type: "boolean" },
      "no-index": { type: "boolean" },
      unsigned: { type: "boolean" },
      publisher: { type: "string" },
      license: { type: "string" },
      out: { type: "string" },
      version: { type: "string" },
    },
    allowPositionals: true,
    tokens: true,
  });
  for (const name of [
    "target",
    "all-targets",
    "dev",
    "dist",
    "no-index",
    "unsigned",
    "publisher",
    "license",
    "out",
    "version",
  ]) {
    if (tokens.filter((token) => token.kind === "option" && token.name === name).length > 1) {
      throw new Error(`--${name} may only be specified once`);
    }
  }
  const dev = values.dev ?? false;
  const dist = values.dist ?? false;
  const allTargets = values["all-targets"] ?? false;
  const noIndex = values["no-index"] ?? false;
  const unsigned = values.unsigned ?? false;
  const publisher = values.publisher?.trim();
  if (dev && dist) throw new Error("Specify either --dev or --dist");
  if (positionals.length > 1) {
    throw new Error("Specify at most one plugin");
  }
  const plugin = positionals[0]?.trim() || (dist ? browserPro : "");
  if (!plugin) {
    throw new Error("Specify a plugin to pack (e.g. browser-pro, official/note, or partner/envision/nova-http-server)");
  }
  if (!dist && (noIndex || values.license !== undefined || values.out !== undefined)) {
    throw new Error("--no-index, --license, and --out require --dist");
  }
  if (unsigned && values.publisher !== undefined) {
    throw new Error("Cannot combine --unsigned with --publisher");
  }
  if (values.publisher !== undefined && (!publisher || !publisherPattern.test(publisher))) {
    throw new Error("Invalid --publisher value. Expected lowercase identifier such as thoughtworks or envision");
  }
  if (values.target !== undefined && allTargets) {
    throw new Error("Specify either --target or --all-targets");
  }
  if (dev && (values.target !== undefined || allTargets)) {
    throw new Error("Development packages use the local target");
  }
  if (values.target !== undefined && !supported.includes(values.target)) {
    throw new Error(
      supported.length > 0
        ? `Unsupported target. Supported targets: ${supported.join(", ")}`
        : "This plugin has no sidecar targets; omit --target",
    );
  }
  if (allTargets && supported.length === 0) {
    throw new Error("This plugin has no sidecar targets; omit --all-targets");
  }
  if (values.license !== undefined && !values.license.endsWith(".twlic")) {
    throw new Error("License file must have a .twlic extension");
  }
  const version = values.version?.trim();
  if (values.version !== undefined && (!version || (!isVersionBumpSpec(version) && !isValidPackVersion(version)))) {
    throw new Error(
      "Invalid --version value. Expected patch, minor, major, or semantic version such as 0.2.0 or 0.2.0-beta.1",
    );
  }
  return {
    plugin,
    dev,
    dist,
    target: values.target,
    allTargets,
    noIndex,
    unsigned,
    publisher,
    license: values.license,
    out: values.out,
    version,
  };
}

export interface ZipEntryInput {
  name: string;
  data: Uint8Array;
}

export function createMinimalZip(entries: ReadonlyArray<ZipEntryInput>): Buffer {
  const localParts: Buffer[] = [];
  const centralParts: Buffer[] = [];
  let offset = 0;
  const dosTime = 0x0000;
  const dosDate = 0x0021; // 1980-01-01

  for (const entry of entries) {
    const nameBuf = Buffer.from(entry.name.replaceAll("\\", "/"), "utf8");
    const raw = Buffer.from(entry.data.buffer, entry.data.byteOffset, entry.data.byteLength);
    const checksum = crc32(raw) >>> 0;
    const deflated = deflateRawSync(raw, { level: 9 });
    const useDeflate = deflated.length < raw.length;
    const method = useDeflate ? 8 : 0;
    const payload = useDeflate ? deflated : raw;

    const local = Buffer.alloc(30 + nameBuf.length);
    local.writeUInt32LE(0x04034b50, 0);
    local.writeUInt16LE(20, 4);
    local.writeUInt16LE(0x0800, 6);
    local.writeUInt16LE(method, 8);
    local.writeUInt16LE(dosTime, 10);
    local.writeUInt16LE(dosDate, 12);
    local.writeUInt32LE(checksum, 14);
    local.writeUInt32LE(payload.length, 18);
    local.writeUInt32LE(raw.length, 22);
    local.writeUInt16LE(nameBuf.length, 26);
    local.writeUInt16LE(0, 28);
    nameBuf.copy(local, 30);
    localParts.push(local, payload);

    const central = Buffer.alloc(46 + nameBuf.length);
    central.writeUInt32LE(0x02014b50, 0);
    central.writeUInt16LE((3 << 8) | 20, 4);
    central.writeUInt16LE(20, 6);
    central.writeUInt16LE(0x0800, 8);
    central.writeUInt16LE(method, 10);
    central.writeUInt16LE(dosTime, 12);
    central.writeUInt16LE(dosDate, 14);
    central.writeUInt32LE(checksum, 16);
    central.writeUInt32LE(payload.length, 20);
    central.writeUInt32LE(raw.length, 24);
    central.writeUInt16LE(nameBuf.length, 28);
    central.writeUInt16LE(0, 30);
    central.writeUInt16LE(0, 32);
    central.writeUInt16LE(0, 34);
    central.writeUInt16LE(0, 36);
    central.writeUInt32LE((0o100644 << 16) >>> 0, 38);
    central.writeUInt32LE(offset, 42);
    nameBuf.copy(central, 46);
    centralParts.push(central);

    offset += local.length + payload.length;
  }

  const centralDir = Buffer.concat(centralParts);
  const eocd = Buffer.alloc(22);
  eocd.writeUInt32LE(0x06054b50, 0);
  eocd.writeUInt16LE(0, 4);
  eocd.writeUInt16LE(0, 6);
  eocd.writeUInt16LE(entries.length, 8);
  eocd.writeUInt16LE(entries.length, 10);
  eocd.writeUInt32LE(centralDir.length, 12);
  eocd.writeUInt32LE(offset, 16);
  eocd.writeUInt16LE(0, 20);

  return Buffer.concat([...localParts, centralDir, eocd]);
}

function formatBytes(bytes: number): string {
  if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(2)} MiB`;
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
  return `${bytes} B`;
}

export function withPackVersion(manifest: string, version: string): string {
  if (!isValidPackVersion(version)) {
    throw new Error(`Invalid plugin version: ${version}`);
  }
  if (!versionPattern.test(manifest)) {
    throw new Error("Plugin manifest is missing a top-level version field");
  }
  return manifest.replace(versionPattern, `version = "${version}"`);
}

export function withCargoPackageVersion(toml: string, version: string): string | null {
  if (!isValidPackVersion(version)) {
    throw new Error(`Invalid plugin version: ${version}`);
  }
  const lineEnding = toml.includes("\r\n") ? "\r\n" : "\n";
  const lines = toml.split(/\r?\n/);
  const pkgIndex = lines.findIndex((line) => line.trim() === "[package]");
  if (pkgIndex < 0) return null;
  for (let i = pkgIndex + 1; i < lines.length; i++) {
    const trimmed = lines[i]!.trim();
    if (trimmed.startsWith("[")) break;
    const match = /^version\s*=\s*"([^"]+)"(?:\s*(?:#.*)?)?$/.exec(trimmed);
    if (match) {
      if (match[1] === version) return null;
      lines[i] = lines[i]!.replace(`"${match[1]}"`, `"${version}"`);
      return lines.join(lineEnding);
    }
  }
  return null;
}

export function withPackageJsonVersion(json: string, version: string): string | null {
  if (!isValidPackVersion(version)) {
    throw new Error(`Invalid plugin version: ${version}`);
  }
  const parsed: unknown = JSON.parse(json);
  if (!parsed || typeof parsed !== "object" || !("version" in parsed) || typeof parsed.version !== "string") {
    return null;
  }
  if (parsed.version === version) return null;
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
  if (values.length !== 1) return null;
  const value = values[0]!;
  return json.slice(0, value.start) + JSON.stringify(version) + json.slice(value.end);
}

/**
 * Persists a new plugin version to plugin.toml and synchronizes Cargo.toml (+ Cargo.lock)
 * and web-src/package.json when present. Rolls back all modified files if any step fails.
 */
export function syncPluginSourceVersion(
  pluginDir: string,
  version: string,
  refreshCargo: (crateDir: string) => void = (crateDir) => {
    run("cargo", ["update", "--workspace", "--offline"], crateDir);
  },
): string[] {
  if (!isValidPackVersion(version)) {
    throw new Error(`Invalid plugin version: ${version}`);
  }

  const before = new Map<string, string>();
  const updates = new Map<string, string>();
  const cargoLockDirs: Array<{ relLock: string; absLock: string; crateDir: string }> = [];

  const manifestRel = "plugin.toml";
  const manifestPath = join(pluginDir, manifestRel);
  const manifestBefore = readFileSync(manifestPath, "utf8");
  const manifestAfter = withPackVersion(manifestBefore, version);
  if (manifestAfter !== manifestBefore) {
    before.set(manifestPath, manifestBefore);
    updates.set(manifestPath, manifestAfter);
  }

  for (const cargoRel of ["Cargo.toml", "agent/Cargo.toml", "wasm/Cargo.toml"]) {
    const cargoPath = join(pluginDir, cargoRel);
    if (!existsSync(cargoPath)) continue;
    const raw = readFileSync(cargoPath, "utf8");
    const updated = withCargoPackageVersion(raw, version);
    if (updated !== null) {
      before.set(cargoPath, raw);
      updates.set(cargoPath, updated);
      const crateDir = dirname(cargoPath);
      const lockPath = join(crateDir, "Cargo.lock");
      if (existsSync(lockPath)) {
        before.set(lockPath, readFileSync(lockPath, "utf8"));
        cargoLockDirs.push({
          relLock: relative(pluginDir, lockPath).split(sep).join("/"),
          absLock: lockPath,
          crateDir,
        });
      }
    }
  }

  const webPkgRel = "web-src/package.json";
  const webPkgPath = join(pluginDir, webPkgRel);
  if (existsSync(webPkgPath)) {
    const raw = readFileSync(webPkgPath, "utf8");
    const updated = withPackageJsonVersion(raw, version);
    if (updated !== null) {
      before.set(webPkgPath, raw);
      updates.set(webPkgPath, updated);
    }
  }

  if (updates.size === 0) return [];

  const touched = [...updates.keys()].map((p) => relative(pluginDir, p).split(sep).join("/"));
  try {
    for (const [path, text] of updates) {
      writeFileSync(path, text);
    }
    for (const lock of cargoLockDirs) {
      refreshCargo(lock.crateDir);
      if (readFileSync(lock.absLock, "utf8") !== before.get(lock.absLock)) {
        touched.push(lock.relLock);
      }
    }
  } catch (error) {
    for (const [path, text] of before) {
      writeFileSync(path, text);
    }
    throw error;
  }

  return touched;
}

export function withPackTargets(manifest: string, targets: string[]): string {
  return manifest.replace(targetPattern, (line, target: string) => (targets.includes(target) ? line : ""));
}

export function isPublisherKey(text: string): boolean {
  const encoded = text.replace(/^\p{White_Space}+|\p{White_Space}+$/gu, "");
  const seed = Buffer.from(encoded, "base64");
  return seed.length === 32 && seed.toString("base64") === encoded;
}

function checkPublisherKey(path: string, source: string) {
  let text: string;
  try {
    const file = statSync(path);
    if (!file.isFile()) throw new Error("Expected a regular file");
    text = readFileSync(path, "utf8");
  } catch {
    throw new Error(
      `Cannot read the package signing key from ${source}. Set TW_PLUGIN_PUBLISHER_KEY to the private key file created by thoughtworks-plugin keygen.`,
    );
  }
  if (!isPublisherKey(text)) {
    throw new Error(
      `Invalid package signing key from ${source}. Set TW_PLUGIN_PUBLISHER_KEY to the private key file created by thoughtworks-plugin keygen. Browser Pro license keys and public keys serve different purposes.`,
    );
  }
}

function run(command: string, args: string[], cwd = worktreeRoot, env = process.env) {
  const result = spawnSync(command, args, { cwd, env, stdio: "inherit" });
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error(`${command} failed (${result.signal ?? result.status})`);
}

function hostTarget(): string {
  const rust = spawnSync("rustc", ["-vV"], { cwd: worktreeRoot, encoding: "utf8" });
  if (rust.error) throw rust.error;
  const host = /^host: (\S+)$/m.exec(rust.stdout)?.[1];
  if (rust.status !== 0 || !host) throw new Error("Cannot determine the local Rust target");
  return host;
}

function devPluginsDir(): string {
  const data =
    process.env.THOUGHTWORKS_DATA_DIR ||
    (process.platform === "darwin"
      ? join(homedir(), "Library/Application Support")
      : process.platform === "win32"
        ? process.env.APPDATA
        : process.env.XDG_DATA_HOME || join(homedir(), ".local/share"));
  const plugins = process.env.THOUGHTWORKS_PLUGINS_DIR || (data && join(data, worktreeId(worktreeRoot), "plugins"));
  if (!plugins || !isAbsolute(plugins))
    throw new Error("Set THOUGHTWORKS_PLUGINS_DIR to the IDE's absolute plugins directory");
  return plugins;
}

function extractPluginArg(args: string[]): string {
  const cleaned = args.filter(
    (arg, index) => !(arg === "--" && (index === 0 || args[index - 1] === "--dev" || args[index - 1] === "--dist")),
  );
  const { values, positionals } = parseArgs({
    args: cleaned,
    options: {
      target: { type: "string" },
      "all-targets": { type: "boolean" },
      dev: { type: "boolean" },
      dist: { type: "boolean" },
      "no-index": { type: "boolean" },
      unsigned: { type: "boolean" },
      publisher: { type: "string" },
      license: { type: "string" },
      out: { type: "string" },
      version: { type: "string" },
    },
    allowPositionals: true,
    strict: false,
  });
  const first = typeof positionals[0] === "string" ? positionals[0].trim() : "";
  if (first) return first;
  if (values.dist) return browserPro;
  throw new Error("Specify a plugin to pack (e.g. browser-pro, official/note, or partner/envision/nova-http-server)");
}

function makeCliRunner(pluginsDir: string | undefined) {
  const cli = process.env.THOUGHTWORKS_PLUGIN_CLI;
  const cliArgs = ["run", "--quiet", "--locked", "-p", "ide-host", "--bin", "thoughtworks-plugin", "--"];
  return (command: string[]) =>
    cli
      ? run(cli, command, worktreeRoot, {
          ...process.env,
          THOUGHTWORKS_PLUGINS_DIR: pluginsDir ?? process.env.THOUGHTWORKS_PLUGINS_DIR,
        })
      : run("cargo", [...cliArgs, ...command], worktreeRoot, {
          ...process.env,
          THOUGHTWORKS_PLUGINS_DIR: pluginsDir ?? process.env.THOUGHTWORKS_PLUGINS_DIR,
        });
}

function publisherDisplayName(publisherId: string): string {
  if (publisherId === "thoughtworks") return "ThoughtWorks";
  return publisherId
    .split(/[-_]+/)
    .filter(Boolean)
    .map((part) => part[0]!.toUpperCase() + part.slice(1))
    .join(" ");
}

function copyStandardPluginFiles(srcDir: string, stagingDir: string) {
  const skipTopLevel = new Set(["dist", "target", "node_modules", "web-src", ".git", ".DS_Store", "web.sources"]);
  for (const entry of readdirSync(srcDir, { withFileTypes: true })) {
    if (skipTopLevel.has(entry.name) || entry.name.startsWith(".")) continue;
    const srcPath = join(srcDir, entry.name);
    const dstPath = join(stagingDir, entry.name);
    cpSync(srcPath, dstPath, {
      recursive: true,
      filter: (source) => {
        const name = basename(source);
        return name !== ".DS_Store" && name !== "node_modules" && name !== ".git";
      },
    });
  }
}

function buildStandardWebAssets(dir: string, relPath: string) {
  const webSrc = join(dir, "web-src");
  if (!existsSync(join(webSrc, "package.json"))) return;
  console.log(`Building web assets for ${relPath}...`);
  const hasLockfile = existsSync(join(webSrc, "pnpm-lock.yaml"));
  const installArgs = ["--dir", webSrc, "install", "--ignore-workspace"];
  if (hasLockfile) installArgs.push("--frozen-lockfile");
  run("pnpm", installArgs, worktreeRoot);
  run("pnpm", ["--dir", webSrc, "run", "build"], worktreeRoot);
}

function buildStandardWasm(dir: string, relPath: string, dist: string, cargoSizeArgs: string[]): string | undefined {
  const cargoTomlPath = join(dir, "Cargo.toml");
  if (!existsSync(cargoTomlPath)) return undefined;
  const cargoToml = readFileSync(cargoTomlPath, "utf8");
  const pkgName = cargoPackageNamePattern.exec(cargoToml)?.[1];
  if (!pkgName) {
    throw new Error(`Cannot determine package name from ${relPath}/Cargo.toml`);
  }
  const targetDir = process.env.CARGO_TARGET_DIR || join(dist, "cargo");
  const hasLock = existsSync(join(dir, "Cargo.lock"));
  console.log(`Building WASM component ${pkgName} (${relPath})...`);
  const buildArgs = ["build", "--manifest-path", cargoTomlPath, "--release", ...cargoSizeArgs, "--target", "wasm32-wasip2"];
  if (hasLock) buildArgs.splice(1, 0, "--locked");
  run("cargo", buildArgs, worktreeRoot, {
    ...process.env,
    CARGO_TARGET_DIR: targetDir,
  });
  const builtWasm = join(targetDir, "wasm32-wasip2/release", `${pkgName.replaceAll("-", "_")}.wasm`);
  if (!existsSync(builtWasm)) {
    throw new Error(`Expected built WASM artifact not found at ${builtWasm}`);
  }
  return builtWasm;
}

function packBrowserProPlugin(
  resolved: ResolvedPlugin,
  initialManifest: string,
  programs: Map<string, string>,
  options: PackOptions,
) {
  const dir = resolved.dir;
  let manifest = initialManifest;
  const manifestVersion = versionPattern.exec(manifest)?.[1];
  const pluginId = idPattern.exec(manifest)?.[1] ?? "thoughtworks.browser-pro";
  const supported = [...programs.keys()];
  if (!manifestVersion || !supported.length) {
    throw new Error("Browser Pro manifest needs a version and sidecar targets");
  }
  const version = options.version ? resolveNextPluginVersion(manifestVersion, options.version) : manifestVersion;
  if (options.unsigned) {
    throw new Error("Pro plugins require a publisher signing key; omit --unsigned");
  }
  const signingPublisher = options.publisher ?? defaultPublisherForId(pluginId);
  if (!pluginId.startsWith(`${signingPublisher}.`)) {
    throw new Error(`Publisher "${signingPublisher}" may only sign plugins named ${signingPublisher}.* (got ${pluginId})`);
  }
  const targets = options.allTargets ? supported : [options.target ?? hostTarget()];
  for (const target of targets) {
    if (!programs.has(target)) throw new Error(`No sidecar program is declared for ${target}`);
  }
  const publisherKeyOverride = process.env.TW_PLUGIN_PUBLISHER_KEY;
  const key = resolve(publisherKeyOverride || join(homedir(), ".thoughtworks/pro/package-signing.key"));
  const licensePublicKey = readFileSync(join(dir, "license.pub"), "utf8").trim();
  if (!options.dev) {
    checkPublisherKey(key, publisherKeyOverride ? "TW_PLUGIN_PUBLISHER_KEY" : defaultPublisherKey);
    try {
      readLicensePublicKey(licensePublicKey);
    } catch {
      throw new Error("Configure license.pub with the publisher's Browser Pro license public key before packing");
    }
  }
  const callerCwd = process.env.INIT_CWD || process.cwd();
  const licenseFile = options.license ? resolve(callerCwd, options.license) : undefined;
  if (licenseFile) {
    if (!existsSync(licenseFile) || !statSync(licenseFile).isFile()) {
      throw new Error(`License file not found: ${licenseFile}`);
    }
  }
  if (options.version && version !== manifestVersion) {
    const updatedFiles = syncPluginSourceVersion(dir, version);
    manifest = readFileSync(join(dir, "plugin.toml"), "utf8");
    console.log(`Updated plugin version ${manifestVersion} -> ${version} (${updatedFiles.join(", ")})`);
  }
  const pluginsDir = options.dev ? devPluginsDir() : undefined;
  const dist = join(dir, "dist");
  const targetDir = join(dist, "cargo");
  // WASM and the sidecar must embed the same key. The sidecar supports an override on direct Cargo builds.
  const cargoEnv = {
    ...process.env,
    CARGO_TARGET_DIR: targetDir,
    TW_LICENSE_PUBKEY: licensePublicKey,
  };
  const agent = join(dir, "agent");
  const wasm = join(dir, "wasm");
  const bin = "tw-browser-agent";
  if (!existsSync(join(agent, "Cargo.toml")))
    throw new Error("The Browser Pro sidecar source is missing (agent/Cargo.toml)");
  const cargoSizeArgs = options.dist ? distCargoSizeArgs : [];
  for (const target of targets) {
    run(
      "cargo",
      ["build", "--locked", "--release", ...cargoSizeArgs, "--target", target, "--bin", bin],
      agent,
      cargoEnv,
    );
  }
  run("cargo", ["build", "--locked", "--release", ...cargoSizeArgs, "--target", "wasm32-wasip2"], wasm, cargoEnv);

  mkdirSync(dist, { recursive: true });
  const staging = mkdtempSync(join(dist, ".stage-"));
  const runCli = makeCliRunner(pluginsDir);
  try {
    const web = join(dir, "web-src");
    run(process.execPath, [join(worktreeRoot, "node_modules/typescript/bin/tsc"), "-p", "tsconfig.json"], web);
    run(
      process.execPath,
      [join(worktreeRoot, "node_modules/vite/bin/vite.js"), "build", "--outDir", join(staging, "web")],
      web,
    );
    writeFileSync(join(staging, "plugin.toml"), withPackTargets(withPackVersion(manifest, version), targets));
    copyFileSync(join(dir, "README.md"), join(staging, "README.md"));
    cpSync(join(wasm, "schemas"), join(staging, "wasm/schemas"), { recursive: true });
    mkdirSync(join(staging, "dist"));
    copyFileSync(join(targetDir, "wasm32-wasip2/release/tw_browser_pro.wasm"), join(staging, "dist/plugin.wasm"));
    for (const target of targets) {
      const program = programs.get(target)!;
      mkdirSync(join(staging, "bin", target), { recursive: true });
      copyFileSync(
        join(targetDir, target, "release", target.endsWith("-msvc") ? bin + ".exe" : bin),
        join(staging, program),
      );
    }
    if (options.dev) {
      const linked = join(dist, "dev");
      // Keep the link path stable across rebuilds and copy the manifest last.
      mkdirSync(linked, { recursive: true });
      for (const entry of ["dist", "bin", "wasm", "web", "README.md", "plugin.toml"]) {
        cpSync(join(staging, entry), join(linked, entry), { recursive: true });
      }
      runCli(["link", linked]);
    } else {
      const targetLabel = options.allTargets ? "all" : targets[0]!;
      const baseName = `${pluginId}-${version}-${targetLabel}`;
      const packageName = `${baseName}.thoughtplugin`;
      const output = join(dist, packageName);
      const pending = mkdtempSync(join(dist, ".pack-"));
      try {
        const archive = join(pending, "package.thoughtplugin");
        runCli(["pack", staging, "--key", key, "--publisher", signingPublisher, "--out", archive]);
        renameSync(archive, output);
        console.log(output);
        if (options.dist) {
          const bundleDir = join(pending, "bundle");
          mkdirSync(bundleDir, { recursive: true });
          copyFileSync(output, join(bundleDir, packageName));
          const zipEntries: ZipEntryInput[] = [{ name: `${baseName}/${packageName}`, data: readFileSync(output) }];
          if (!options.noIndex) {
            const indexPath = join(bundleDir, "marketplace-index.json");
            runCli([
              "index",
              bundleDir,
              "--publisher",
              signingPublisher,
              "--name",
              publisherDisplayName(signingPublisher),
              "--key",
              key,
              "--out",
              indexPath,
            ]);
            zipEntries.push({ name: `${baseName}/marketplace-index.json`, data: readFileSync(indexPath) });
          }
          if (licenseFile) {
            zipEntries.push({ name: `${baseName}/${basename(licenseFile)}`, data: readFileSync(licenseFile) });
          }
          const zipOut = options.out ? resolve(callerCwd, options.out) : join(dist, `${baseName}-dist.zip`);
          mkdirSync(dirname(zipOut), { recursive: true });
          const zipBuf = createMinimalZip(zipEntries);
          writeFileSync(zipOut, zipBuf);
          console.log(
            `-> ${zipOut} (${formatBytes(zipBuf.length)}, ${zipEntries.map((e) => basename(e.name)).join(" + ")})`,
          );
        }
      } finally {
        rmSync(pending, { recursive: true, force: true });
      }
    }
  } finally {
    rmSync(staging, { recursive: true, force: true });
  }
}

function packStandardPlugin(resolved: ResolvedPlugin, initialManifest: string, options: PackOptions) {
  const dir = resolved.dir;
  let manifest = initialManifest;
  const pluginId = idPattern.exec(manifest)?.[1];
  const manifestVersion = versionPattern.exec(manifest)?.[1];
  if (!pluginId || !manifestVersion) {
    throw new Error(`Plugin manifest ${resolved.relPath}/plugin.toml is missing id or version`);
  }
  const version = options.version ? resolveNextPluginVersion(manifestVersion, options.version) : manifestVersion;

  const signingPublisher = options.publisher ?? defaultPublisherForId(pluginId);
  const publisherKeyOverride = process.env.TW_PLUGIN_PUBLISHER_KEY;
  const key = resolve(publisherKeyOverride || join(homedir(), ".thoughtworks/pro/package-signing.key"));

  if (!options.dev && !options.unsigned) {
    if (!pluginId.startsWith(`${signingPublisher}.`)) {
      throw new Error(
        `Publisher "${signingPublisher}" may only sign plugins named ${signingPublisher}.* (got ${pluginId}). Pass --publisher ${defaultPublisherForId(pluginId)} or --unsigned.`,
      );
    }
    checkPublisherKey(key, publisherKeyOverride ? "TW_PLUGIN_PUBLISHER_KEY" : defaultPublisherKey);
  }

  const callerCwd = process.env.INIT_CWD || process.cwd();
  const licenseFile = options.license ? resolve(callerCwd, options.license) : undefined;
  if (licenseFile && (!existsSync(licenseFile) || !statSync(licenseFile).isFile())) {
    throw new Error(`License file not found: ${licenseFile}`);
  }

  if (options.version && version !== manifestVersion) {
    const updatedFiles = syncPluginSourceVersion(dir, version);
    manifest = readFileSync(join(dir, "plugin.toml"), "utf8");
    console.log(`Updated plugin version ${manifestVersion} -> ${version} (${updatedFiles.join(", ")})`);
  }

  const pluginsDir = options.dev ? devPluginsDir() : undefined;
  const dist = join(dir, "dist");
  const cargoSizeArgs = options.dist ? distCargoSizeArgs : [];

  buildStandardWebAssets(dir, resolved.relPath);
  const builtWasm = buildStandardWasm(dir, resolved.relPath, dist, cargoSizeArgs);

  mkdirSync(dist, { recursive: true });
  const staging = mkdtempSync(join(dist, ".stage-"));
  const runCli = makeCliRunner(pluginsDir);

  try {
    copyStandardPluginFiles(dir, staging);
    writeFileSync(join(staging, "plugin.toml"), withPackVersion(manifest, version));

    const declaredWasm = wasmPattern.exec(manifest)?.[1];
    if (declaredWasm) {
      const stagedWasmPath = join(staging, declaredWasm);
      mkdirSync(dirname(stagedWasmPath), { recursive: true });
      if (builtWasm) {
        copyFileSync(builtWasm, stagedWasmPath);
      } else {
        const prebuiltWasm = join(dir, declaredWasm);
        if (!existsSync(prebuiltWasm)) {
          throw new Error(`Declared WASM file ${declaredWasm} not found in ${resolved.relPath}`);
        }
        copyFileSync(prebuiltWasm, stagedWasmPath);
      }
    }

    if (options.dev) {
      const linked = join(dist, "dev");
      rmSync(linked, { recursive: true, force: true });
      mkdirSync(linked, { recursive: true });
      for (const entry of readdirSync(staging)) {
        if (entry === "plugin.toml") continue;
        cpSync(join(staging, entry), join(linked, entry), { recursive: true });
      }
      copyFileSync(join(staging, "plugin.toml"), join(linked, "plugin.toml"));
      runCli(["link", linked]);
    } else {
      const ext = detectPackageExtension(manifest);
      const baseName = `${pluginId}-${version}`;
      const packageName = `${baseName}.${ext}`;
      const output = join(dist, packageName);
      const pending = mkdtempSync(join(dist, ".pack-"));
      try {
        const archive = join(pending, `package.${ext}`);
        const packCmd = ["pack", staging];
        if (!options.unsigned) {
          packCmd.push("--key", key, "--publisher", signingPublisher);
        }
        packCmd.push("--out", archive);
        runCli(packCmd);
        renameSync(archive, output);
        console.log(output);

        if (options.dist) {
          const bundleDir = join(pending, "bundle");
          mkdirSync(bundleDir, { recursive: true });
          copyFileSync(output, join(bundleDir, packageName));
          const zipEntries: ZipEntryInput[] = [{ name: `${baseName}/${packageName}`, data: readFileSync(output) }];
          if (!options.noIndex && !options.unsigned) {
            const indexPath = join(bundleDir, "marketplace-index.json");
            runCli([
              "index",
              bundleDir,
              "--publisher",
              signingPublisher,
              "--name",
              publisherDisplayName(signingPublisher),
              "--key",
              key,
              "--out",
              indexPath,
            ]);
            zipEntries.push({ name: `${baseName}/marketplace-index.json`, data: readFileSync(indexPath) });
          } else if (!options.noIndex && options.unsigned) {
            console.log("Skipping marketplace-index.json because --unsigned package has no publisher signature.");
          }
          if (licenseFile) {
            zipEntries.push({ name: `${baseName}/${basename(licenseFile)}`, data: readFileSync(licenseFile) });
          }
          const zipOut = options.out ? resolve(callerCwd, options.out) : join(dist, `${baseName}-dist.zip`);
          mkdirSync(dirname(zipOut), { recursive: true });
          const zipBuf = createMinimalZip(zipEntries);
          writeFileSync(zipOut, zipBuf);
          console.log(
            `-> ${zipOut} (${formatBytes(zipBuf.length)}, ${zipEntries.map((e) => basename(e.name)).join(" + ")})`,
          );
        }
      } finally {
        rmSync(pending, { recursive: true, force: true });
      }
    }
  } finally {
    rmSync(staging, { recursive: true, force: true });
  }
}

function main(args: string[]) {
  const pluginArg = extractPluginArg(args);
  const resolved = resolvePluginLocation(pluginArg, worktreeRoot);
  const manifest = readFileSync(join(resolved.dir, "plugin.toml"), "utf8");
  const programs = new Map([...manifest.matchAll(targetPattern)].map((match) => [match[1]!, match[2]!]));
  const supported = [...programs.keys()];
  const options = parsePackArgs(args, supported);

  const isProSidecarPlugin =
    resolved.tier === "pro" &&
    existsSync(join(resolved.dir, "agent/Cargo.toml")) &&
    existsSync(join(resolved.dir, "wasm/Cargo.toml"));

  if (isProSidecarPlugin) {
    packBrowserProPlugin(resolved, manifest, programs, options);
  } else {
    packStandardPlugin(resolved, manifest, options);
  }
}

if (import.meta.main) {
  try {
    main(process.argv.slice(2));
  } catch (error) {
    console.error(error instanceof Error ? error.message : "Plugin packaging failed");
    process.exitCode = 1;
  }
}
