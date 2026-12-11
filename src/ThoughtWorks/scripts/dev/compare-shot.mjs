// Compares the workbench of references/thoughtworks and src/ThoughtWorks (manual visual check).
// node e2e-shot.mjs <baseUrl> <out.png>
import { chromium } from "@playwright/test";

const [url, out] = process.argv.slice(2);
const browser = await chromium.launch({ executablePath: "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" });
const page = await browser.newPage({ viewport: { width: 1400, height: 860 } });
await page.addInitScript(() => Object.defineProperty(Navigator.prototype, "platform", { get: () => "MacIntel" }));
const errors = [];
page.on("pageerror", (e) => errors.push(e.message));
await page.goto(url);
await page.getByRole("treeitem", { name: /acme-api/ }).waitFor();
await page.getByRole("treeitem", { name: "build.gradle.kts", exact: true }).dblclick();
await page.locator(".cm-content").first().waitFor();
await page.waitForTimeout(800);
await page.screenshot({ path: out, animations: "disabled" });
console.log("errors", JSON.stringify(errors));
await browser.close();
