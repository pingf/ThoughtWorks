import { expect, test } from "./fixtures";

test("Vim motions move without inserting keys in the DishUI host editor", async ({ workbench: page }) => {
  await page.evaluate(async () => {
    const backendPath = "/src/editor/core/backend.ts";
    const contributionsPath = "/src/workbench/contributions.ts";
    const settingsPath = "/src/features/vim/settings.ts";
    const { docBackend } = await import(backendPath);
    const { editorService } = await import(contributionsPath);
    docBackend().files.set("/dev/acme-api/vim.txt", "one two\nthree\nfour");
    await editorService().openFile("/dev/acme-api/vim.txt");
    (await import(settingsPath)).setVimEnabled(true);
  });
  const editor = page.locator("[data-editor-host] .cm-editor[data-thoughtworks-vim]");
  await expect(editor).toBeVisible();
  const content = editor.locator(".cm-content");
  await content.evaluate((element) => {
    const view = (element as HTMLElement & { cmTile: { view: import("@codemirror/view").EditorView } }).cmTile.view;
    view.dispatch({ selection: { anchor: 0 } });
    view.focus();
  });
  const snapshot = () =>
    content.evaluate((element) => {
      const view = (element as HTMLElement & { cmTile: { view: import("@codemirror/view").EditorView } }).cmTile.view;
      return { doc: view.state.doc.toString(), head: view.state.selection.main.head };
    });
  for (const [key, head] of [
    ["j", 8],
    ["k", 0],
    ["l", 1],
    ["h", 0],
  ] as const) {
    await page.keyboard.press(key);
    await expect.poll(snapshot).toEqual({ doc: "one two\nthree\nfour", head });
    // Exercise a native text input delivered after Vim already consumed the key.
    await page.keyboard.insertText(key);
    await expect.poll(snapshot).toEqual({ doc: "one two\nthree\nfour", head });
  }
  await page.keyboard.press("i");
  await page.keyboard.type("jk");
  await expect.poll(snapshot).toEqual({ doc: "jkone two\nthree\nfour", head: 2 });
  // The first Escape may close completion; the next leaves Insert mode.
  await page.keyboard.press("Escape");
  await page.keyboard.press("Escape");
  await page.keyboard.press("j");
  await expect.poll(snapshot).toEqual({ doc: "jkone two\nthree\nfour", head: 11 });
});
