/**
 * Feature activation. Each feature exports `activate(): void | (() => void)`
 * that registers actions, tool windows, status items and services, returning
 * a disposer. Features are loaded via dynamic `import()` so the workbench boot
 * chunk stays lean: core startup features activate before first paint and the
 * rest load asynchronously right after, while the phone loads only what is on
 * screen until the user opens another tool window.
 *
 * The editor provides the editor service; app must install its launch barrier
 * before welcome can restore a remembered project.
 */

type Activate = () => void | (() => void);
type FeatureLoader = () => Promise<{ activate: Activate }>;

const features: ReadonlyArray<readonly [string, FeatureLoader]> = [
  ["project-trust", () => import("./project-trust")],
  ["editor", () => import("@/editor/core")],
  ["editor-lsp", () => import("@/editor/lsp")],
  ["mcp", () => import("./mcp")],
  ["app", () => import("./app")],
  ["whats-new", () => import("./whats-new")],
  ["welcome", () => import("./welcome")],
  ["project-tree", () => import("./project-tree")],
  ["search", () => import("./search")],
  ["code-insight", () => import("./code-insight")],
  ["dependencies", () => import("./dependencies")],
  ["vcs", () => import("./vcs")],
  ["terminal", () => import("./terminal")],
  ["run", () => import("./run")],
  ["dotnet", () => import("./dotnet")],
  ["run-anything", () => import("./run-anything")],
  ["macros", () => import("./macros")],
  ["debugger", () => import("./debugger")],
  ["coverage", () => import("./coverage")],
  ["color-preview", () => import("./color-preview")],
  ["profiler", () => import("./profiler")],
  ["logcat", () => import("./logcat")],
  ["build-tools", () => import("./build-tools")],
  ["build", () => import("./build")],
  ["templates", () => import("./templates")],
  ["todo", () => import("./todo")],
  ["settings", () => import("./settings")],
  ["perf", () => import("./perf")],
  ["plugins", () => import("./plugins")],
  ["tools", () => import("./tools")],
  ["scratch", () => import("./scratch")],
  ["libraries", () => import("./libraries")],
  ["notebook", () => import("./notebook")],
  ["plots", () => import("./plots")],
  ["python-console", () => import("./python-console")],
  ["django", () => import("./django")],
  ["jinja", () => import("./jinja")],
  ["viewers", () => import("./viewers")],
  ["web", () => import("./web")],
  ["analysis", () => import("./analysis")],
  ["services", () => import("./services")],
  ["github", () => import("./github")],
  ["http-client", () => import("./http-client")],
  ["cucumber", () => import("./cucumber")],
  ["pytest", () => import("./pytest")],
  ["rails", () => import("./rails")],
  ["aspnet", () => import("./aspnet")],
  ["thymeleaf", () => import("./thymeleaf")],
  ["jni", () => import("./jni")],
  ["database", () => import("./database")],
  ["graphql", () => import("./graphql")],
  ["deployment", () => import("./deployment")],
  ["agents", () => import("./agents")],
  ["knowledge", () => import("./knowledge")],
  ["vim", () => import("./vim")],
  ["ssh", () => import("./ssh")],
  ["lsp-messages", () => import("./lsp-messages")],
  ["remote-dev", () => import("./remote-dev")],
  ["mobile-pairing", () => import("./mobile-pairing")],
];

async function loadAndActivate(
  what: string,
  list: ReadonlyArray<readonly [string, FeatureLoader]>,
  isDisposed?: () => boolean,
): Promise<() => void> {
  const loaded = await Promise.all(
    list.map(async ([name, load]) => {
      try {
        const mod = await load();
        return [name, mod.activate] as const;
      } catch (e) {
        console.error(`${what} of ${name} failed to load`, e);
        return null;
      }
    }),
  );
  if (isDisposed?.()) return () => {};
  const disposers: Array<() => void> = [];
  for (const entry of loaded) {
    if (!entry) continue;
    const [name, activate] = entry;
    try {
      const d = activate();
      if (d) disposers.push(d);
    } catch (e) {
      console.error(`${what} of ${name} failed to activate`, e);
    }
  }
  return () => disposers.reverse().forEach((d) => d());
}

