// Hierarchy / Structure tool windows with seeded stores (no LSP in the browser build):
//   node scripts/dev/hierarchy-shot.mjs [url] [out-prefix]
// Writes <out>-empty.png (no server), <out>-hierarchy.png (a node selected → editor flash) and <out>-structure.png.
import { chromium } from "@playwright/test";
const [url = "http://localhost:1471/", out = "test-results/hier"] = process.argv.slice(2);
const browser = await chromium.launch({ executablePath: "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" });
const page = await browser.newPage({ viewport: { width: 1400, height: 900 } });
await page.addInitScript(() => Object.defineProperty(Navigator.prototype, "platform", { get: () => "MacIntel" }));
// The app's own module instances: after HMR they load with a `?t=` query, and a bare import would be a second copy.
await page.addInitScript(() => {
  window.appModule = (path) => {
    const hit = performance.getEntriesByType("resource").map((e) => e.name).findLast((n) => new URL(n).pathname === path);
    return import(/* @vite-ignore */ hit ?? path);
  };
});
const errors = [];
page.on("pageerror", (e) => errors.push(e.message));
await page.goto(url);
await page.getByRole("treeitem", { name: /acme-api/ }).waitFor();
await page.getByRole("treeitem", { name: "build.gradle.kts", exact: true }).dblclick();
const editor = page.locator(".cm-editor").first();
await editor.locator(".cm-content").waitFor();
await page.waitForTimeout(400);

// 1. Ctrl+Alt+H without a language server: the reason as a note row, no endless "Loading…".
await page.locator(".cm-line").nth(7).click();
await page.keyboard.press("Control+Alt+H");
const region = page.getByRole("region", { name: "Hierarchy" });
await region.getByRole("treeitem").first().waitFor();
await page.waitForTimeout(300);
console.log("no server:", JSON.stringify(await region.getByRole("treeitem").allTextContents()));
console.log("loading rows:", await region.locator("[data-status]").count());
await region.screenshot({ path: `${out}-empty.png` });

// 2. Seeded callers: clicking / arrowing a node scrolls the editor to it and flashes the symbol.
const path = await page.evaluate(async () => {
  const { useEditorRegistry } = await window.appModule("/src/editor/api.ts");
  const { useHierarchy, ROOT_ID, childId } = await window.appModule("/src/features/code-insight/hierarchy.ts");
  const p = [...useEditorRegistry.getState().editors][0].ctx.path;
  const r = (l1, c1, l2, c2) => ({ start: { line: l1, col: c1 }, end: { line: l2, col: c2 } });
  const it = (name, kind, line, col, from) => ({
    name, kind, detail: null, path: p, range: r(line, 0, line + 1, 0),
    selectionRange: r(line, col, line, col + name.length), fromRanges: from ? [from] : [],
  });
  const items = [it("list", "method", 11, 8, r(16, 8, 16, 15)), it("create", "method", 19, 8, r(20, 35, 20, 41))];
  useHierarchy.setState((s) => ({
    mode: "call", direction: "incoming", loading: false, failed: new Map(), generation: s.generation + 1,
    root: { name: "OrderService", path: p, line: 7, col: 6 },
    children: new Map([[ROOT_ID, items.map((item) => ({ id: childId(ROOT_ID, item), item }))]]),
  }));
  return p;
});
await region.getByRole("treeitem", { name: /create/ }).click();
await editor.locator(".cm-nav-flash").waitFor();
console.log("flash after click:", await editor.locator(".cm-nav-flash").textContent());
await page.keyboard.press("ArrowUp");
await page.waitForTimeout(150);
console.log("flash after ↑:", await editor.locator(".cm-nav-flash").textContent());
console.log("tree keeps focus:", await region.getByRole("tree").evaluate((t) => t.contains(document.activeElement)));
await page.waitForTimeout(900);
await page.screenshot({ path: `${out}-hierarchy.png` });

// 3. Structure follows the caret.
await page.keyboard.press("Meta+7");
const structure = page.getByRole("region", { name: "Structure" });
await structure.waitFor();
await page.waitForTimeout(300);
await page.evaluate(async (p) => {
  const { useOutline } = await window.appModule("/src/features/search/structure/store.ts");
  const r = (l1, c1, l2, c2) => ({ start: { line: l1, col: c1 }, end: { line: l2, col: c2 } });
  const sym = (name, kind, from, to, col, children = []) => ({
    name, detail: null, kind, range: r(from, 0, to, 1), selection_range: r(from, col, from, col + name.length), children,
  });
  useOutline.setState({
    path: p, doc: 1, loading: false, error: null,
    items: [sym("OrderController", "class", 7, 23, 6, [sym("list", "method", 10, 16, 8), sym("create", "method", 18, 22, 8)])],
  });
}, path);
await page.locator(".cm-line").nth(19).click();
await page.waitForTimeout(200);
console.log("structure selected (caret in create):", await structure.locator('[aria-selected="true"]').allTextContents());
await page.locator(".cm-line").nth(12).click();
await page.waitForTimeout(200);
console.log("structure selected (caret in list):", await structure.locator('[aria-selected="true"]').allTextContents());
await page.screenshot({ path: `${out}-structure.png` });
console.log("errors", JSON.stringify(errors));
await browser.close();
