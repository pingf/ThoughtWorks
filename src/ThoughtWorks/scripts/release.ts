/**
 * Unified local & quick release runner for ThoughtWorks.
 *
 * Usage:
 *   pnpm release                  # Full hardened release build (host arch DMG) + audit + SHA-256
 *   pnpm release:quick            # Fast hardened release build (--fast, 16 codegen units)
 *   pnpm release:arm64            # Apple Silicon release DMG
 *   pnpm release:arm64:quick      # Apple Silicon quick release DMG
 *   pnpm release:universal        # macOS Universal release DMG
 *   pnpm release:patch            # Bump patch version + full release DMG
 *   pnpm release:quick:patch      # Bump patch version + quick release DMG
 *   pnpm release:notarize         # Release DMG + Apple Notarization & Staple
 *   pnpm release:dry              # Print resolved release plan without compiling
 *
 * Extra flags (pass after `--` with pnpm):
 *   --fast                        Fast ThinLTO build (opt-level 2, 16 codegen units)
 *   --version <x.y.z|patch|minor|major>  Bump version via release-prepare.ts before building
 *   --arch <host|arm64|x64|universal>    Target macOS architecture (default: host)
 *   --bundles <dmg|app|all>              Bundle format (default: dmg on macOS, all elsewhere)
 *   --updater                     Generate Tauri updater artifacts (.tar.gz + .sig)
 *   --notarize                    Submit DMG to Apple notarytool & staple ticket
 *   --open                        Reveal output bundle directory in Finder (macOS)
 *   --tag                         Commit `chore: v<version>` and create tag `v<version>` (with --version)
 *   --push                        Push commit and tag to origin (requires --tag)
 *   --no-verify                   Skip post-build hardening audit
 *   --dry-run                     Show resolved plan without running build commands
 */
import { createHash } from "node:crypto";
import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, readdirSync, statSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { cargoTargetDir } from "./dogfood.ts";
import { parseVersion } from "./release-prepare.ts";

export type ReleaseArch = "host" | "arm64" | "x64" | "universal";
export type ReleaseBundles = "dmg" | "app" | "all";
export type VersionBump = "patch" | "minor" | "major";

export interface ReleaseOptions {
  fast: boolean;
  version?: string;
  arch: ReleaseArch;
  bundles: ReleaseBundles;
  updater: boolean;
  notarize: boolean;
  open: boolean;
  tag: boolean;
  push: boolean;
  verify: boolean;
  dryRun: boolean;
  help: boolean;
}

export interface HardeningAuditResult {
  ok: boolean;
  checks: Array<{ name: string; status: "pass" | "warn" | "fail"; detail: string }>;
}

const VALID_ARCHS = new Set<ReleaseArch>(["host", "arm64", "x64", "universal"]);
const VALID_BUNDLES = new Set<ReleaseBundles>(["dmg", "app", "all"]);

export function bumpSemver(current: string, bump: VersionBump): string {
  const parts = parseVersion(current).split(".").map((n) => Number.parseInt(n, 10));
  const major = parts[0] ?? 0;
  const minor = parts[1] ?? 0;
  const patch = parts[2] ?? 0;
  if (bump === "major") return `${major + 1}.0.0`;
  if (bump === "minor") return `${major}.${minor + 1}.0`;
  return `${major}.${minor}.${patch + 1}`;
}

export function resolveNextVersion(current: string, spec: string): string {
  if (spec === "patch" || spec === "minor" || spec === "major") {
    return bumpSemver(current, spec);
  }
  return parseVersion(spec);
}