/**
 * Core desktop features required before the keyboard dispatcher installs and the
 * workbench mounts (editor service, launch barrier, project restore, tree,
 * search, settings, viewers, terminal, MCP). Remaining features load right
 * after first paint so initial startup stays fast.
 */
const DESKTOP_STARTUP = new Set([
  "project-trust",
  "editor",
  "editor-lsp",
  "mcp",
  "app",
  "welcome",
  "project-tree",
  "search",
  "settings",
  "viewers",
  "terminal",
]);

/**
 * What the phone's fixed pages (Agents, Editor, Git, Database) and its header need. The rest
 * start when the user first reaches for them, so opening a project asks the desktop only for
 * what is on screen.
 */
const PHONE_STARTUP = new Set([
  "project-trust",
  "editor",
  "editor-lsp",
  // Images, media, binary files and Markdown previews in the editor.
  "viewers",
  "app",
  // The title's project popup, with Projects and Connections.
  "welcome",
  "search",
  "vcs",
  "settings",
  "database",
  "agents",
]);

/** Loads and activates every feature in order (awaited by tests). */
export async function activateFeatures(): Promise<() => void> {
  return loadAndActivate("feature", features);
}

/**
 * Desktop workbench boot: awaits core startup features before first render,
 * then loads and activates the remaining features asynchronously on the next
 * frame so initial UI paint is not blocked by heavy domain features.
 */
export async function activateWorkbenchFeatures(): Promise<() => void> {
  let disposed = false;
  const core = features.filter(([name]) => DESKTOP_STARTUP.has(name));
  const deferred = features.filter(([name]) => !DESKTOP_STARTUP.has(name));
  const disposers: Array<() => void> = [await loadAndActivate("feature", core, () => disposed)];
  const schedule = (fn: () => void) =>
    typeof requestAnimationFrame === "function" ? requestAnimationFrame(fn) : setTimeout(fn, 0);
  const cancel = (id: ReturnType<typeof schedule>) => {
    if (typeof cancelAnimationFrame === "function") cancelAnimationFrame(id as number);
    else clearTimeout(id);
  };
  const timerId = schedule(() => {
    if (disposed) return;
    void loadAndActivate("feature", deferred, () => disposed).then((dispose) => {
      if (disposed) dispose();
      else disposers.push(dispose);
    });
  });
  return () => {
    disposed = true;
    cancel(timerId);
    disposers.reverse().forEach((d) => d());
  };
}

/** Features of the tool windows people pin to the phone's bar, so a pinned one starts alone. */
const TOOL_WINDOW_FEATURE: Readonly<Record<string, string>> = {
  project: "project-tree",
  terminal: "terminal",
  run: "run",
  debug: "debugger",
  services: "services",
  problems: "code-insight",
  usages: "code-insight",
  hierarchy: "code-insight",
  todo: "todo",
  build: "build",
  coverage: "coverage",
  // Already started with the fixed pages.
  find: "search",
  structure: "search",
  bookmarks: "search",
  notifications: "app",
  commit: "vcs",
  git: "vcs",
};

/**
 * The phone's features: the fixed pages' now. `start(toolWindow)` starts the feature of that
 * tool window, or every other one when it is not known (More lists them all).
 */
export async function activatePhoneFeatures(): Promise<{ dispose: () => void; start: (toolWindow?: string) => void }> {
  let disposed = false;
  const started = new Set(PHONE_STARTUP);
  const disposers: Array<() => void> = [
    await loadAndActivate(
      "feature",
      features.filter(([name]) => started.has(name)),
      () => disposed,
    ),
  ];
  const startOnly = (names: (name: string) => boolean) => {
    if (disposed) return;
    const list = features.filter(([name]) => !started.has(name) && names(name));
    list.forEach(([name]) => started.add(name));
    if (!list.length) return;
    void loadAndActivate("feature", list, () => disposed).then((dispose) => {
      if (disposed) dispose();
      else disposers.push(dispose);
    });
  };
  return {
    dispose: () => {
      disposed = true;
      disposers.reverse().forEach((d) => d());
    },
    start: (toolWindow) => {
      const feature = toolWindow && TOOL_WINDOW_FEATURE[toolWindow];
      startOnly(feature ? (name) => name === feature : () => true);
    },
  };
}
