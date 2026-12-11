import type { Page } from "@playwright/test";
import { expect, stubDesktop, test, visibleToolWindows } from "./fixtures";

// Store modules are imported inside `page.evaluate`: they exist only in the page's module graph.
const STORE = "/src/workbench/toolwindows/store.ts";

/**
 * `settings_set` answered like the backend: the dotted key is set (`null` removes it) and the
 * project store takes the returned settings.
 */
async function stubSettings(page: Page) {
  await stubDesktop(page);
  await page.evaluate(async () => {
    const storeModule = "/src/platform/project.ts";
    const { useProject } = await import(/* @vite-ignore */ storeModule);
    useProject.setState({ settings: structuredClone(useProject.getState().settings ?? {}) });
    window.__ipc.handlers.settings_set = (args) => {
      const { key, value } = args as { key: string; value: string };
      const next = structuredClone(useProject.getState().settings ?? {}) as Record<string, unknown>;
      const path = key.split(".");
      let node = next;
      for (const seg of path.slice(0, -1)) node = (node[seg] ??= {}) as Record<string, unknown>;
      const parsed: unknown = JSON.parse(value);
      if (parsed === null) delete node[path.at(-1)!];
      else node[path.at(-1)!] = parsed;
      useProject.setState({ settings: next as never });
      return next;
    };
    // Every value in these tests is global: the Global scope edits what the store holds.
    window.__ipc.handlers.settings_get_global = () => useProject.getState().settings ?? {};
  });
}

const toolWindow = (page: Page, op: "showToolWindow" | "hideToolWindow", id: string) =>
  page.evaluate(
    async ({ path, op, id }) => {
      const store = await import(/* @vite-ignore */ path);
      store[op](id);
    },
    { path: STORE, op, id },
  );

test("saves the window as a named layout from the toolbar and switches back to it", async ({ workbench: page }) => {
  await stubSettings(page);
  const switcher = page.getByRole("button", { name: "Layout", exact: true });
  await expect(switcher).toBeVisible();

  await toolWindow(page, "showToolWindow", "terminal");
  await switcher.click();
  await page.getByRole("menuitem", { name: "Save Current Layout as…" }).click();
  const dialog = page.getByRole("dialog", { name: "Save Current Layout as" });
  await dialog.getByRole("textbox").fill("Debugging");
  await dialog.getByRole("button", { name: "Save" }).click();
  await expect(switcher).toContainText("Debugging");

  await toolWindow(page, "hideToolWindow", "terminal");
  await expect.poll(() => visibleToolWindows(page)).not.toContain("Terminal");
  // The tool windows changed since the layout was switched to.
  await expect(switcher.getByLabel("modified")).toBeVisible();
  await page.screenshot({ path: "test-results/layout-switcher-modified.png" });

  await switcher.click();
  await expect(page.getByRole("menu", { name: "Layout" })).toBeVisible();
  await page.screenshot({ path: "test-results/layout-switcher-menu.png" });
  await page.getByRole("menu", { name: "Layout" }).getByText("Debugging", { exact: true }).click();
  await expect.poll(() => visibleToolWindows(page)).toContain("Terminal");
  await expect(switcher.getByLabel("modified")).toHaveCount(0);
});

test("Settings › Layouts sets the default layout that Restore Default Layout switches to", async ({
  workbench: page,
}) => {
  await stubSettings(page);
  await page.evaluate(async () => {
    const storeModule = "/src/platform/project.ts";
    const { useProject } = await import(/* @vite-ignore */ storeModule);
    const settings = useProject.getState().settings ?? {};
    useProject.setState({
      settings: {
        ...settings,
        layouts: {
          saved: [
            { id: "review", name: "Review", toolWindows: { visible: { left: "project" } } },
            { id: "term", name: "Terminal focus", toolWindows: { visible: { bottom: "terminal" } } },
          ],
          defaultLayout: "",
        },
      },
    });
  });
  await page.getByRole("button", { name: "Layout", exact: true }).click();
  await page.getByRole("menuitem", { name: "Manage Layouts…" }).click();
  const dialog = page.getByRole("dialog", { name: "Settings", exact: true });
  await expect(dialog.getByRole("listbox", { name: "Saved layouts" })).toBeVisible();
  await expect(dialog.getByRole("option")).toHaveText(["Review", "Terminal focus"]);

  await dialog.getByRole("combobox", { name: "Default layout" }).click();
  await page.getByRole("listbox", { name: "Default layout" }).getByRole("option", { name: "Terminal focus" }).click();
  const saved = dialog.getByRole("listbox", { name: "Saved layouts" });
  await expect(saved.getByRole("option", { name: /Terminal focus/ })).toContainText("Default");
  await saved.getByRole("option", { name: /Terminal focus/ }).click();
  await expect(dialog.getByRole("textbox", { name: "Layout name" })).toHaveValue("Terminal focus");
  await page.screenshot({ path: "test-results/layouts-settings-page.png" });
  await dialog.getByRole("button", { name: "OK", exact: true }).click();
  await expect(dialog).toBeHidden();

  await toolWindow(page, "hideToolWindow", "terminal");
  await page.evaluate(async () => {
    const actionsPath = "/src/platform/actions.ts";
    const { executeAction } = await import(/* @vite-ignore */ actionsPath);
    await executeAction("layout.restoreDefault");
  });
  await expect.poll(() => visibleToolWindows(page)).toContain("Terminal");
  await expect(page.getByRole("button", { name: "Layout", exact: true })).toContainText("Terminal focus");
});
