import { chromium } from "@playwright/test";
const MD = ["# Map", "", "```markmap", "# Web 开发学习路径", "", "## 前端基础", "### HTML", "- 语义化标签", "- 表单元素", "- SEO 优化", "", "### CSS", "- 布局", "  - Flexbox", "  - Grid", "  - Position", "- 响应式设计", "- 动画效果", "", "## 后端", "### Node.js", "### 数据库", "```", "", "After."].join("\n");
const browser = await chromium.launch({ executablePath: "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" });
const errs = [];
for (const theme of ["light", "dark"]) {
  const page = await browser.newPage({ viewport: { width: 1500, height: 900 } });
  page.on("pageerror", (e) => errs.push(e.message)); page.on("console", (m) => m.type() === "error" && errs.push(m.text().slice(0, 200)));
  await page.addInitScript(() => Object.defineProperty(Navigator.prototype, "platform", { get: () => "MacIntel" }));
  await page.goto("http://localhost:1471/");
  console.log("splash text:", await page.locator(".splash-text").textContent().catch(() => "(gone)"));
  await page.getByRole("treeitem", { name: "README.md", exact: true }).dblclick();
  await page.evaluate((t) => { document.documentElement.dataset.theme = t; }, theme);
  await page.locator(".cm-content").first().click();
  await page.keyboard.press("Meta+a");
  await page.keyboard.insertText(MD);
  await page.getByRole("button", { name: "Editor and Preview" }).click();
  await page.locator(".markmap-diagram svg").waitFor({ timeout: 10000 }).catch(() => {});
  await page.waitForTimeout(1500);
  console.log(theme, await page.evaluate(() => { const m = document.querySelector(".markmap-diagram"); const svg = m?.querySelector("svg"); const t = svg?.querySelector("foreignObject div, text"); return JSON.stringify({ exists: !!m, svg: !!svg, size: svg && `${Math.round(svg.getBoundingClientRect().width)}x${Math.round(svg.getBoundingClientRect().height)}`, nodes: svg?.querySelectorAll("g.markmap-node").length, textColor: t && getComputedStyle(t).color, font: t && getComputedStyle(t).font.slice(0, 80), lineColor: svg && getComputedStyle(svg.querySelector("path.markmap-link") ?? svg).stroke, bg: m && getComputedStyle(m).backgroundColor }); }));
  await page.screenshot({ path: `../../plans/progress/p7-markmap-${theme}.png` });
  await page.close();
}
console.log("errors", JSON.stringify(errs));
await browser.close();