export function parseReleaseArgs(
  rawArgs: readonly string[],
  platform: NodeJS.Platform = process.platform,
  env: NodeJS.ProcessEnv = process.env,
): ReleaseOptions {
  const opts: ReleaseOptions = {
    fast: false,
    arch: "host",
    bundles: platform === "darwin" ? "dmg" : "all",
    updater: Boolean(env.TAURI_SIGNING_PRIVATE_KEY),
    notarize: env.RELEASE_NOTARIZE === "1",
    open: false,
    tag: false,
    push: false,
    verify: true,
    dryRun: false,
    help: false,
  };

  const args = rawArgs.filter((arg) => arg !== "--");
  for (let i = 0; i < args.length; i++) {
    const arg = args[i]!;
    if (arg === "--fast" || arg === "--quick") {
      opts.fast = true;
    } else if (arg === "--updater") {
      opts.updater = true;
    } else if (arg === "--no-updater") {
      opts.updater = false;
    } else if (arg === "--notarize") {
      opts.notarize = true;
    } else if (arg === "--open") {
      opts.open = true;
    } else if (arg === "--tag") {
      opts.tag = true;
    } else if (arg === "--push") {
      opts.push = true;
    } else if (arg === "--no-verify") {
      opts.verify = false;
    } else if (arg === "--verify") {
      opts.verify = true;
    } else if (arg === "--dry-run") {
      opts.dryRun = true;
    } else if (arg === "-h" || arg === "--help") {
      opts.help = true;
    } else if (arg === "--version" || arg === "-v") {
      const next = args[++i];
      if (!next) throw new Error("--version requires a value (e.g. 0.1.1, patch, minor, major)");
      opts.version = next;
    } else if (arg.startsWith("--version=")) {
      opts.version = arg.slice("--version=".length);
    } else if (arg === "--arch") {
      const next = args[++i] as ReleaseArch | undefined;
      if (!next || !VALID_ARCHS.has(next)) {
        throw new Error(`--arch must be one of: host, arm64, x64, universal (got ${next ?? "nothing"})`);
      }
      opts.arch = next;
    } else if (arg.startsWith("--arch=")) {
      const next = arg.slice("--arch=".length) as ReleaseArch;
      if (!VALID_ARCHS.has(next)) {
        throw new Error(`--arch must be one of: host, arm64, x64, universal (got ${next})`);
      }
      opts.arch = next;
    } else if (arg === "--arm64" || arg === "--apple-silicon") {
      opts.arch = "arm64";
    } else if (arg === "--x64" || arg === "--intel") {
      opts.arch = "x64";
    } else if (arg === "--universal") {
      opts.arch = "universal";
    } else if (arg === "--bundles") {
      const next = args[++i] as ReleaseBundles | undefined;
      if (!next || !VALID_BUNDLES.has(next)) {
        throw new Error(`--bundles must be one of: dmg, app, all (got ${next ?? "nothing"})`);
      }
      opts.bundles = next;
    } else if (arg.startsWith("--bundles=")) {
      const next = arg.slice("--bundles=".length) as ReleaseBundles;
      if (!VALID_BUNDLES.has(next)) {
        throw new Error(`--bundles must be one of: dmg, app, all (got ${next})`);
      }
      opts.bundles = next;
    } else {
      throw new Error(`Unknown release option: ${arg}`);
    }
  }

  if (opts.push && !opts.tag) {
    throw new Error("--push requires --tag");
  }
  if (opts.tag && !opts.version) {
    throw new Error("--tag requires --version <x.y.z|patch|minor|major>");
  }

  return opts;
}

export function targetTripleForArch(
  arch: ReleaseArch,
  platform: NodeJS.Platform = process.platform,
): string | undefined {
  if (platform !== "darwin") return undefined;
  if (arch === "arm64") return "aarch64-apple-darwin";
  if (arch === "x64") return "x86_64-apple-darwin";
  if (arch === "universal") return "universal-apple-darwin";
  return undefined;
}

export function buildTauriReleaseArgs(opts: ReleaseOptions, platform: NodeJS.Platform = process.platform): string[] {
  const args = ["scripts/tauri.ts", "build"];
  if (opts.fast) args.push("--fast");
  if (platform === "darwin") {
    if (opts.arch === "arm64") args.push("--apple-silicon");
    else if (opts.arch === "x64") args.push("--intel");
    else if (opts.arch === "universal") args.push("--universal");
  }
  if (opts.bundles !== "all") {
    args.push("--bundles", opts.bundles);
  }
  if (!opts.updater) {
    args.push("--config", JSON.stringify({ bundle: { createUpdaterArtifacts: false } }));
  }
  return args;
}

export function bundleDirFor(
  targetDir: string,
  arch: ReleaseArch,
  platform: NodeJS.Platform = process.platform,
): string {
  const triple = targetTripleForArch(arch, platform);
  return triple ? join(targetDir, triple, "release", "bundle") : join(targetDir, "release", "bundle");
}

