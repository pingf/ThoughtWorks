import type { Page } from "@playwright/test";
import { expect, openFromTree, test } from "./fixtures";

// The workbench is built on the DishUI design system: dishui.css is loaded, text tabs are
// DishUI CodeEditors in host mode, and dishui palettes follow the IDE's light/dark theme.

test("text tabs render inside a DishUI CodeEditor that keeps the IDE editor behaviour", async ({ workbench: page }) => {
  const editor = await openFromTree(page, "build.gradle.kts");
  const wrapper = page.locator("[data-editor-host] .code-editor-wrapper");
  await expect(wrapper).toHaveCount(1);
  await expect(wrapper.locator(".cm-editor")).toHaveCount(1);
  // No DishUI chrome around an IDE tab: no border, no component context menu.
  await expect(wrapper).toHaveCSS("border-top-width", "0px");
  await editor.locator(".cm-content").click({ button: "right" });
  await expect(page.locator(".dishui-code-context-menu")).toHaveCount(0);
  await expect(page.getByRole("menu")).toBeVisible();
  await page.keyboard.press("Escape");
  // Typing still flows through the IDE document model (tab marked modified).
  await editor.locator(".cm-content").click();
  await page.keyboard.type("// via dishui ");
  await expect(editor.locator(".cm-content")).toContainText("// via dishui");
});

test("DishUI tokens are loaded and follow the workbench theme", async ({ workbench: page }) => {
  const token = () =>
    page.evaluate(() => getComputedStyle(document.documentElement).getPropertyValue("--color-base-100").trim());
  const theme = await page.evaluate(() => document.documentElement.dataset.theme);
  expect(["light", "dark"]).toContain(theme);
  const first = await token();
  expect(first).not.toBe("");
  await page.evaluate(() => {
    document.documentElement.dataset.theme = document.documentElement.dataset.theme === "dark" ? "light" : "dark";
  });
  expect(await token()).not.toBe(first);
  // The root keeps the IDE frame colour, not dishui's page background.
  const [root, frame] = await page.evaluate(() => {
    const style = getComputedStyle(document.documentElement);
    const probe = document.createElement("div");
    probe.style.background = "var(--bg-frame)";
    document.body.append(probe);
    const value = getComputedStyle(probe).backgroundColor;
    probe.remove();
    return [style.backgroundColor, value];
  });
  expect(root).toBe(frame);
});

test("DishUI buttons, checkboxes and switches keep their frames under the IDE resets", async ({ workbench: page }) => {
  // global.css's unlayered `button` / `input` resets and the IDE's colour `--border` used to
  // beat daisyUI's layered rules: text buttons lost padding and frames, unchecked checkboxes
  // vanished and switches collapsed to a sliver (styles/dishui.css `@layer ide-controls`).
  await page.evaluate(async () => {
    const main = await (await fetch("/src/main.tsx")).text();
    const dep = (name: string) => main.match(new RegExp(`"(/node_modules/\\.vite/deps/${name}\\.js[^"]*)"`))![1]!;
    const { default: React } = await import(/* @vite-ignore */ dep("react"));
    const { default: ReactDOM } = await import(/* @vite-ignore */ dep("react-dom_client"));
    const integration = await (await fetch("/src/platform/dishuiIntegration.ts")).text();
    const hostUrl = [...integration.matchAll(/from\s+"([^"]+)"/g)]
      .map((m) => m[1]!)
      .find((url) => /dishui/i.test(url) && /host/.test(url))!;
    const ui = await import(/* @vite-ignore */ hostUrl);
    const h = React.createElement;
    const host = document.createElement("div");
    host.id = "controls-probe";
    host.style.cssText = "position: fixed; top: 80px; left: 80px; z-index: 9999; display: flex; gap: 12px";
    document.body.append(host);
    const noop = () => {};
    ReactDOM.createRoot(host).render(
      h(
        React.Fragment,
        null,
        h(ui.Button, { variant: "secondary" }, "Secondary probe"),
        h(ui.Button, { variant: "primary", size: "small" }, "Primary probe"),
        h(ui.Checkbox, { checked: false, onChange: noop, label: "Checkbox probe" }),
        h(ui.Toggle, { checked: false, onChange: noop, label: "Switch probe" }),
      ),
    );
  });
  const probe = page.locator("#controls-probe");
  const secondary = probe.getByRole("button", { name: "Secondary probe" });
  await expect(secondary).toBeVisible();
  const metrics = await probe.evaluate((root) => {
    const box = (el: Element) => {
      const s = getComputedStyle(el);
      const r = el.getBoundingClientRect();
      return {
        width: r.width,
        height: r.height,
        padding: parseFloat(s.paddingLeft),
        shadow: s.boxShadow,
        border: parseFloat(s.borderTopWidth),
      };
    };
    const [secondaryButton, primaryButton] = [...root.querySelectorAll("button")];
    return {
      secondary: box(secondaryButton!),
      primary: box(primaryButton!),
      checkbox: box(root.querySelector('input[type="checkbox"]:not([role="switch"])')!),
      toggle: box(root.querySelector('input[role="switch"]')!),
    };
  });
  // Text buttons: padded, framed (secondary) and at least the small control height.
  expect(metrics.secondary.padding).toBeGreaterThan(0);
  expect(metrics.secondary.shadow).not.toBe("none");
  expect(metrics.primary.padding).toBeGreaterThan(0);
  expect(metrics.primary.height).toBeGreaterThanOrEqual(20);
  // An unchecked checkbox still draws its box.
  expect(metrics.checkbox.width).toBeGreaterThanOrEqual(12);
  expect(metrics.checkbox.shadow).not.toBe("none");
  // A switch keeps its track: wider than tall, with a frame.
  expect(metrics.toggle.width).toBeGreaterThan(metrics.toggle.height);
  expect(metrics.toggle.border).toBeGreaterThan(0);
  await page.evaluate(() => document.getElementById("controls-probe")?.remove());
});

