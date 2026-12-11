import { spawn, type ChildProcess } from "node:child_process";
import { cpSync, existsSync, mkdirSync, readFileSync, realpathSync, rmSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, isAbsolute, join, relative, sep } from "node:path";
import { createRequire } from "node:module";
import { claimSession, preferredVitePort, withDevConfig, worktreeId, worktreeRoot } from "./dev-session.ts";
import type { DevSession } from "./dev-session.ts";
import { duckdbPlatform, fetchExtensions } from "./duckdb/fetch-extensions.ts";
import { proPluginIds } from "./gen-plugin-catalog.ts";

const require = createRequire(import.meta.url);
const cli = require.resolve("@tauri-apps/cli/tauri.js");

function stopChild(child: ChildProcess, signal: NodeJS.Signals) {
  if (!child.pid) return;
  if (process.platform === "win32") {
    spawn("taskkill", ["/pid", String(child.pid), "/T", "/F"], { stdio: "ignore" });
  } else {
    try {
      process.kill(-child.pid, signal);
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== "ESRCH") throw error;
    }
  }
}

async function runCli(args: string[], env: NodeJS.ProcessEnv = process.env): Promise<number> {
  const child = spawn(process.execPath, [cli, ...args], {
    cwd: worktreeRoot,
    env,
    stdio: "inherit",
    detached: process.platform !== "win32",
  });
  let timer: ReturnType<typeof setTimeout> | undefined;
  const stop = () => {
    stopChild(child, "SIGTERM");
    timer ??= setTimeout(() => stopChild(child, "SIGKILL"), 5000);
    timer.unref();
  };
  process.on("SIGINT", stop);
  process.on("SIGTERM", stop);
  try {
    return await new Promise<number>((resolve, reject) => {
      child.once("error", reject);
      child.once("exit", (code, signal) => resolve(code ?? (signal ? 1 : 0)));
    });
  } finally {
    if (timer) clearTimeout(timer);
    stopChild(child, "SIGTERM");
    process.off("SIGINT", stop);
    process.off("SIGTERM", stop);
  }
}

/** DuckDB's platform for `--target <triple>`, else this machine. */
function platformOf(args: string[]): string {
  const at = args.indexOf("--target");
  const triple = at >= 0 ? args[at + 1] : undefined;
  if (!triple) return duckdbPlatform();
  const arch = triple.startsWith("aarch64") ? "arm64" : "x64";
  const os = triple.includes("apple-darwin") ? "darwin" : triple.includes("windows") ? "win32" : "linux";
  return duckdbPlatform(os, arch, triple.includes("musl"));
}

/** Official plugins bundled into the app resources and seeded on first launch. */
const BUNDLED_PLUGINS: Array<{ src: string; id: string; include: string[] }> = [
  {
    src: "plugins/official/flow",
    id: "thoughtworks.flow",
    include: ["plugin.toml", "README.md", "icons", "languages", "templates", "web"],
  },
  {
    src: "plugins/official/note",
    id: "thoughtworks.note",
    include: ["plugin.toml", "README.md", "icons", "languages", "templates", "web"],
  },
  {
    src: "plugins/official/cursor-provider",
    id: "thoughtworks.cursor-provider",
    include: ["plugin.toml", "README.md", "icons"],
  },
  {
    src: "plugins/official/kiro-provider",
    id: "thoughtworks.kiro-provider",
    include: ["plugin.toml", "README.md", "icons"],
  },
];

export function stageBundledPlugins(worktree = worktreeRoot, plugins = BUNDLED_PLUGINS) {
  const root = join(worktree, "src-tauri/resources/plugins");
  const official = join(worktree, "plugins/official");
  const proIds = proPluginIds(worktree);
  mkdirSync(root, { recursive: true });
  for (const id of proIds) rmSync(join(root, id), { recursive: true, force: true });
  for (const plugin of plugins) {
    if (proIds.has(plugin.id) || !plugin.src.startsWith("plugins/official/")) continue;
    const srcDir = join(worktree, plugin.src);
    const dstDir = join(root, plugin.id);
    if (!existsSync(join(srcDir, "plugin.toml"))) {
      console.warn(`Bundled plugin source missing: ${srcDir}`);
      continue;
    }
    const source = relative(realpathSync(official), realpathSync(srcDir));
    if (!source || source === ".." || source.startsWith(`..${sep}`) || isAbsolute(source)) continue;
    rmSync(dstDir, { recursive: true, force: true });
    mkdirSync(dstDir, { recursive: true });
    for (const entry of plugin.include) {
      const from = join(srcDir, entry);
      if (existsSync(from)) {
        cpSync(from, join(dstDir, entry), { recursive: true });
      }
    }
  }
}

function loadDevBridgeCapability(): Record<string, unknown> {
  const raw = JSON.parse(readFileSync(join(worktreeRoot, "src-tauri/capabilities-dev/e2e.json"), "utf8")) as Record<
    string,
    unknown
  >;
  delete raw.$schema;
  return raw;
}

