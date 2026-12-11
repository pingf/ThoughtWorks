/**
 * Hierarchy selection → editor (scroll + flash) and editor caret → Structure selection. The browser
 * build has no language server, so the hierarchy and outline stores are seeded from the page.
 */
import type { Page } from "@playwright/test";
import { expect, openFromTree, test } from "./fixtures";

/** Imports one of the app's modules as the app loaded it (HMR may have added a `?t=` query). */
async function seed(page: Page, fn: (arg: null) => Promise<void>, arg: null) {
  await page.evaluate(() => {
    (window as unknown as { appModule: (p: string) => Promise<unknown> }).appModule = (path: string) => {
      const hit = performance
        .getEntriesByType("resource")
        .map((e) => e.name)
        .findLast((n) => new URL(n).pathname === path);
      return import(/* @vite-ignore */ hit ?? path);
    };
  });
  await page.evaluate(fn, arg);
}

// oxlint-disable-next-line typescript/no-explicit-any -- untyped app modules loaded inside the page
type AppWindow = { appModule: (p: string) => Promise<any> };

test("Hierarchy: no language server shows a note, not an endless Loading row", async ({ workbench: page }) => {
  await openFromTree(page, "build.gradle.kts");
  await page.locator(".cm-line").nth(7).click();
  await page.keyboard.press("Control+Alt+H");
  const tree = page.getByRole("region", { name: "Hierarchy" }).getByRole("tree");
  await expect(tree.getByRole("treeitem")).toHaveText([/build\.gradle\.kts:8/, "No language server available"]);
  await expect(tree.locator("[data-status]")).toHaveCount(0);
});

test("Hierarchy: selecting a node scrolls the editor to it and highlights it; Enter focuses the editor", async ({
  workbench: page,
}) => {
  const editor = await openFromTree(page, "build.gradle.kts");
  await page.locator(".cm-line").nth(7).click();
  await page.keyboard.press("Control+Alt+H");
  const region = page.getByRole("region", { name: "Hierarchy" });
  await expect(region.getByRole("treeitem").first()).toBeVisible();
  await seed(
    page,
    async () => {
      const w = window as unknown as AppWindow;
      const { useEditorRegistry } = await w.appModule("/src/editor/api.ts");
      const { useHierarchy, ROOT_ID, childId } = await w.appModule("/src/features/code-insight/hierarchy.ts");
      const path = [...useEditorRegistry.getState().editors][0].ctx.path;
      const r = (l1: number, c1: number, l2: number, c2: number) => ({
        start: { line: l1, col: c1 },
        end: { line: l2, col: c2 },
      });
      const item = (name: string, line: number, from: ReturnType<typeof r>) => ({
        name,
        kind: "method",
        detail: null,
        path,
        range: r(line, 0, line + 1, 0),
        selectionRange: r(line, 8, line, 8 + name.length),
        fromRanges: [from],
      });
      // Callers: their call sites are `service` (line 17) and `create` (line 21).
      const items = [item("list", 11, r(16, 8, 16, 15)), item("create", 19, r(20, 35, 20, 41))];
      useHierarchy.setState((s: { generation: number }) => ({
        mode: "call",
        direction: "incoming",
        loading: false,
        failed: new Map(),
        generation: s.generation + 1,
        root: { name: "OrderService", path, line: 7, col: 6 },
        children: new Map([[ROOT_ID, items.map((it) => ({ id: childId(ROOT_ID, it), item: it }))]]),
      }));
    },
    null,
  );
  const tree = region.getByRole("tree");
  await region.getByRole("treeitem", { name: /create/ }).click();
  const flash = editor.locator(".cm-nav-flash");
  await expect(flash).toHaveText("create");
  await expect(tree).toBeFocused();

  await page.keyboard.press("ArrowUp");
  await expect(flash).toHaveText("service");
  await expect(editor.locator(".cm-activeLine")).toContainText("service.find");
  await expect(tree).toBeFocused();

  await page.keyboard.press("Enter");
  await expect(editor.locator(".cm-content")).toBeFocused();
  // Moving the caret ends the highlight.
  await page.keyboard.press("ArrowDown");
  await expect(flash).toHaveCount(0);
});

test("Structure follows the editor caret", async ({ workbench: page }) => {
  await openFromTree(page, "build.gradle.kts");
  await page.keyboard.press("Meta+7");
  const structure = page.getByRole("region", { name: "Structure" });
  await expect(structure).toBeVisible();
  await seed(
    page,
    async () => {
      const w = window as unknown as AppWindow;
      const { useEditorRegistry } = await w.appModule("/src/editor/api.ts");
      const { useOutline } = await w.appModule("/src/features/search/structure/store.ts");
      const path = [...useEditorRegistry.getState().editors][0].ctx.path;
      const r = (l1: number, c1: number, l2: number, c2: number) => ({
        start: { line: l1, col: c1 },
        end: { line: l2, col: c2 },
      });
      const sym = (name: string, kind: string, from: number, to: number, col: number, children: unknown[] = []) => ({
        name,
        detail: null,
        kind,
        range: r(from, 0, to, 1),
        selection_range: r(from, col, from, col + name.length),
        children,
      });
      useOutline.setState({
        path,
        doc: 1,
        loading: false,
        error: null,
        items: [
          sym("OrderController", "class", 7, 23, 6, [sym("list", "method", 10, 16, 8), sym("create", "method", 18, 22, 8)]),
        ],
      });
    },
    null,
  );
  const selected = structure.locator('[role="treeitem"][aria-selected="true"]');
  await page.locator(".cm-line").nth(20).click();
  await expect(selected).toHaveText(["create"]);
  await page.locator(".cm-line").nth(12).click();
  await expect(selected).toHaveText(["list"]);
  // The editor keeps the focus; the tree shows its (inactive) selection.
  await expect(page.locator(".cm-editor .cm-content").first()).toBeFocused();
  await page.locator(".cm-line").nth(7).click();
  await expect(selected).toHaveText(["OrderController"]);
});