/** Opens a text diff the way `diff.spec.ts` does, in the given viewer mode. */
async function openDiff(page: Page, mode: "split" | "unified") {
  await page.evaluate(async (mode) => {
    localStorage.setItem(
      "thoughtworks.vcs.diffOptions",
      JSON.stringify({
        mode,
        ignore: "none",
        highlight: "words",
        collapse: false,
        alignChanges: false,
        syncScroll: true,
      }),
    );
    const { executeAction } = await import(/* @vite-ignore */ "/src/platform/actions.ts");
    await executeAction("diff.compareTexts", {
      path: `dishui-${mode}.ts`,
      title: `dishui-${mode}.ts`,
      left: { text: "const a = 1;\nkeep();\n", label: "HEAD" },
      right: { text: "const a = 2;\nkeep();\nadded();\n", label: "Working tree" },
    });
  }, mode);
  await expect(page.getByRole("toolbar", { name: "Diff" }).getByText(/differen/)).toBeVisible();
}

test("diff viewers render inside the DishUI CodeEditor shell", async ({ workbench: page }) => {
  await openDiff(page, "split");
  // Side-by-side: the MergeView (both panes, divider) in the CodeEditor shell.
  const split = page.locator(".code-editor-wrapper > .code-editor > .cm-mergeView");
  await expect(split).toHaveCount(1);
  await expect(split.locator(".cm-editor.cm-merge-a")).toHaveCount(1);
  await expect(split.locator(".cm-editor.cm-merge-b")).toHaveCount(1);
  await expect(split.locator(".cm-diffDivider")).toHaveCount(1);
  await expect(page.locator(".cm-mergeView")).toHaveCount(1);

  // Unified: one hosted CodeEditor, rebuilt in place when the mode changes.
  await page.getByRole("button", { name: "Unified Viewer" }).click();
  await expect(page.locator(".cm-mergeView")).toHaveCount(0);
  const unified = page.locator(".code-editor-wrapper > .code-editor > .cm-editor.cm-merge-b");
  await expect(unified).toHaveCount(1);
  await expect(unified.locator(".cm-deletedChunk").first()).toContainText("const a = 1;");
  await expect(
    page.getByRole("toolbar", { name: "Diff" }).getByText(/^(2 differences|\d of 2 differences)$/),
  ).toBeVisible();
});