/** Appends `--remap-path-prefix` flags into `CARGO_ENCODED_RUSTFLAGS` so release binaries don't leak local paths. */
function withRemappedBuildPaths(env: NodeJS.ProcessEnv): NodeJS.ProcessEnv {
  const sep = "\x1f";
  const existing = env.CARGO_ENCODED_RUSTFLAGS
    ? env.CARGO_ENCODED_RUSTFLAGS.split(sep).filter(Boolean)
    : env.RUSTFLAGS
      ? env.RUSTFLAGS.split(/\s+/).filter(Boolean)
      : [];
  const home = homedir();
  const cargoHome = env.CARGO_HOME || join(home, ".cargo");
  const repoParent = dirname(dirname(worktreeRoot));
  const remaps = [
    `--remap-path-prefix=${worktreeRoot}=/app`,
    `--remap-path-prefix=${repoParent}=/workspace`,
    `--remap-path-prefix=${cargoHome}=/cargo`,
    `--remap-path-prefix=${home}=/home`,
  ];
  const next = { ...env };
  delete next.RUSTFLAGS;
  next.CARGO_ENCODED_RUSTFLAGS = [...existing, ...remaps].join(sep);
  return next;
}

/** Enables the debug-only `dev-bridge` feature and capability for `tauri dev`. */
function withDevBridge(args: string[]): string[] {
  const out = [...args];
  const featIdx = out.findIndex((a) => a === "--features" || a === "-f");
  if (featIdx >= 0 && out[featIdx + 1]) {
    const list = out[featIdx + 1]!.split(",")
      .map((s) => s.trim())
      .filter(Boolean);
    if (!list.includes("dev-bridge")) list.push("dev-bridge");
    out[featIdx + 1] = list.join(",");
  } else {
    out.splice(1, 0, "--features", "dev-bridge");
  }
  const capConfig = JSON.stringify({
    app: { security: { capabilities: ["default", loadDevBridgeCapability()] } },
  });
  out.splice(1, 0, "--config", capConfig);
  return out;
}

async function main(): Promise<number> {
  const rawArgs = process.argv.slice(2);
  let fast = false;
  const args: string[] = [];
  for (const arg of rawArgs) {
    if (arg === "--fast") {
      fast = true;
    } else if (arg === "--apple-silicon" || arg === "--arm64") {
      args.push("--target", "aarch64-apple-darwin");
    } else if (arg === "--intel" || arg === "--x64") {
      args.push("--target", "x86_64-apple-darwin");
    } else if (arg === "--universal") {
      args.push("--target", "universal-apple-darwin");
    } else {
      args.push(arg);
    }
  }
  const env: NodeJS.ProcessEnv = args[0] === "build" ? withRemappedBuildPaths(process.env) : { ...process.env };
  if (fast) {
    // With ide-command boxing async command futures at the crate boundary and opt-level = "s",
    // disabling whole-program LTO in --fast builds avoids multi-minute ThinLTO link stalls while
    // keeping macOS __eh_frame below compact unwind's 16 MB limit.
    env.CARGO_PROFILE_RELEASE_LTO ??= "off";
    env.CARGO_PROFILE_RELEASE_CODEGEN_UNITS ??= "16";
    env.CARGO_PROFILE_RELEASE_OPT_LEVEL ??= "s";
  }
  // On macOS, Tauri's bundle_dmg.sh invokes Finder via AppleScript unless --skip-jenkins is
  // passed, which frequently times out with AppleEvent -1712 (or -1743 without Automation
  // permission). Tauri passes --skip-jenkins when CI=true (override with TAURI_BUNDLER_DMG_IGNORE_CI=1).
  if (process.platform === "darwin" && args[0] === "build") {
    env.CI ??= "true";
  }
  // The app bundles the DuckDB extensions and official plugins (tauri.conf.json `bundle.resources`):
  // have them in place before Tauri runs, for this machine or the `--target` being built.
  if (args[0] === "dev" || args[0] === "build") {
    await fetchExtensions([platformOf(args)]);
    // Release CI fills this with verified server artifacts; development can download on demand.
    mkdirSync(join(worktreeRoot, "src-tauri/resources/server"), { recursive: true });
    stageBundledPlugins();
  }
  if (args[0] !== "dev" || args.includes("--help") || args.includes("-h") || args.includes("--release")) {
    return runCli(args, env);
  }
  const session: DevSession = {
    worktree: worktreeRoot,
    identifier: worktreeId(worktreeRoot),
    pid: process.pid,
  };
  const claim = await claimSession(session);
  if ("existing" in claim) {
    console.log("Development session already running for this worktree:");
    console.log(JSON.stringify(claim.existing, null, 2));
    console.log("Use pnpm dev:status to find its MCP port.");
    return 0;
  }
  let vite: import("vite").ViteDevServer | undefined;
  try {
    const { createServer } = await import("vite");
    vite = await createServer({
      root: worktreeRoot,
      server: { port: preferredVitePort(session.identifier), strictPort: false },
    });
    await vite.listen();
    session.devUrl = vite.resolvedUrls?.local[0] ?? vite.resolvedUrls?.network[0];
    if (!session.devUrl) throw new Error("Vite did not expose a development URL");
    console.log(JSON.stringify(session, null, 2));
    console.log("Use pnpm dev:status after the app starts to find its MCP port.");
    return await runCli(withDevConfig(withDevBridge(args), session.devUrl));
  } finally {
    await vite?.close();
    claim.server.close();
  }
}

if (import.meta.main)
  try {
    process.exitCode = await main();
  } catch (error) {
    console.error(error);
    process.exitCode = 1;
  }
