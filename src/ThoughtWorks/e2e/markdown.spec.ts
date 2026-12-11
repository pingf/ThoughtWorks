import { expect, openFromTree, test } from "./fixtures";

const SAMPLE = [
  "# Acme Orders API",
  "",
  "Jump to [Setup](#setup).",
  "",
  "<script>window.__pwned = 1</script>",
  "",
  '<img src="x.png" onerror="window.__pwned = 2"> <b style="color:red">kept</b>',
  "",
  "```kotlin",
  "fun main() = println(1)",
  "```",
  "",
  "```mermaid",
  "graph LR",
  "  A --> B",
  "```",
  "",
  "```markmap",
  "# Plan",
  "## Build",
  "## Ship",
  "```",
  "",
  ...Array.from({ length: 40 }, (_, i) => `Paragraph ${i + 1}.\n`),
  "## Setup",
  "",
  "Done.",
  "",
].join("\n");

test("Markdown preview renders, sanitizes, highlights, draws Mermaid and follows anchors", async ({
  workbench: page,
}) => {
  const editor = await openFromTree(page, "README.md");
  await editor.locator(".cm-content").click();
  await page.keyboard.insertText(SAMPLE);

  await page.getByRole("button", { name: "Editor and Preview" }).click();
  const preview = page.getByRole("document", { name: "Markdown preview" });
  await expect(preview.locator("h1#user-content-acme-orders-api")).toHaveText("Acme Orders API");
  // Blocks map back to source lines (scroll sync).
  await expect(preview.locator("h1")).toHaveAttribute("data-sourcepos", /^\d+:1-/);

  // Raw HTML is sanitized but safe markup stays.
  await expect(preview.locator("b")).toHaveText("kept");
  // Raw HTML loses scripts, handlers and its own `style` (the highlighter's inline colours are trusted).
  expect(await preview.locator("script, [onerror]").count()).toBe(0);
  expect(await preview.locator("b").getAttribute("style")).toBeNull();
  expect(await page.evaluate(() => (window as { __pwned?: number }).__pwned)).toBeUndefined();

  // Code is highlighted and Mermaid drawn by dishui's renderer.
  await expect(preview.locator("pre code .token").first()).toHaveText("fun");
  // The diagram is the block's first child; its tool strip (Full screen, Download) follows with icon SVGs.
  await expect(preview.locator(".mermaid-diagram > svg:first-child")).toBeVisible();
  await expect(preview.getByRole("button", { name: "Download image" })).toBeAttached();
  await expect(preview.locator(".markmap-diagram .markmap-node")).toHaveCount(3);

  // Live update while typing.
  await editor.locator(".cm-content").click();
  await page.keyboard.press("Meta+ArrowDown");
  await page.keyboard.insertText("\nTyped *later*.\n");
  await expect(preview.locator("em", { hasText: "later" })).toBeVisible();

  // In-page anchors scroll the preview.
  await page.getByRole("button", { name: "Preview Only" }).click();
  await preview.evaluate((el) => (el.scrollTop = 0));
  await preview.getByRole("link", { name: "Setup" }).click();
  await expect.poll(() => preview.evaluate((el) => el.scrollTop)).toBeGreaterThan(100);
  await expect(preview.locator("h2#user-content-setup")).toBeInViewport();
});

test("a markdown code block keeps its source lines: its list tokens don't take the page's list styles", async ({
  workbench: page,
}) => {
  const editor = await openFromTree(page, "README.md");
  await editor.locator(".cm-content").click();
  await page.keyboard.press("Meta+a");
  await page.keyboard.insertText("```markdown\n- a\n- b\n- c\n```\n\n$E=mc^2$\n");
  await page.getByRole("button", { name: "Editor and Preview" }).click();
  const code = page.getByRole("document", { name: "Markdown preview" }).locator("pre code");
  await expect(code).toHaveText("- a\n- b\n- c");
  // Prism names a list marker `token list`; a `.list` class would lay it out as a flex column.
  expect(await code.locator(".list").count()).toBe(0);
  const lines = await code.evaluate((el) =>
    Math.round(el.getBoundingClientRect().height / parseFloat(getComputedStyle(el).lineHeight)),
  );
  expect(lines).toBe(3);
  await page.screenshot({ path: "test-results/markdown-nested-fence.png" });
});

test("the editor / preview split is draggable and persisted; the preview text width is selectable", async ({
  workbench: page,
}) => {
  await page.evaluate(() => {
    localStorage.removeItem("thoughtworks.markdown.splitRatio");
    localStorage.removeItem("thoughtworks.markdown.previewMaxWidth");
  });
  const editor = await openFromTree(page, "README.md");
  await editor.locator(".cm-content").click();
  await page.keyboard.insertText("# Width\n\n" + "Readable text. ".repeat(200));
  await page.getByRole("button", { name: "Editor and Preview" }).click();
  const preview = page.getByRole("document", { name: "Markdown preview" });
  const prose = preview.locator(".prose");
  await expect(prose).toBeVisible();
  const width = (sel: string) => page.locator(sel).evaluate((el) => Math.round(el.getBoundingClientRect().width));

  const before = await width('[class*="editorPane"]');
  const handle = page.getByRole("separator", { name: "Resize editor and preview" });
  const box = (await handle.boundingBox())!;
  await page.mouse.move(box.x + box.width / 2, box.y + 200);
  await page.mouse.down();
  await page.mouse.move(box.x - 200, box.y + 200, { steps: 10 });
  await page.mouse.up();
  await expect.poll(() => width('[class*="editorPane"]')).toBeLessThan(before - 150);
  const ratio = Number(await page.evaluate(() => localStorage.getItem("thoughtworks.markdown.splitRatio")));
  expect(ratio).toBeGreaterThan(0);
  expect(ratio).toBeLessThan(50);

  await page.getByRole("button", { name: "Preview Options" }).click();
  await page.getByRole("menuitemcheckbox", { name: "720 px" }).click();
  await expect.poll(() => prose.evaluate((el) => getComputedStyle(el).maxWidth)).toBe("720px");

  // Preview only keeps the editor mounted; switching back restores the dragged split.
  await page.getByRole("button", { name: "Preview Only" }).click();
  await expect(page.locator('[class*="editorPane"] .cm-editor')).toHaveCount(1);
  await page.getByRole("button", { name: "Editor and Preview" }).click();
  await expect.poll(() => width('[class*="editorPane"]')).toBeLessThan(before - 150);
});