test("merge editor panes are DishUI CodeEditors", async ({ workbench: page }) => {
  await page.evaluate(async () => {
    // No git backend in browser mode: serve the conflict's versions.
    const { setInvokeRoute } = await import(/* @vite-ignore */ "/src/platform/tauriCore.ts");
    setInvokeRoute((cmd: string) =>
      cmd === "vcs_conflict_versions"
        ? Promise.resolve({
            base: "a\nold\nz\n",
            ours: "a\nmine\nz\n",
            theirs: "a\nhers\nz\n",
            sides: { operation: "merge", reversed: false, branch: "main", commit: null, otherBranch: "feature" },
            merged: "a\n<<<<<<< yours\nmine\n||||||| base\nold\n=======\nhers\n>>>>>>> theirs\nz\n",
          })
        : null,
    );
    const { editorService } = await import(/* @vite-ignore */ "/src/workbench/contributions.ts");
    const { mergeInput } = await import(/* @vite-ignore */ "/src/features/vcs/mergeKind.ts");
    await editorService().openInput(mergeInput("/conflict.txt"), { focus: true });
  });
  for (const [name, text] of [
    ["Your version", "mine"],
    ["Result", "old"],
    ["Their version", "hers"],
  ] as const) {
    const pane = page.getByRole("region", { name, exact: true });
    await expect(pane.locator(".code-editor-wrapper .cm-editor")).toHaveCount(1);
    await expect(pane.locator(".cm-content")).toContainText(text);
  }
  // Per-change controls live in the side gutters; the footer accepts the entire file.
  const toolbar = page.getByRole("toolbar", { name: "Merge", exact: true });
  const result = page.getByRole("region", { name: "Result", exact: true }).locator(".cm-content");
  await expect(toolbar).toContainText("1 change left, 1 conflict");
  await page
    .getByRole("region", { name: "Their version", exact: true })
    .getByTitle("Accept (hold the modifier key to resolve using this side)", { exact: true })
    .click({ modifiers: ["Meta"] });
  await expect(toolbar).toContainText("All changes processed");
  await expect(result).toContainText("hers");
  await expect(result).not.toContainText("old");
  await expect(result).not.toContainText("mine");
  await toolbar.getByRole("button", { name: "Revert Conflict Resolution", exact: true }).click();
  await expect(toolbar).toContainText("1 change left, 1 conflict");
  await expect(result).toContainText("old");
});

/** True while the IDE layer stack publishes `popupOpen`. */
async function popupOpen(page: Page) {
  return page.evaluate(async () => {
    const { getContext } = await import(/* @vite-ignore */ "/src/platform/context.ts");
    return !!getContext().popupOpen;
  });
}

test("project tree context menu is a DishUI menu with keyboard submenus over the IDE layer stack", async ({
  workbench: page,
}) => {
  const editor = await openFromTree(page, "build.gradle.kts");
  await page.getByRole("treeitem", { name: "README.md", exact: true }).click({ button: "right" });
  const root = page.locator('.dishui-menu-surface[data-menu-level="0"]');
  await expect(root).toHaveCount(1);
  await expect(root).toHaveAttribute("role", "menu");
  await expect(root.getByRole("menuitem").first()).toBeFocused();
  expect(await popupOpen(page)).toBe(true);
  // DishUI owns menu density (normal 28px, dense 24px); the IDE bridges overlay colours.
  const [rowHeight, menuRow, border, ideBorder] = await root.evaluate((el) => {
    const probe = document.createElement("div");
    probe.style.cssText = "border: 1px solid var(--border-popup)";
    document.body.append(probe);
    const p = getComputedStyle(probe);
    const result = [
      getComputedStyle(el.querySelector(".dishui-menu-item")!).height,
      getComputedStyle(el).getPropertyValue("--dishui-menu-row").trim(),
      getComputedStyle(el).borderTopColor,
      p.borderTopColor,
    ];
    probe.remove();
    return result;
  });
  expect(menuRow).toBe("28px");
  expect(rowHeight).toBe(menuRow);
  expect(border).toBe(ideBorder);

  // → opens Git's submenu (focus on its first item); Esc closes only that level.
  await page.keyboard.type("Git");
  const git = root.getByRole("menuitem", { name: "Git", exact: true });
  await expect(git).toBeFocused();
  await page.keyboard.press("ArrowRight");
  const sub = page.locator('.dishui-menu-surface[data-menu-level="1"]');
  await expect(sub).toBeVisible();
  await expect(sub.getByRole("menuitem").first()).toBeFocused();
  await expect(git).toHaveAttribute("aria-expanded", "true");
  await page.keyboard.press("Escape");
  await expect(sub).toHaveCount(0);
  await expect(root).toBeVisible();
  await expect(git).toBeFocused();
  // While the menu is open, the global Escape (→ editor) stands down.
  expect(await popupOpen(page)).toBe(true);
  await expect(editor.locator(".cm-content")).not.toBeFocused();

  await page.keyboard.press("Escape");
  await expect(root).toHaveCount(0);
  await expect.poll(() => popupOpen(page)).toBe(false);
  // Focus went back to the tree, not to the editor.
  await expect(page.getByRole("tree", { name: "Project" })).toContainText("README.md");
  await expect(editor.locator(".cm-content")).not.toBeFocused();
});