function runChecked(command: string, args: string[], cwd: string, env: NodeJS.ProcessEnv = process.env): void {
  const result = spawnSync(command, args, { cwd, env, stdio: "inherit" });
  if (result.error) throw result.error;
  if (result.status !== 0) {
    throw new Error(`Command failed (${result.status ?? "signal"}): ${command} ${args.join(" ")}`);
  }
}

function sha256File(filePath: string): string {
  return createHash("sha256").update(readFileSync(filePath)).digest("hex");
}

function formatSizeMb(bytes: number): string {
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
}

/** Verifies Phase-1 hardening guarantees on `dist/` and (when present) the macOS `.app` bundle. */
export function auditHardening(root: string, bundleDir: string, platform: NodeJS.Platform = process.platform): HardeningAuditResult {
  const checks: HardeningAuditResult["checks"] = [];

  // 1. Frontend dist/ has zero .map files
  const distDir = join(root, "dist");
  if (existsSync(distDir)) {
    const maps = readdirSync(distDir, { recursive: true, encoding: "utf8" }).filter((f) => f.endsWith(".map"));
    checks.push(
      maps.length === 0
        ? { name: "frontend-no-sourcemaps", status: "pass", detail: "dist/ contains 0 .map files" }
        : { name: "frontend-no-sourcemaps", status: "fail", detail: `Found .map files in dist/: ${maps.slice(0, 5).join(", ")}` },
    );

    const assetsDir = join(distDir, "assets");
    if (existsSync(assetsDir)) {
      const files = readdirSync(assetsDir).filter((f) => f.endsWith(".js") || f.endsWith(".css"));
      const readable = files.filter((f) => /^[A-Z][A-Za-z]+-/.test(f));
      checks.push(
        readable.length === 0
          ? { name: "frontend-hashed-chunks", status: "pass", detail: `${files.length} hashed JS/CSS assets` }
          : { name: "frontend-hashed-chunks", status: "warn", detail: `Readable chunk names found: ${readable.slice(0, 5).join(", ")}` },
      );
    }
  } else {
    checks.push({ name: "frontend-no-sourcemaps", status: "warn", detail: "dist/ not found" });
  }

  // 2. macOS binary & entitlements verification
  if (platform === "darwin") {
    const appDir = join(bundleDir, "macos");
    const appName = existsSync(appDir) ? readdirSync(appDir).find((f) => f.endsWith(".app")) : undefined;
    const binPath = appName ? join(appDir, appName, "Contents", "MacOS", "thoughtworks") : undefined;
    if (binPath && existsSync(binPath)) {
      const binBuf = readFileSync(binPath);
      const hasBridge = binBuf.includes("tauri_plugin_mcp_bridge") || binBuf.includes("mcp-bridge:default");
      checks.push(
        hasBridge
          ? { name: "rust-no-mcp-bridge", status: "fail", detail: "Found mcp-bridge reference inside release binary" }
          : { name: "rust-no-mcp-bridge", status: "pass", detail: "No mcp-bridge compiled into release binary" },
      );

      const hasLocalRoot = binBuf.includes(root);
      checks.push(
        hasLocalRoot
          ? { name: "rust-no-local-paths", status: "warn", detail: `Found local checkout path (${root}) inside binary` }
          : { name: "rust-no-local-paths", status: "pass", detail: "No local checkout path leaked in binary" },
      );

      const signCheck = spawnSync("codesign", ["-dv", "--entitlements", "-", "--xml", join(appDir, appName!)], {
        encoding: "utf8",
      });
      const combined = `${signCheck.stdout ?? ""}\n${signCheck.stderr ?? ""}`;
      if (combined.includes("allow-dyld-environment-variables")) {
        checks.push({
          name: "macos-entitlements",
          status: "fail",
          detail: "allow-dyld-environment-variables is still present in signed entitlements",
        });
      } else if (combined.includes("Signature=adhoc") || signCheck.status !== 0) {
        checks.push({
          name: "macos-signing",
          status: "warn",
          detail: "Ad-hoc / unsigned local build (set APPLE_SIGNING_IDENTITY for Developer ID + Hardened Runtime)",
        });
      } else if (combined.includes("flags=0x10000(runtime)")) {
        checks.push({
          name: "macos-signing",
          status: "pass",
          detail: "Developer ID signed with Hardened Runtime and no dyld injection entitlement",
        });
      } else {
        checks.push({
          name: "macos-signing",
          status: "warn",
          detail: "Signed without Hardened Runtime flag (0x10000)",
        });
      }
    }
  }

  return { ok: checks.every((c) => c.status !== "fail"), checks };
}

