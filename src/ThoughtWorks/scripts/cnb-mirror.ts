/**
 * Mirrors downloaded GitHub release assets to an explicitly configured CNB repository.
 * CNB_REPO and GITHUB_REPO are required; no product-name-derived repository is assumed.
 * `node scripts/cnb-mirror.ts <tag> <dir>` validates and previews locally, without network.
 * Add --apply to upload (CNB_TOKEN required), and --prune to also delete old releases/tags.
 * <dir> contains the assets, latest.json and release.json (body/isPrerelease).
 * Assets are verified before latest.json is uploaded; uploads overwrite safely on reruns.
 */
import { openAsBlob, readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

export const KEEP = 10;
export const API_TIMEOUT_MS = 30_000;
export const UPLOAD_TIMEOUT_MS = 10 * 60_000;
const PARALLEL = 4;
const MANIFEST = "latest.json";
const RELEASE_INFO = "release.json";
const API_ORIGIN = "https://api.cnb.cool";

export interface Repositories {
  cnbRepo: string;
  githubRepo: string;
}

export interface MirrorOptions extends Repositories {
  tag: string;
  dir: string;
  apply: boolean;
  prune: boolean;
  token?: string;
}

interface Manifest {
  version: string;
  notes?: string;
  pub_date?: string;
  platforms: Record<string, { signature: string; url: string }>;
}

interface CnbRelease {
  id: string;
  tag_name: string;
  created_at: string;
}

export interface MirrorDependencies {
  fetch: typeof fetch;
  log?: (message: string) => void;
  sleep?: (ms: number) => Promise<void>;
  apiTimeoutMs?: number;
  uploadTimeoutMs?: number;
}

class PolicyError extends Error {}

function repository(value: string | undefined, name: string): string {
  if (!value || value !== value.trim()) throw new PolicyError(`${name} must be explicitly set to a repository path`);
  const parts = value.split("/");
  if (
    parts.length < 2 ||
    (name === "GITHUB_REPO" && parts.length !== 2) ||
    parts.some((part) => !/^[A-Za-z0-9][A-Za-z0-9._-]*$/.test(part))
  ) {
    throw new PolicyError(`${name} must be a repository path, not a URL (GitHub: owner/repo; CNB: group/repo)`);
  }
  return value;
}

function routePart(value: string): string {
  if (!/^[A-Za-z0-9][A-Za-z0-9._+-]*$/.test(value) || value.trim() !== value) {
    throw new PolicyError("release tag/id must be a nonempty path segment without separators or URL escapes");
  }
  return encodeURIComponent(value);
}

/** No environment or CLI side effects at import time. Pruning always requires both flags. */
export function parseArgs(args: string[], env: Record<string, string | undefined>): MirrorOptions {
  const flags = new Set<string>();
  const positional: string[] = [];
  for (const arg of args) {
    if (!arg.startsWith("--")) positional.push(arg);
    else if (!["--apply", "--prune", "--dry-run"].includes(arg) || flags.has(arg)) {
      throw new PolicyError("unknown or duplicate mirror option");
    } else flags.add(arg);
  }
  if (positional.length !== 2)
    throw new PolicyError("usage: cnb-mirror.ts <tag> <dir> [--apply [--prune] | --dry-run]");
  if (flags.has("--dry-run") && flags.has("--apply")) throw new PolicyError("--dry-run and --apply are exclusive");
  if (flags.has("--prune") && !flags.has("--apply")) throw new PolicyError("--prune requires explicit --apply");
  const options: MirrorOptions = {
    cnbRepo: repository(env.CNB_REPO, "CNB_REPO"),
    githubRepo: repository(env.GITHUB_REPO, "GITHUB_REPO"),
    tag: positional[0]!,
    dir: positional[1]!,
    apply: flags.has("--apply"),
    prune: flags.has("--prune"),
  };
  routePart(options.tag);
  if (options.apply) options.token = checkedToken(env.CNB_TOKEN);
  return options;
}

function checkedToken(token: string | undefined): string {
  const value = token?.trim();
  if (!value || /[\r\n]/.test(value))
    throw new PolicyError("CNB_TOKEN is required for --apply and must be a single line");
  return value;
}

/** Only this origin and repository's API namespace may receive the CNB Bearer token. */
export function cnbApiUrl(repo: string, path: string): string {
  repository(repo, "CNB_REPO");
  let url: URL;
  try {
    url = new URL(path.startsWith("/-/") ? `${API_ORIGIN}/${repo}${path}` : path);
  } catch {
    throw new PolicyError("invalid CNB API URL");
  }
  if (
    url.origin !== API_ORIGIN ||
    url.username ||
    url.password ||
    url.hash ||
    !url.pathname.startsWith(`/${repo}/-/`)
  ) {
    throw new PolicyError("CNB token URL must be HTTPS api.cnb.cool within the configured repository API prefix");
  }
  // Reject encoded path separators, traversal and double-encoding before a proxy/server
  // can interpret the path differently from URL. Queries on verification URLs are allowed.
  for (const segment of url.pathname.split("/")) {
    let decoded: string;
    try {
      decoded = decodeURIComponent(segment);
    } catch {
      throw new PolicyError("invalid CNB API path encoding");
    }
    if (decoded === "." || decoded === ".." || /[/\\%]/.test(decoded)) {
      throw new PolicyError("ambiguous CNB API path encoding");
    }
  }
  return url.href;
}

function uploadUrl(value: string): string {
  let url: URL;
  try {
    url = new URL(value);
  } catch {
    throw new PolicyError("invalid upload URL");
  }
  if (url.protocol !== "https:" || url.username || url.password || url.hash) {
    throw new PolicyError("upload URL must be HTTPS without credentials or a fragment");
  }
  return url.href;
}

/** Move only this configured GitHub release's asset URLs, preserving signatures. */
export function mirrorManifest(manifest: Manifest, tag: string, repos: Repositories): Manifest {
  const github = repository(repos.githubRepo, "GITHUB_REPO");
  const cnb = repository(repos.cnbRepo, "CNB_REPO");
  const encodedTag = routePart(tag);
  const from = `https://github.com/${github}/releases/download/${encodedTag}/`;
  const to = `https://cnb.cool/${cnb}/-/releases/download/${encodedTag}/`;
  if (
    !manifest ||
    typeof manifest.version !== "string" ||
    !manifest.platforms ||
    typeof manifest.platforms !== "object"
  ) {
    throw new PolicyError("latest.json must contain a version and platforms");
  }
  const platforms: Manifest["platforms"] = {};
  for (const [key, entry] of Object.entries(manifest.platforms)) {
    if (!entry || typeof entry.signature !== "string" || typeof entry.url !== "string" || !entry.url.startsWith(from)) {
      throw new PolicyError(`${key}: expected a signed asset of the configured GitHub release`);
    }
    assetName(entry.url.slice(from.length));
    platforms[key] = { ...entry, url: to + entry.url.slice(from.length) };
  }
  if (Object.keys(platforms).length === 0) throw new PolicyError("latest.json has no platforms");
  return { ...manifest, platforms };
}

function assetName(encoded: string): string {
  let name: string;
  try {
    name = decodeURIComponent(encoded);
  } catch {
    throw new PolicyError("invalid asset URL encoding");
  }
  // Reject C0 controls and DEL as well as separators in untrusted asset filenames.
  // eslint-disable-next-line no-control-regex
  if (!name || name === "." || name === ".." || /[/\\?#\x00-\x1f\x7f]/.test(name)) {
    throw new PolicyError("asset URL must name one local release file without query or fragment");
  }
  return name;
}

/** Releases beyond the newest `keep` (by creation time), never `current`. */
export function releasesToPrune(releases: CnbRelease[], current: string, keep = KEEP): CnbRelease[] {
  if (!Number.isInteger(keep) || keep < 1) throw new PolicyError("retention must keep at least one release");
  for (const release of releases) {
    if (
      !release ||
      typeof release.id !== "string" ||
      typeof release.tag_name !== "string" ||
      typeof release.created_at !== "string" ||
      !Number.isFinite(Date.parse(release.created_at))
    ) {
      throw new PolicyError("invalid CNB release list; refusing to prune");
    }
    routePart(release.id);
    routePart(release.tag_name);
  }
  const newest = [...releases].sort((a, b) => Date.parse(b.created_at) - Date.parse(a.created_at));
  return newest.slice(keep).filter((release) => release.tag_name !== current);
}

function localPlan(options: MirrorOptions) {
  repository(options.cnbRepo, "CNB_REPO");
  repository(options.githubRepo, "GITHUB_REPO");
  routePart(options.tag);
  if (options.prune && !options.apply) throw new PolicyError("--prune requires explicit --apply");
  const info = JSON.parse(readFileSync(join(options.dir, RELEASE_INFO), "utf8")) as {
    body?: string;
    isPrerelease?: boolean;
  };
  if (
    !info ||
    (info.body !== undefined && typeof info.body !== "string") ||
    (info.isPrerelease !== undefined && typeof info.isPrerelease !== "boolean")
  ) {
    throw new PolicyError("release.json must contain a string body and boolean isPrerelease when provided");
  }
  const manifest = JSON.parse(readFileSync(join(options.dir, MANIFEST), "utf8")) as Manifest;
  const mirrored = mirrorManifest(manifest, options.tag, options);
  const assets = readdirSync(options.dir, { withFileTypes: true })
    .filter((entry) => entry.name !== MANIFEST && entry.name !== RELEASE_INFO && entry.isFile())
    .map((entry) => entry.name)
    .sort();
  for (const entry of Object.values(mirrored.platforms)) {
    const name = assetName(entry.url.slice(entry.url.lastIndexOf("/") + 1));
    if (!assets.includes(name)) throw new PolicyError("latest.json references a missing local asset");
  }
  return { info, mirrored, assets };
}

/** All network is injected. Dry-run validates local inputs and makes zero requests. */
export async function runMirror(options: MirrorOptions, deps: MirrorDependencies): Promise<void> {
  const plan = localPlan(options);
  const log = deps.log ?? console.log;
  log(
    `${options.apply ? "APPLY" : "DRY-RUN"}: GitHub ${options.githubRepo} -> CNB ${options.cnbRepo}, tag ${options.tag}`,
  );
  log(
    `${plan.assets.length} assets, then ${MANIFEST}; prune ${options.prune ? `enabled (keep ${KEEP}, protect current tag)` : "disabled"}`,
  );
  for (const name of [...plan.assets, MANIFEST]) log(`planned upload: ${name}`);
  if (!options.apply) return;

  const token = checkedToken(options.token);
  const apiTimeout = deps.apiTimeoutMs ?? API_TIMEOUT_MS;
  const uploadTimeout = deps.uploadTimeoutMs ?? UPLOAD_TIMEOUT_MS;
  for (const timeout of [apiTimeout, uploadTimeout]) {
    if (!Number.isInteger(timeout) || timeout <= 0) throw new PolicyError("request timeout must be a positive integer");
  }
  const sleep = deps.sleep ?? ((ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms)));

  async function api<T>(method: string, path: string, body?: unknown): Promise<T | null> {
    const url = cnbApiUrl(options.cnbRepo, path);
    const res = await deps.fetch(url, {
      method,
      headers: {
        authorization: `Bearer ${token}`,
        accept: "application/vnd.cnb.api+json",
        ...(body === undefined ? {} : { "content-type": "application/json" }),
      },
      body: body === undefined ? undefined : JSON.stringify(body),
      signal: AbortSignal.timeout(apiTimeout),
      redirect: "error",
    });
    if (res.status === 404 && method === "GET") {
      await res.body?.cancel();
      return null;
    }
    if (!res.ok) {
      await res.body?.cancel();
      throw new Error(`CNB API ${method}: HTTP ${res.status}`);
    }
    const text = await res.text();
    return text ? (JSON.parse(text) as T) : null;
  }

  async function withRetry(what: string, run: () => Promise<void>) {
    for (let attempt = 1; ; attempt++) {
      try {
        // oxlint-disable-next-line no-await-in-loop -- retry attempts must run sequentially
        await run();
        return;
      } catch (error) {
        if (error instanceof PolicyError || attempt >= 3) throw error;
        // Fetch errors can contain signed URLs. Do not echo them, response bodies or secrets.
        log(`${what}: request failed; retrying (${attempt}/2)`);
        // oxlint-disable-next-line no-await-in-loop -- backoff delay before next retry attempt
        await sleep(5000 * attempt);
      }
    }
  }

  async function upload(releaseId: string, name: string, file: Blob) {
    const target = await api<{ upload_url: string; verify_url: string }>(
      "POST",
      `/-/releases/${routePart(releaseId)}/asset-upload-url`,
      { asset_name: name, size: file.size, overwrite: true },
    );
    if (!target || typeof target.upload_url !== "string" || typeof target.verify_url !== "string") {
      throw new PolicyError("invalid CNB upload target");
    }
    // Validate both destinations before transmitting any asset bytes. A presigned storage
    // URL may use another HTTPS origin, but it must never receive the CNB token.
    const putUrl = uploadUrl(target.upload_url);
    const verifyUrl = cnbApiUrl(options.cnbRepo, target.verify_url);
    const put = await deps.fetch(putUrl, {
      method: "PUT",
      body: file,
      signal: AbortSignal.timeout(uploadTimeout),
      redirect: "error",
    });
    await put.body?.cancel();
    if (!put.ok) throw new Error(`asset upload: HTTP ${put.status}`);
    await api("POST", verifyUrl);
  }

  const existing = await api<CnbRelease>("GET", `/-/releases/tags/${routePart(options.tag)}`);
  const release =
    existing ??
    (await api<CnbRelease>("POST", "/-/releases", {
      tag_name: options.tag,
      target_commitish: "main",
      name: options.tag,
      body: plan.info.body ?? "",
      prerelease: plan.info.isPrerelease ?? false,
      make_latest: plan.info.isPrerelease ? "false" : "true",
    }));
  if (!release || typeof release.id !== "string") throw new PolicyError("CNB release has no valid id");
  routePart(release.id);

  const queue = [...plan.assets];
  let stopped = false;
  const worker = async () => {
    try {
      for (let name = queue.shift(); name && !stopped; name = queue.shift()) {
        // oxlint-disable-next-line no-await-in-loop -- concurrency is already bounded by PARALLEL workers draining the queue
        await withRetry(name, async () => upload(release.id, name, await openAsBlob(join(options.dir, name))));
        log(`uploaded ${name}`);
      }
    } catch (error) {
      stopped = true;
      throw error;
    }
  };
  // Wait for in-flight workers before returning a failure; never upload the manifest or
  // prune after any asset failed verification.
  const results = await Promise.allSettled(Array.from({ length: PARALLEL }, worker));
  for (const result of results) if (result.status === "rejected") throw result.reason;
  const blob = new Blob([JSON.stringify(plan.mirrored, null, 2)], { type: "application/json" });
  await withRetry(MANIFEST, () => upload(release.id, MANIFEST, blob));
  log(`uploaded ${MANIFEST}`);

  if (!options.prune) return;
  const releases = await api<CnbRelease[]>("GET", "/-/releases?page_size=100");
  if (!Array.isArray(releases)) throw new PolicyError("invalid CNB release list; refusing to prune");
  for (const old of releasesToPrune(releases, options.tag)) {
    // oxlint-disable-next-line no-await-in-loop -- a failed release deletion must stop the remaining prunes
    await api("DELETE", `/-/releases/${routePart(old.id)}`);
    // oxlint-disable-next-line no-await-in-loop -- the tag is removed after its release
    await api("DELETE", `/-/git/tags/${routePart(old.tag_name)}`);
    log(`removed release and tag ${old.tag_name}`);
  }
}

async function main() {
  await runMirror(parseArgs(process.argv.slice(2), process.env), { fetch });
}

if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) {
  main().catch((error: unknown) => {
    // Unexpected transport errors may embed signed URLs; only policy errors are safe to print.
    console.error(
      error instanceof PolicyError ? error.message : "CNB mirror failed; no further uploads or pruning will run",
    );
    process.exit(1);
  });
}
