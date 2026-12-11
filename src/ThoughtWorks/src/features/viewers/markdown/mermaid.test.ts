import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { fireEvent } from "@testing-library/react";
import { hasMermaid, renderMermaidIn, resetMermaidForTests } from "./mermaid";
import { hostedSvg } from "./diagramHost";
import { findMatchesInNode } from "./highlight";

const engine = vi.hoisted(() => ({ initialize: vi.fn(), render: vi.fn() }));
const host = vi.hoisted(() => ({ revision: "light", fonts: vi.fn().mockResolvedValue(undefined) }));
vi.mock("@/platform/fonts", () => ({ fontsLoaded: host.fonts }));
vi.mock("@/platform/themeWatch", () => ({ themeKey: () => host.revision }));
// Exercise the actual DishUI host renderer/queue/cache; only the SVG engine is controlled.
vi.mock("dishui/markdown", async (original) => {
  const api = await original<typeof import("dishui/markdown")>();
  return {
    ...api,
    renderMermaidIn: (root: HTMLElement, previous: Node[], options: import("dishui/markdown").MermaidHostOptions) =>
      api.renderMermaidIn(root, previous, { ...options, engine }),
  };
});

const files = vi.hoisted(() => ({ save: vi.fn(async (_options: unknown): Promise<string | null> => null) }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ save: files.save }));

const backend = vi.hoisted(() => ({ invokeLocal: vi.fn(async (): Promise<unknown> => null) }));
vi.mock("@/platform/tauriCore", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/platform/tauriCore")>()),
  invokeLocal: backend.invokeLocal,
}));

const passes: ReturnType<typeof renderMermaidIn>[] = [];
/** The drawings under `container`, from the shadow roots that hold them. */
function drawn(container: ParentNode): SVGSVGElement[] {
  return [...container.querySelectorAll(".mermaid-drawing")].map((el) => el.shadowRoot!.querySelector("svg")!);
}
function root(...sources: string[]) {
  const items = sources.length ? sources : ["flowchart TD\nA-->B"];
  const el = document.createElement("div");
  for (const source of items) {
    const block = document.createElement("div");
    block.setAttribute("data-mermaid", "");
    block.innerHTML = "<pre><code></code></pre><button data-copy>Copy</button>";
    block.querySelector("code")!.textContent = source;
    el.append(block);
  }
  document.body.append(el);
  return el;
}
function draw(el: HTMLElement, previous: Node[] = []) {
  const pass = renderMermaidIn(el, previous);
  passes.push(pass);
  return pass;
}
function svg(id: string, label = "flowchart TD") {
  return (
    `<svg id="${id}" viewBox="0 0 20 20">` +
    `<style>#${id}{color:red} #${id} .node{fill:blue}</style>` +
    `<defs><marker id="${id}-arrow"/></defs>` +
    `<path marker-end="url(#${id}-arrow)"/><text>${label}</text></svg>`
  );
}
beforeEach(() => {
  resetMermaidForTests();
  vi.clearAllMocks();
  host.revision = "light";
  engine.render.mockImplementation(async (id: string, source: string) => {
    const temp = document.createElement("div");
    temp.id = `d${id}`;
    document.body.append(temp);
    return { svg: svg(id, source.split("\n")[0]) };
  });
});
afterEach(() => {
  passes.splice(0).forEach((pass) => pass.cancel());
  document.body.replaceChildren();
});