const TAURI_NOTARY_ENV_KEYS = [
  "APPLE_ID",
  "APPLE_PASSWORD",
  "APPLE_TEAM_ID",
  "APPLE_API_KEY",
  "APPLE_API_ISSUER",
  "APPLE_API_KEY_PATH",
] as const;

/**
 * Builds the environment passed to `tauri build`:
 * - Strips `TAURI_SOURCEMAP` so sourcemaps are never leaked into production bundles.
 * - Strips Tauri's auto-notarization credentials so `tauri build` never silently runs an
 *   un-retried `.app` notarization (including on `Apple Development` dev-signed builds or
 *   double-notarizing when `release.ts` handles `--notarize` in step 4).
 */
export function buildTauriBuildEnv(env: NodeJS.ProcessEnv = process.env): NodeJS.ProcessEnv {
  const buildEnv: NodeJS.ProcessEnv = { ...env };
  delete buildEnv.TAURI_SOURCEMAP;
  for (const key of TAURI_NOTARY_ENV_KEYS) {
    delete buildEnv[key];
  }
  return buildEnv;
}

export function isTransientNotaryError(output: string): boolean {
  return /HTTP status code:\s*5\d\d|Internal Server Error|Service Unavailable|Bad Gateway|Gateway Timeout|Please try again at a later time|NSURLErrorDomain|Could not resolve host|timed out|connection reset/i.test(
    output,
  );
}

function sleepSync(ms: number): void {
  Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, ms);
}

function notarizeMacDmgs(dmgPaths: readonly string[], env: NodeJS.ProcessEnv): void {
  const profile = env.APPLE_NOTARY_PROFILE;
  const appleId = env.APPLE_ID;
  const password = env.APPLE_PASSWORD;
  const teamId = env.APPLE_TEAM_ID;
  if (!profile && !(appleId && password && teamId)) {
    throw new Error(
      "Notarization requested, but credentials are missing. Set APPLE_NOTARY_PROFILE (recommended keychain profile) or APPLE_ID + APPLE_PASSWORD + APPLE_TEAM_ID.",
    );
  }
  const maxAttempts = 3;
  for (const dmg of dmgPaths) {
    const submitArgs = profile
      ? ["notarytool", "submit", dmg, "--keychain-profile", profile, "--wait"]
      : ["notarytool", "submit", dmg, "--apple-id", appleId!, "--password", password!, "--team-id", teamId!, "--wait"];
    for (let attempt = 1; attempt <= maxAttempts; attempt++) {
      console.log(
        `\n[release] Submitting for Apple notarization (attempt ${attempt}/${maxAttempts}): ${dmg}`,
      );
      const result = spawnSync("xcrun", submitArgs, {
        cwd: process.cwd(),
        env,
        encoding: "utf8",
      });
      if (result.stdout) process.stdout.write(result.stdout);
      if (result.stderr) process.stderr.write(result.stderr);
      if (result.error) throw result.error;
      if (result.status === 0) break;

      const combined = `${result.stdout ?? ""}\n${result.stderr ?? ""}`;
      if (attempt < maxAttempts && isTransientNotaryError(combined)) {
        const delaySec = attempt * 10;
        console.warn(
          `[release] Apple notarization returned a transient server/network error; retrying in ${delaySec}s...`,
        );
        sleepSync(delaySec * 1000);
        continue;
      }
      throw new Error(`Command failed (${result.status ?? "signal"}): xcrun notarytool submit ${dmg}`);
    }
    console.log(`[release] Stapling notarization ticket: ${dmg}`);
    runChecked("xcrun", ["stapler", "staple", dmg], process.cwd(), env);
  }
}

