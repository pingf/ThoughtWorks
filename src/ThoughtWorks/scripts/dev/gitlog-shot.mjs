// Screenshot of the Git log (CommitLog) with seeded data: node scripts/dev/gitlog-shot.mjs <url> <out.png> [light|dark]
import { chromium } from "@playwright/test";
const [url, out, theme] = process.argv.slice(2);
const browser = await chromium.launch({ executablePath: "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" });
const page = await browser.newPage({ viewport: { width: 1060, height: 400 } });
await page.addInitScript(() => Object.defineProperty(Navigator.prototype, "platform", { get: () => "MacIntel" }));
const errors = []; page.on("pageerror", (e) => errors.push(e.message));
await page.goto(url);
await page.getByRole("treeitem", { name: /acme-api/ }).waitFor();
if (theme) await page.evaluate((t) => { document.documentElement.dataset.theme = t; }, theme);
await page.evaluate(async () => {
    const day = 86_400_000;
    const t0 = Date.UTC(2026, 9, 29, 8);
    const c = (id, parents, summary, refs = [], author = "dameng", ago = 0) => ({
      id,
      shortId: id.slice(0, 8),
      parents,
      author,
      email: `${author}@example.com`,
      timeMs: t0 - ago * day,
      summary,
      message: summary,
      refs,
    });
    const commits = [
      c("a1a1a1a1a1", ["b2b2b2b2b2"], "add plane & ship", ["HEAD", "main", "origin/main"]),
      c("b2b2b2b2b2", ["c3c3c3c3c3", "f6f6f6f6f6"], "Merge branch 'feature'", [], "dameng", 1),
      c("f6f6f6f6f6", ["c3c3c3c3c3"], "feature work", ["origin/feature"], "Li Wei", 2),
      c("c3c3c3c3c3", ["d4d4d4d4d4"], "release: v0.0.137", ["tag: v0.0.137"], "dameng", 3),
      c("d4d4d4d4d4", [], "initial commit", [], "Chen Yu", 4),
    ];
    // No git backend in browser mode: seed the stores the log reads.
    const { computeGraph } = await import(/* @vite-ignore */ "/src/features/vcs/graph.ts");
    const { useGitLog } = await import(/* @vite-ignore */ "/src/features/vcs/logStore.ts");
    const { useVcs } = await import(/* @vite-ignore */ "/src/features/vcs/store.ts");
    useVcs.setState({
      branch: { head: "main", headCommit: commits[0].id, upstream: "origin/main", ahead: 0, behind: 0, operation: null },
    });
    useGitLog.setState({
      commits,
      rows: computeGraph(commits).rows,
      done: true,
      loading: false,
      error: null,
      selected: null,
      selection: [],
      user: "dameng@example.com",
    });
    const main = await (await fetch("/src/main.tsx")).text();
    const dep = (name) => main.match(new RegExp(`"(/node_modules/\\.vite/deps/${name}\\.js[^"]*)"`))[1];
    const { default: React } = await import(/* @vite-ignore */ dep("react"));
    const { default: ReactDOM } = await import(/* @vite-ignore */ dep("react-dom_client"));
    const { CommitList } = await import(/* @vite-ignore */ "/src/features/vcs/GitLog.tsx");
    const host = document.createElement("div");
    host.id = "gitlog-host";
    host.style.cssText =
      "position: fixed; left: 80px; top: 80px; width: 900px; height: 160px; z-index: 5; display: flex; flex-direction: column; background: var(--bg-tool-window, var(--bg-frame))";
    document.body.append(host);
    ReactDOM.createRoot(host).render(React.createElement(CommitList));
  });
await page.locator("#gitlog-host .dishui-commit-log [role=option]").nth(1).click();
await page.waitForTimeout(300);
await page.locator("#gitlog-host").screenshot({ path: out, animations: "disabled" });
console.log("errors", JSON.stringify(errors));
await browser.close();