describe("DishUI shared Mermaid adapter", () => {
  it("renders with strict security, host fonts, retained source and temporary-node cleanup", async () => {
    const el = root();
    expect(hasMermaid(el)).toBe(true);
    const pass = draw(el);
    expect(pass.async).toBe(true);
    await pass.done;
    expect(engine.initialize).toHaveBeenCalledWith(
      expect.objectContaining({ securityLevel: "strict", htmlLabels: false, suppressErrorRendering: true }),
    );
    expect(host.fonts).toHaveBeenCalled();
    expect(el.querySelector("[data-mermaid]")?.getAttribute("data-mermaid-state")).toBe("ok");
    expect(el.querySelector("code")?.textContent).toBe("flowchart TD\nA-->B");
    expect(el.querySelector("button[data-copy]")).not.toBeNull();
    expect(hostedSvg(el)).not.toBeNull();
    expect(document.body.querySelector(":scope > [id^='ddishui']")).toBeNull();
  });

  it("keeps native math labels inside their SVG foreign objects on WebKit", async () => {
    engine.render.mockResolvedValueOnce({
      svg:
        '<svg id="tw-math"><foreignObject><div><span class="katex"><math><mi>x</mi></math></span>' +
        '<span class="katex"><span class="katex-html">y</span></span></div></foreignObject></svg>',
    });
    const el = root();
    await draw(el).done;
    const svgEl = hostedSvg(el)!;
    const labels = [...svgEl.querySelectorAll<HTMLElement>("foreignObject .katex")];
    expect(labels[0]!.style.position).toBe("static");
    expect(labels[1]!.style.position).toBe("");
  });

  it("keeps each drawing's stylesheet in its own shadow root, out of the document", async () => {
    const el = root();
    const previous: Node[] = [];
    await draw(el, previous).done;
    // The stand-in for an edited diagram, and the full-screen copy.
    let resolveEdited: ((value: { svg: string }) => void) | undefined;
    engine.render.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          resolveEdited = resolve;
        }),
    );
    const edited = root("flowchart TD\nA-->C");
    const editedPass = draw(edited, previous);
    await vi.waitFor(() => expect(resolveEdited).toBeTypeOf("function"));
    el.querySelector<HTMLButtonElement>('[data-mermaid-tools] button[aria-label="Full screen"]')!.click();
    const drawings = drawn(document);
    expect(drawings).toHaveLength(3);
    for (const drawing of drawings) expect(drawing.querySelector("style")).not.toBeNull();
    expect(document.body.querySelectorAll("style")).toHaveLength(0);
    document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    editedPass.cancel();
    resolveEdited!({ svg: svg("edited") });
    await editedPass.done;
  });

  it("lets Find in Preview match the labels of a drawing", async () => {
    const el = root("sequenceDiagram\n    A->B:test");
    await draw(el).done;
    const [match, ...rest] = findMatchesInNode(el, {
      search: "sequenceDiagram",
      caseSensitive: false,
      wholeWord: false,
      regexp: false,
    });
    expect(rest).toHaveLength(0);
    expect(match!.startContainer.parentElement?.localName).toBe("text");
    expect(match!.startContainer.getRootNode()).toBe(el.querySelector(".mermaid-drawing")!.shadowRoot);
  });

  it("renders repeated diagrams once in the same pass", async () => {
    const diagram = 'flowchart LR\n A["$$x^2$$"] --> B';
    const el = root(diagram, diagram, diagram.replace("x^2", "x^3"));
    await draw(el).done;
    const drawings = drawn(el);
    expect(engine.render).toHaveBeenCalledTimes(2);
    expect(drawings).toHaveLength(3);
    expect(new Set(drawings.map((drawing) => drawing.id)).size).toBe(3);
  });

  it("applies cache hits synchronously with fresh SVG/marker/CSS ids and invalidates on host theme changes", async () => {
    const first = root();
    await draw(first).done;
    const second = root();
    const cached = draw(second);
    expect(cached.async).toBe(false);
    expect(engine.render).toHaveBeenCalledTimes(1);
    const idsOf = (container: HTMLElement) => {
      const drawing = hostedSvg(container)!;
      return [drawing, ...drawing.querySelectorAll("[id]")].map((node) => node.id);
    };
    const firstIds = idsOf(first);
    const secondIds = idsOf(second);
    expect(firstIds.filter((id) => secondIds.includes(id))).toEqual([]);
    const copy = hostedSvg(second)!;
    expect(copy.querySelector("style")!.textContent).toContain(`#${copy.id}{`);
    expect(copy.querySelector("style")!.textContent).toContain(`#${copy.id} .node`);
    const marker = copy.querySelector("marker")!.id;
    expect(copy.querySelector("path")!.getAttribute("marker-end")).toBe(`url(#${marker})`);
    host.revision = "dark";
    const themed = draw(root());
    expect(themed.async).toBe(true);
    await themed.done;
    expect(engine.render).toHaveBeenCalledTimes(2);
  });

  it("keeps the rendered diagram and zoom while later streaming passes take ownership", async () => {
    const el = root();
    const first = draw(el);
    await first.done;
    const drawing = hostedSvg(el)!;
    const output = el.querySelector<HTMLElement>(".mermaid-output")!;
    fireEvent.keyDown(output, { key: "+" });
    const transform = drawing.style.transform;
    const previous: Node[] = [];
    const second = draw(el, previous);
    expect(second.async).toBe(false);
    expect(hostedSvg(el)).toBe(drawing);
    expect(previous[0]).toBe(drawing);
    expect(drawing.style.transform).toBe(transform);
    first.cancel();
    fireEvent.keyDown(output, { key: "+" });
    expect(drawing.style.transform).not.toBe(transform);
    second.cancel();
    expect(output.hasAttribute("data-mermaid-interactive")).toBe(false);
    const third = draw(el);
    expect(hostedSvg(el)).toBe(drawing);
    fireEvent.keyDown(output, { key: "+" });
    expect(output.dataset.mermaidZoomed).toBe("true");
    third.cancel();
  });

  it("keeps a stale diagram while streaming and completes only when its replacement is drawn", async () => {
    const previous: Node[] = [];
    await draw(root(), previous).done;
    let complete!: () => void;
    engine.render.mockImplementationOnce(
      (id: string) =>
        new Promise((resolve) => {
          complete = () => resolve({ svg: svg(id) });
        }),
    );
    const next = root("flowchart TD\nA-->C");
    const pass = draw(next, previous);
    expect(hostedSvg(next)).not.toBeNull();
    const done = vi.fn();
    void pass.done.then(done);
    await vi.waitFor(() => expect(complete).toBeTypeOf("function"));
    expect(done).not.toHaveBeenCalled();
    complete();
    await pass.done;
    expect(done).toHaveBeenCalledTimes(1);
    expect(previous[0]).toBe(hostedSvg(next));
  });

  it("settles cancellation promptly and never commits an obsolete render", async () => {
    let complete!: () => void;
    engine.render.mockImplementationOnce(
      (id: string) =>
        new Promise((resolve) => {
          complete = () => resolve({ svg: svg(id) });
        }),
    );
    const el = root();
    const pass = draw(el);
    await vi.waitFor(() => expect(complete).toBeTypeOf("function"));
    pass.cancel();
    await pass.done;
    complete();
    await draw(root("flowchart TD\nX-->Y")).done; // Drain the shared queue.
    expect(hostedSvg(el)).toBeNull();
  });

  it("shows render errors as inert text and supports keyboard zoom/reset with owned cleanup", async () => {
    engine.render.mockRejectedValueOnce(new Error('<img src=x onerror="alert(1)">'));
    const failed = root();
    await draw(failed).done;
    expect(failed.querySelector("[role=alert]")?.textContent).toContain("<img");
    expect(failed.querySelector("img")).toBeNull();
    const el = root("flowchart TD\nX-->Y");
    const first = draw(el);
    await first.done;
    const second = draw(el);
    first.cancel(); // An older pass cannot release a newer pass's interactions.
    const output = el.querySelector<HTMLElement>(".mermaid-output")!;
    fireEvent.keyDown(output, { key: "+" });
    expect(output.dataset.mermaidZoomed).toBe("true");
    fireEvent.keyDown(output, { key: "0" });
    expect(hostedSvg(output)!.style.transform).toBe("");
    second.cancel();
    expect(output.hasAttribute("data-mermaid-interactive")).toBe(false);
  });

  it("records a diagram's natural width so preview font zoom scales it without clamping", async () => {
    engine.render.mockResolvedValueOnce({
      svg: '<svg id="thoughtworks-mermaid-1" width="100%" style="max-width: 540px;" viewBox="0 0 540 320"><text>flow</text></svg>',
    });
    const el = root();
    await draw(el).done;
    const svgEl = hostedSvg(el)!;
    expect(svgEl.hasAttribute("data-natural-width")).toBe(true);
    expect(svgEl.style.getPropertyValue("--diagram-width")).toBe("540px");
    expect(svgEl.style.maxWidth).toBe("calc(min(var(--diagram-width), 100%) * var(--markdown-zoom-scale, 1))");
  });

  it("puts full-screen and download tools on a drawn diagram, replaced (not stacked) on redraw", async () => {
    const el = root();
    await draw(el).done;
    const tools = el.querySelectorAll<HTMLElement>("[data-mermaid] > [data-mermaid-tools]");
    expect(tools).toHaveLength(1);
    expect([...tools[0]!.querySelectorAll("button")].map((b) => b.getAttribute("aria-label"))).toEqual([
      "Full screen",
      "Download image",
    ]);
    resetMermaidForTests();
    await draw(el).done;
    expect(el.querySelectorAll("[data-mermaid] > [data-mermaid-tools]")).toHaveLength(1);
    expect(tools[0]!.isConnected).toBe(false);
  });

  it("previews a diagram over the window and closes on Escape", async () => {
    const el = root();
    await draw(el).done;
    const button = el.querySelector<HTMLButtonElement>('[data-mermaid-tools] button[aria-label="Full screen"]')!;
    button.focus();
    button.click();
    const overlay = document.querySelector<HTMLElement>("[data-mermaid-preview]")!;
    expect(overlay).not.toBeNull();
    expect(overlay.getAttribute("role")).toBe("dialog");
    expect(drawn(overlay)).toHaveLength(1);
    // The copy gets fresh ids, so it doesn't resolve its markers against the diagram behind it.
    expect(drawn(overlay)[0]!.getAttribute("id")).not.toBe(drawn(el)[0]!.getAttribute("id"));

    // The canvas fills the window (400×600 in tests) and the fitted 20×20 drawing (3× → 60×60) is centred in it.
    const pan = overlay.querySelector<HTMLElement>(".pan-zoom-content")!;
    const canvas = pan.parentElement!;
    const centered = "translate(170px, 270px) scale(1)";
    expect(pan.style.transform).toBe(centered);

    // The whole canvas is a drag surface, at the fitted size and once zoomed.
    canvas.setPointerCapture = () => {};
    const drag = (dx: number, dy: number) => {
      canvas.dispatchEvent(new MouseEvent("pointerdown", { button: 0, clientX: 100, clientY: 100, bubbles: true }));
      canvas.dispatchEvent(
        new MouseEvent("pointermove", { buttons: 1, clientX: 100 + dx, clientY: 100 + dy, bubbles: true }),
      );
      canvas.dispatchEvent(new MouseEvent("pointerup", { clientX: 100 + dx, clientY: 100 + dy, bubbles: true }));
    };
    drag(40, 30);
    expect(pan.style.transform).not.toBe(centered);
    canvas.dispatchEvent(new MouseEvent("dblclick", { bubbles: true }));
    expect(pan.style.transform).toBe(centered);

    // A plain wheel keeps scrolling the page; ⌘/Ctrl+wheel zooms in a gentle step.
    const wheel = (ctrlKey: boolean) =>
      canvas.dispatchEvent(
        new WheelEvent("wheel", { deltaY: -120, clientX: 100, clientY: 100, ctrlKey, bubbles: true, cancelable: true }),
      );
    wheel(false);
    expect(pan.style.transform).toBe(centered);
    wheel(true);
    const zoom = Number(/scale\(([\d.]+)\)/.exec(pan.style.transform)?.[1]);
    expect(zoom).toBeGreaterThan(1);
    expect(zoom).toBeLessThan(1.3);
    const zoomed = pan.style.transform;
    drag(40, 30);
    expect(pan.style.transform).not.toBe(zoomed);

    document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    expect(document.querySelector("[data-mermaid-preview]")).toBeNull();
    expect(document.activeElement).toBe(button);
  });

  it("redraws the full-screen view when the diagram is redrawn behind it", async () => {
    const el = root();
    await draw(el).done;
    el.querySelector<HTMLButtonElement>('[data-mermaid-tools] button[aria-label="Full screen"]')!.click();
    const overlay = document.querySelector<HTMLElement>("[data-mermaid-preview]")!;
    const pan = overlay.querySelector<HTMLElement>(".pan-zoom-content")!;
    const before = drawn(overlay)[0]!;
    pan.parentElement!.dispatchEvent(
      new WheelEvent("wheel", { deltaY: -120, ctrlKey: true, bubbles: true, cancelable: true }),
    );
    const zoomed = pan.style.transform;

    host.revision = "dark";
    engine.render.mockImplementationOnce(async (id: string) => ({ svg: `<svg id="${id}"><text>redrawn</text></svg>` }));
    await draw(el).done;
    const after = drawn(overlay)[0]!;
    expect(after).not.toBe(before);
    expect(after.textContent).toBe("redrawn");
    expect(overlay.querySelector(".mermaid-drawing")!.parentElement).toBe(pan);
    expect(pan.style.transform).toBe(zoomed);

    document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    host.revision = "light";
    await draw(el).done;
    expect(document.querySelector("[data-mermaid-preview]")).toBeNull();
  });

  it("saves a diagram as a PNG through the file dialog", async () => {
    // Draw first: DishUI resolves the content palette through its own canvas.
    const el = root();
    await draw(el).done;
    const context = { fillStyle: "", scale: vi.fn(), fillRect: vi.fn(), drawImage: vi.fn() };
    const getContext = vi
      .spyOn(HTMLCanvasElement.prototype, "getContext")
      .mockReturnValue(context as unknown as CanvasRenderingContext2D);
    const toDataURL = vi.spyOn(HTMLCanvasElement.prototype, "toDataURL").mockReturnValue("data:image/png;base64,AAAA");
    class FakeImage {
      onload: (() => void) | null = null;
      onerror: (() => void) | null = null;
      set src(_url: string) {
        queueMicrotask(() => this.onload?.());
      }
    }
    vi.stubGlobal("Image", FakeImage);
    files.save.mockResolvedValueOnce("/tmp/diagram.png");
    try {
      el.querySelector<HTMLButtonElement>('[data-mermaid-tools] button[aria-label="Download image"]')!.click();
      await vi.waitFor(() => expect(backend.invokeLocal).toHaveBeenCalled());
      expect(backend.invokeLocal).toHaveBeenCalledWith("plugin_web_save_file", {
        path: "/tmp/diagram.png",
        base64: "AAAA",
      });
      expect(context.drawImage).toHaveBeenCalled();
      expect(files.save.mock.calls[0]![0]).toEqual(expect.objectContaining({ defaultPath: "mermaid-diagram.png" }));
    } finally {
      getContext.mockRestore();
      toDataURL.mockRestore();
      vi.unstubAllGlobals();
    }
  });
});
