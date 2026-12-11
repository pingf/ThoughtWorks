/** Compatibility entry for streamed replies; parsing, SVG rendering and caching belong to DishUI. */
import { renderMermaidIn as renderHostMermaid } from "dishui/markdown";

import { fontsLoaded } from "@/platform/fonts";
import { themeKey } from "@/platform/themeWatch";
import { svgElementSize } from "@/ui/svgSize";
import { hostDrawing, hostedSvg } from "./diagramHost";
import { attachDiagramTools } from "./mermaidTools";

export { hasMermaid, resetMermaidForTests, MERMAID_SELECTOR, type MermaidPass } from "dishui/markdown";

/** Draws `[data-mermaid]` placeholders in shadow roots; each drawn diagram gets the full-screen / PNG tool strip. */
export function renderMermaidIn(root: HTMLElement, previous: Node[] = []) {
  return renderHostMermaid(root, previous, {
    fontsReady: fontsLoaded,
    cacheKey: themeKey(),
    hostSvg: hostDrawing,
    decorate: attachDiagramTools,
  });
}

export type MermaidSvgResult = { svg: string; width?: number } | { error: string };

/**
 * Renders a single Mermaid diagram source to a sanitized SVG string (using the
 * active IDE theme and shared DishUI diagram cache) for sandboxed MDX previews.
 */
export async function renderMermaidSvg(
  source: string,
  isLive: () => boolean = () => true,
): Promise<MermaidSvgResult | null> {
  if (!isLive()) return null;
  const host = document.createElement("div");
  const block = document.createElement("div");
  block.setAttribute("data-mermaid", "");
  const pre = document.createElement("pre");
  const code = document.createElement("code");
  code.textContent = source.replace(/\n+$/, "");
  pre.append(code);
  block.append(pre);
  host.append(block);

  const pass = renderHostMermaid(host, [], {
    fontsReady: fontsLoaded,
    cacheKey: themeKey(),
  });
  try {
    await pass.done;
    if (!isLive()) return null;
    const state = block.getAttribute("data-mermaid-state");
    if (state === "error") {
      return { error: block.querySelector('[role="alert"]')?.textContent ?? "Mermaid render error" };
    }
    const svgEl = hostedSvg(block) ?? block.querySelector("svg");
    if (!svgEl) return null;
    const size = svgElementSize(svgEl);
    return {
      svg: svgEl.outerHTML,
      ...(size ? { width: Number(size.w.toFixed(2)) } : {}),
    };
  } finally {
    pass.cancel();
  }
}