function collectArtifacts(bundleDir: string): string[] {
  const artifacts: string[] = [];
  for (const sub of ["dmg", "macos", "msi", "nsis", "deb", "rpm", "appimage"]) {
    const dir = join(bundleDir, sub);
    if (!existsSync(dir)) continue;
    for (const entry of readdirSync(dir)) {
      const full = join(dir, entry);
      if (/\.(dmg|tar\.gz|sig|msi|exe|deb|rpm|AppImage)$/i.test(entry) && statSync(full).isFile()) {
        artifacts.push(full);
      }
    }
  }
  return artifacts.sort();
}

function printHelp(): void {
  console.log(`ThoughtWorks Release CLI

Commands:
  pnpm release                Full hardened release build (host arch DMG) + audit + SHA-256
  pnpm release:quick          Quick hardened release (--fast, 16 codegen units)
  pnpm release:arm64          Apple Silicon full release DMG
  pnpm release:arm64:quick    Apple Silicon quick release DMG
  pnpm release:universal      macOS Universal (arm64 + x64) full release DMG
  pnpm release:patch          Bump patch version + full release DMG
  pnpm release:quick:patch    Bump patch version + quick release DMG
  pnpm release:notarize       Full release DMG + Apple Notarization & Staple
  pnpm release:dry            Dry run: inspect plan without compiling

Options:
  --fast | --quick            Faster ThinLTO release (opt-level=2, codegen-units=16)
  --version <ver|patch|minor|major>  Bump app version before building
  --arch <host|arm64|x64|universal>  macOS target architecture
  --bundles <dmg|app|all>     Bundle output format
  --updater / --no-updater    Toggle Tauri updater artifacts
  --notarize                  Notarize & staple generated macOS DMGs
  --open                      Open output bundle folder in Finder (macOS)
  --tag                       Git commit & tag v<version> (requires --version)
  --push                      Push commit & tag to origin (requires --tag)
  --no-verify                 Skip post-build hardening audit
  --dry-run                   Print plan and exit`);
}

