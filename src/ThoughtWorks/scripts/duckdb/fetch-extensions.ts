// Fetches the DuckDB extensions the app ships (plans/4.md §7.3) into
// src-tauri/resources/duckdb/extensions/<version>/<platform>/, verified against
// extensions.lock.json. Runs before `pnpm tauri dev` / `build` (scripts/tauri.ts);
// files already present with the locked hash are kept, so it is offline after the first run.
//
//   node scripts/duckdb/fetch-extensions.ts             this machine's platform
//   node scripts/duckdb/fetch-extensions.ts --all       every locked platform (release CI)
//   node scripts/duckdb/fetch-extensions.ts --platform linux_amd64_musl
//
// THOUGHTWORKS_DUCKDB_EXT_DIR=<dir> copies from a local folder laid out like the output
// (or holding `<name>.duckdb_extension[.gz]` files) instead of downloading.
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { gunzipSync } from "node:zlib";

interface Hashes {
  gz: string;
  file: string;
}
interface Lock {
  duckdb: string;
  extensions: Record<string, { source: string; platforms: Record<string, Hashes> }>;
}

const here = dirname(fileURLToPath(import.meta.url));
export const root = resolve(here, "../..");
export const lockPath = join(here, "extensions.lock.json");
export const outRoot = join(root, "src-tauri/resources/duckdb/extensions");

export function readLock(): Lock {
  return JSON.parse(readFileSync(lockPath, "utf8")) as Lock;
}

/** DuckDB's platform name for a Node `process.platform` / `process.arch`. */
export function duckdbPlatform(platform = process.platform, arch = process.arch, musl = false): string {
  const cpu = arch === "arm64" ? "arm64" : arch === "x64" ? "amd64" : null;
  if (!cpu) throw new Error(`no DuckDB extensions for architecture ${arch}`);
  if (platform === "darwin") return `osx_${cpu}`;
  if (platform === "linux") return `linux_${cpu}${musl ? "_musl" : ""}`;
  if (platform === "win32" && cpu === "amd64") return "windows_amd64";
  throw new Error(`no DuckDB extensions for ${platform}/${arch}`);
}

const sha256 = (data: Uint8Array) => createHash("sha256").update(data).digest("hex");

async function obtain(name: string, platform: string, version: string, source: string): Promise<Uint8Array> {
  const local = process.env.THOUGHTWORKS_DUCKDB_EXT_DIR;
  if (local) {
    for (const candidate of [
      join(local, version, platform, `${name}.duckdb_extension`),
      join(local, version, platform, `${name}.duckdb_extension.gz`),
      join(local, platform, `${name}.duckdb_extension`),
      join(local, platform, `${name}.duckdb_extension.gz`),
      join(local, `${name}.duckdb_extension`),
      join(local, `${name}.duckdb_extension.gz`),
    ]) {
      if (existsSync(candidate)) return readFileSync(candidate);
    }
    throw new Error(`${name} for ${platform} not found in THOUGHTWORKS_DUCKDB_EXT_DIR=${local}`);
  }
  const url = `${source}/${version}/${platform}/${name}.duckdb_extension.gz`;
  const response = await fetch(url);
  if (!response.ok) throw new Error(`${url}: HTTP ${response.status}`);
  return new Uint8Array(await response.arrayBuffer());
}

/** Writes `<out>/<version>/<platform>/<name>.duckdb_extension`; true when it downloaded or copied. */
export async function ensure(lock: Lock, name: string, platform: string, out = outRoot): Promise<boolean> {
  const ext = lock.extensions[name];
  const hashes = ext?.platforms[platform];
  if (!ext || !hashes) throw new Error(`${name} is not locked for ${platform}`);
  const target = join(out, lock.duckdb, platform, `${name}.duckdb_extension`);
  if (existsSync(target) && sha256(readFileSync(target)) === hashes.file) return false;
  let data = await obtain(name, platform, lock.duckdb, ext.source);
  // The download is gzip; a local file may be either.
  if (data[0] === 0x1f && data[1] === 0x8b) {
    if (!process.env.THOUGHTWORKS_DUCKDB_EXT_DIR && sha256(data) !== hashes.gz) {
      throw new Error(`${name} (${platform}): download sha256 ${sha256(data)} != locked ${hashes.gz}`);
    }
    data = gunzipSync(data);
  }
  const got = sha256(data);
  if (got !== hashes.file) throw new Error(`${name} (${platform}): sha256 ${got} != locked ${hashes.file}`);
  mkdirSync(dirname(target), { recursive: true });
  writeFileSync(`${target}.tmp`, data);
  renameSync(`${target}.tmp`, target);
  return true;
}

export async function fetchExtensions(platforms: string[], out = outRoot): Promise<void> {
  const lock = readLock();
  for (const platform of platforms) {
    for (const name of Object.keys(lock.extensions)) {
      // oxlint-disable-next-line no-await-in-loop -- fetch extensions sequentially to avoid saturating mirrors
      const fetched = await ensure(lock, name, platform, out);
      console.log(`duckdb ${lock.duckdb} ${name} ${platform}: ${fetched ? "fetched" : "up to date"}`);
    }
  }
}

function platformsFromArgs(args: string[]): string[] {
  if (args.includes("--all")) return Object.keys(Object.values(readLock().extensions)[0]!.platforms);
  const named = args.flatMap((a, i) => (a === "--platform" && args[i + 1] ? [args[i + 1]!] : []));
  return named.length ? named : [duckdbPlatform()];
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  fetchExtensions(platformsFromArgs(process.argv.slice(2))).catch((error: unknown) => {
    console.error(error instanceof Error ? error.message : error);
    process.exitCode = 1;
  });
}