test("main menu (frameless title bar) lists a DishUI menu and ←/→ walk the menu bar", async ({ workbench: page }) => {
  await page.evaluate(async () => {
    const { setInvokeRoute } = await import(/* @vite-ignore */ "/src/platform/tauriCore.ts");
    setInvokeRoute((cmd: string) =>
      cmd === "menu_model"
        ? Promise.resolve([
            {
              kind: "submenu",
              id: "file",
              label: "File",
              children: [
                { kind: "placeholder", id: "qa.first", label: "First Placeholder" },
                {
                  kind: "submenu",
                  id: "qa.nested",
                  label: "Nested",
                  children: [{ kind: "placeholder", id: "qa.inner", label: "Inner Placeholder" }],
                },
                { kind: "action", id: "view.zoomIn", label: "Zoom In", hint: null, arg: null },
              ],
            },
            {
              kind: "submenu",
              id: "edit",
              label: "Edit",
              children: [{ kind: "action", id: "view.zoomOut", label: "Zoom Out", hint: null, arg: null }],
            },
          ])
        : null,
    );
    // Only Windows' frameless title bar shows it, next to caption buttons that need Tauri:
    // mount the menu alone, on the app's own React (the dep URLs Vite rewrote main.tsx to).
    const main = await (await fetch("/src/main.tsx")).text();
    const dep = (name: string) => main.match(new RegExp(`"(/node_modules/\\.vite/deps/${name}\\.js[^"]*)"`))![1]!;
    const { default: React } = await import(/* @vite-ignore */ dep("react"));
    const { default: ReactDOM } = await import(/* @vite-ignore */ dep("react-dom_client"));
    const { MainMenu } = await import(/* @vite-ignore */ "/src/workbench/MainMenu.tsx");
    const host = document.createElement("div");
    host.style.cssText = "position: fixed; top: 0; left: 320px; z-index: 5; display: flex";
    document.body.append(host);
    ReactDOM.createRoot(host).render(React.createElement(MainMenu));
  });
  await page.getByRole("button", { name: "Main Menu", exact: true }).click();
  const bar = page.getByRole("menubar");
  const file = bar.getByRole("menuitem", { name: "File", exact: true });
  await expect(file).toHaveAttribute("aria-expanded", "true");
  const list = page.locator('.dishui-menu.dishui-menu-list[data-menu-level="0"]');
  await expect(list).toHaveAttribute("aria-label", "File");
  const nested = list.getByRole("menuitem", { name: "Nested", exact: true });
  await expect(nested).toBeFocused();
  expect(await popupOpen(page)).toBe(true);

  // → on a submenu row opens it; ← closes it again; Esc closes only the submenu.
  await page.keyboard.press("ArrowRight");
  const sub = page.locator('.dishui-menu-surface[data-menu-level="1"]');
  await expect(sub.getByRole("menuitem", { name: "Inner Placeholder" })).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(sub).toHaveCount(0);
  await expect(nested).toBeFocused();
  await expect(file).toHaveAttribute("aria-expanded", "true");

  // Top level: → on a leaf moves to the next menu, ← back.
  await page.keyboard.press("ArrowDown");
  await expect(list.getByRole("menuitem", { name: "Zoom In" })).toBeFocused();
  await page.keyboard.press("ArrowRight");
  await expect(bar.getByRole("menuitem", { name: "Edit", exact: true })).toHaveAttribute("aria-expanded", "true");
  await expect(page.locator('.dishui-menu-list[aria-label="Edit"]').getByRole("menuitem").first()).toBeFocused();
  await page.keyboard.press("ArrowLeft");
  await expect(file).toHaveAttribute("aria-expanded", "true");
  await page.keyboard.press("Escape");
  await expect(bar).toHaveCount(0);
  await expect.poll(() => popupOpen(page)).toBe(false);
});