function main(): void {
  const opts = parseReleaseArgs(process.argv.slice(2));
  if (opts.help) {
    printHelp();
    return;
  }

  const root = resolve(fileURLToPath(new URL("..", import.meta.url)));
  const pkg = JSON.parse(readFileSync(join(root, "package.json"), "utf8")) as { version: string };
  const currentVersion = pkg.version;
  const nextVersion = opts.version ? resolveNextVersion(currentVersion, opts.version) : currentVersion;
  const targetDir = cargoTargetDir(root);
  const bundleDir = bundleDirFor(targetDir, opts.arch);
  const tauriArgs = buildTauriReleaseArgs(opts);
  const signedEnv = Boolean(process.env.APPLE_SIGNING_IDENTITY);
  const notarizeReady = Boolean(
    process.env.APPLE_NOTARY_PROFILE ||
      (process.env.APPLE_ID && process.env.APPLE_PASSWORD && process.env.APPLE_TEAM_ID),
  );

  console.log("=== ThoughtWorks Release Plan ===");
  console.log(`  Mode:          ${opts.fast ? "Quick Release (--fast)" : "Full Release (opt-level=3, cgu=1)"}`);
  console.log(`  Version:       ${opts.version ? `${currentVersion} -> ${nextVersion}` : currentVersion}`);
  console.log(`  Arch:          ${opts.arch}${targetTripleForArch(opts.arch) ? ` (${targetTripleForArch(opts.arch)})` : ""}`);
  console.log(`  Bundles:       ${opts.bundles} (updater: ${opts.updater ? "on" : "off"})`);
  console.log(`  Hardening:     no-sourcemaps, hashed-chunks, strip=symbols, path-remap, PT_DENY_ATTACH, no-mcp-bridge`);
  console.log(`  Code Signing:  ${signedEnv ? `Developer ID (${process.env.APPLE_SIGNING_IDENTITY})` : "Ad-hoc (set APPLE_SIGNING_IDENTITY for Developer ID)"}`);
  console.log(`  Notarization:  ${opts.notarize ? (notarizeReady ? "enabled" : "enabled (credentials required)") : "off (use --notarize)"}`);
  console.log(`  Output Dir:    ${bundleDir}`);
  console.log(`  Tauri Command: node ${tauriArgs.join(" ")}`);

  if (opts.dryRun) {
    console.log("\n[release] Dry run complete; no files were modified or built.");
    return;
  }

  // Fail fast before compiling if --notarize is requested with a non-notarizable personal dev certificate.
  if (opts.notarize && process.platform === "darwin") {
    const identity = (process.env.APPLE_SIGNING_IDENTITY ?? "").trim();
    if (/^(Apple Development|Mac Developer):/i.test(identity)) {
      throw new Error(
        `Apple notarization requires a "Developer ID Application" certificate, but APPLE_SIGNING_IDENTITY is "${identity}". Disable --notarize for local development builds or switch to a Developer ID Application certificate.`,
      );
    }
  }

  // 1. Optional version bump
  if (opts.version) {
    console.log(`\n[release] Bumping version to ${nextVersion} via release-prepare.ts...`);
    runChecked(process.execPath, ["scripts/release-prepare.ts", nextVersion], root);
  }

  // 2. Run hardened Tauri build (strip TAURI_SOURCEMAP and Tauri auto-notary env vars)
  const buildEnv = buildTauriBuildEnv(process.env);
  console.log("\n[release] Starting hardened Tauri release build...");
  runChecked(process.execPath, tauriArgs, root, buildEnv);

  // 3. Hardening audit
  if (opts.verify) {
    console.log("\n[release] Running post-build hardening audit...");
    const audit = auditHardening(root, bundleDir);
    for (const check of audit.checks) {
      const icon = check.status === "pass" ? "PASS" : check.status === "warn" ? "WARN" : "FAIL";
      console.log(`  [${icon}] ${check.name}: ${check.detail}`);
    }
    if (!audit.ok) {
      throw new Error("Post-build hardening audit failed. Aborting release.");
    }
  }

  // 4. Optional Apple Notarization + Stapling
  const artifacts = collectArtifacts(bundleDir);
  if (opts.notarize && process.platform === "darwin") {
    const dmgs = artifacts.filter((f) => f.endsWith(".dmg"));
    if (!dmgs.length) throw new Error(`No .dmg artifacts found under ${bundleDir} to notarize`);
    notarizeMacDmgs(dmgs, process.env);
  }

  // 5. Generate SHA-256 checksums beside every release artifact
  const checksumDir = join(bundleDir, "checksums");
  if (artifacts.length) {
    mkdirSync(checksumDir, { recursive: true });
    console.log("\n=== Release Artifacts ===");
    for (const file of artifacts) {
      if (file.endsWith(".sig")) continue;
      const hash = sha256File(file);
      const size = formatSizeMb(statSync(file).size);
      const shaPath = `${file}.sha256`;
      const name = file.split(/[\\/]/).pop() ?? file;
      writeFileSync(shaPath, `${hash}  ${name}\n`);
      console.log(`  ${file}`);
      console.log(`    size:   ${size}`);
      console.log(`    sha256: ${hash}`);
    }
  } else {
    console.log(`\n[release] Build finished. Inspect output under: ${bundleDir}`);
  }

  // 6. Optional git commit + tag (+ push)
  if (opts.tag && opts.version) {
    console.log(`\n[release] Creating release commit and tag v${nextVersion}...`);
    runChecked("git", ["add", "Cargo.toml", "Cargo.lock", "package.json", "src-tauri/tauri.conf.json", "sdk/rust/thoughtworks-plugin/tests/api/released"], root);
    runChecked("git", ["commit", "-m", `chore: v${nextVersion}`], root);
    runChecked("git", ["tag", "-a", `v${nextVersion}`, "-m", `ThoughtWorks v${nextVersion}`], root);
    if (opts.push) {
      runChecked("git", ["push", "origin", "HEAD", `v${nextVersion}`], root);
    }
  }

  // 7. Optional open output directory in Finder
  if (opts.open && process.platform === "darwin" && existsSync(bundleDir)) {
    spawnSync("open", [existsSync(join(bundleDir, "dmg")) ? join(bundleDir, "dmg") : bundleDir], { stdio: "ignore" });
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  try {
    main();
  } catch (error) {
    console.error(`[release] Error: ${error instanceof Error ? error.message : String(error)}`);
    process.exitCode = 1;
  }
}
