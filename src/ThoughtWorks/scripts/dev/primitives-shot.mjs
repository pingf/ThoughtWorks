// Screenshots of the P3 primitives (menu, tooltip, tabs, tree, dialog, search popup, tool windows)
// for a manual visual check against thoughtworks; pair with diff-shots.mjs.
// node scripts/dev/primitives-shot.mjs <url> <outDir> [light|dark]
import { chromium } from "@playwright/test";
import { mkdirSync } from "node:fs";

const [url, dir, theme = "light"] = process.argv.slice(2);
mkdirSync(dir, { recursive: true });
const browser = await chromium.launch({ executablePath: "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" });
const page = await browser.newPage({ viewport: { width: 1400, height: 860 } });
await page.addInitScript(() => Object.defineProperty(Navigator.prototype, "platform", { get: () => "MacIntel" }));
const errors = [];
page.on("pageerror", (e) => errors.push(e.message));
const shot = async (name) => {
  await page.mouse.move(1399, 500);
  await page.waitForTimeout(400);
  await page.screenshot({ path: `${dir}/${theme}-${name}.png`, animations: "disabled", caret: "hide" });
};
const hoverShot = async (name) => {
  await page.waitForTimeout(1200);
  await page.screenshot({ path: `${dir}/${theme}-${name}.png`, animations: "disabled", caret: "hide" });
};

await page.goto(url);
await page.getByRole("treeitem", { name: /acme-api/ }).waitFor();
await page.evaluate((t) => { document.documentElement.dataset.theme = t; }, theme);
for (const name of ["build.gradle.kts", "settings.gradle.kts"]) {
  await page.getByRole("treeitem", { name, exact: true }).dblclick();
  await page.locator(".cm-content").first().waitFor();
}
await page.getByRole("treeitem", { name: "src", exact: true }).click();
await page.keyboard.press("ArrowRight");
await shot("workbench");

await page.locator(`button[aria-label="Search Everywhere"]`).hover();
await hoverShot("tooltip");

await page.getByRole("treeitem", { name: "build.gradle.kts", exact: true }).click({ button: "right" });
await page.getByRole("menu").first().waitFor();
await shot("tree-menu");
await page.keyboard.press("Escape");

await page.getByRole("tab", { name: /build\.gradle\.kts/ }).first().click({ button: "right" });
await page.getByRole("menu").first().waitFor();
await shot("tab-menu");
await page.keyboard.press("Escape");

await page.locator(".cm-content").first().click();
await page.keyboard.press("Shift");
await page.keyboard.press("Shift");
await page.getByRole("dialog").first().waitFor();
await page.keyboard.type("build");
await shot("search");
await page.keyboard.press("Escape");

await page.keyboard.press("Meta+,");
const settings = page.getByRole("dialog", { name: "Settings", exact: true });
await settings.waitFor();
await shot("settings");
await settings.locator('[role="treeitem"][aria-level="2"]').filter({ hasText: /^Appearance$/ }).click();
await shot("settings-appearance");
await page.keyboard.press("Escape");

await page.keyboard.press("Meta+4");
await shot("run");
await page.keyboard.press("Meta+4");
await page.keyboard.press("Meta+6");
await shot("problems");
await page.keyboard.press("Meta+6");
await page.keyboard.press("Alt+F12");
await page.locator(".xterm").waitFor();
await shot("terminal");

console.log(theme, "errors", JSON.stringify(errors));
await browser.close();