test("the Git log is a DishUI CommitLog driven by the IDE log store", async ({ workbench: page }) => {
  await page.evaluate(async () => {
    const day = 86_400_000;
    const t0 = Date.UTC(2026, 9, 29, 8);
    const c = (id: string, parents: string[], summary: string, refs: string[] = [], author = "dameng", ago = 0) => ({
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
    const { useGitLog } = await import(/* @vite-ignore */ "/src/features/vcs/logStore.ts");
    const { useVcs } = await import(/* @vite-ignore */ "/src/features/vcs/store.ts");
    useVcs.setState({
      branch: {
        head: "main",
        headCommit: commits[0]!.id,
        upstream: "origin/main",
        ahead: 0,
        behind: 0,
        operation: null,
      },
    });
    useGitLog.setState({
      commits,
      done: true,
      loading: false,
      error: null,
      selected: null,
      selection: [],
      user: "dameng@example.com",
    });
    const main = await (await fetch("/src/main.tsx")).text();
    const dep = (name: string) => main.match(new RegExp(`"(/node_modules/\\.vite/deps/${name}\\.js[^"]*)"`))![1]!;
    const { default: React } = await import(/* @vite-ignore */ dep("react"));
    const { default: ReactDOM } = await import(/* @vite-ignore */ dep("react-dom_client"));
    const { CommitList } = await import(/* @vite-ignore */ "/src/features/vcs/GitLog.tsx");
    const host = document.createElement("div");
    host.id = "gitlog-host";
    host.style.cssText =
      "position: fixed; left: 80px; top: 80px; width: 900px; height: 240px; z-index: 5; display: flex; flex-direction: column; background: var(--bg-tool-window, var(--bg-frame))";
    document.body.append(host);
    ReactDOM.createRoot(host).render(React.createElement(CommitList));
  });
  const list = page.locator("#gitlog-host .dishui-commit-log");
  await expect(list).toHaveCount(1);
  const rows = list.getByRole("option");
  await expect(rows).toHaveCount(5);
  await expect(list.locator('[role="option"][data-head="true"]')).toHaveCount(1);
  await expect(list.getByText("origin & main")).toBeVisible();
  // CommitLog hosts the IDE's interactive graph, including its semantic lane colours.
  const graphs = list.locator('svg[aria-label="Commit graph"]');
  await expect(graphs).toHaveCount(5);
  await expect(graphs.first().locator('path[stroke^="var("]').first()).toHaveAttribute("stroke", "var(--accent)");
  await expect(graphs.nth(1).locator('path[stroke="var(--syn-annotation)"]')).toHaveCount(1);
  // Selection lives in the IDE log store.
  await rows.nth(1).click();
  const selected = () =>
    page.evaluate(async () => {
      const { useGitLog } = await import(/* @vite-ignore */ "/src/features/vcs/logStore.ts");
      return useGitLog.getState().selection;
    });
  expect(await selected()).toEqual(["b2b2b2b2b2"]);
  await page.keyboard.press("ArrowDown");
  expect(await selected()).toEqual(["f6f6f6f6f6"]);
  await expect(rows.nth(2)).toHaveAttribute("aria-selected", "true");
  // → goes to the first parent (IDEA's Go to Parent Commit), not the next row.
  await page.keyboard.press("ArrowRight");
  expect(await selected()).toEqual(["c3c3c3c3c3"]);
  // The commit menu is the IDE's, shown as a DishUI menu.
  await rows.nth(3).click({ button: "right" });
  const menu = page.locator(".dishui-menu-surface");
  await expect(menu).toBeVisible();
  await expect(menu.getByRole("menuitem", { name: /Copy Revision Number/ })).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(menu).toHaveCount(0);
});
