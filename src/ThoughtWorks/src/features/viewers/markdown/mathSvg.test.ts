import { expect, it } from "vitest";
import { renderMath } from "@/editor/lsp/renderMarkdownMath";
import { renderMathSvg } from "./mathSvg";

it("renders inline and display equations as independent SVGs with accessible MathML", () => {
  const root = document.createElement("div");
  root.innerHTML =
    '<strong><span data-math="inline">v_0</span></strong> and <span data-math="inline">v_0</span>.<div data-math="display">v_0</div>';
  renderMathSvg(root);

  const inline = root.querySelectorAll('[data-math-svg="inline"] > svg');
  const display = root.querySelectorAll('[data-math-svg="display"] > svg');
  expect(inline).toHaveLength(2);
  expect(display).toHaveLength(1);
  expect(root.querySelector("strong > [data-math-svg] > svg")?.getAttribute("aria-label")).toBe("v_0");
  expect(root.querySelectorAll("mjx-assistive-mml math")).toHaveLength(3);
  expect([...inline, ...display].every((svg) => svg.querySelector("path[d]"))).toBe(true);
  expect(inline[0]!.innerHTML).toBe(inline[1]!.innerHTML);
  expect(inline[0]!.firstChild).not.toBe(inline[1]!.firstChild);
});

it("leaves unsupported formulas for KaTeX without enabling TeX links", () => {
  const root = document.createElement("div");
  root.innerHTML = String.raw`<span data-math="inline">\href{https://example.com}{x}</span>`;
  renderMathSvg(root);
  expect(root.querySelector('[data-math="inline"]')?.textContent).toBe(String.raw`\href{https://example.com}{x}`);
  renderMath(root);
  expect(root.querySelector(".katex")).not.toBeNull();
  expect(root.querySelector("a")).toBeNull();
});
