import { afterEach, describe, expect, it, vi } from "vitest";
import { act } from "@testing-library/react";
import type { MarkupElement } from "./markdown";
import type { ProjectInfo } from "@/platform/ipc";
import { useProject } from "@/platform/project";
import { sourceLink } from "./markdown";

const mounted: MarkupElement[] = [];
afterEach(async () => {
  await act(async () =>
    mounted.splice(0).forEach((el) => {
      el.destroy();
      el.remove();
    }),
  );
});

// A fresh module per test: the renderer is loaded lazily and cached module-wide.
async function freshMarkdown() {
  vi.resetModules();
  return import("./markdown");
}

describe("markdown rendering", () => {
  it.each([
    "<style>body{outline:7px solid red}</style>",
    '<form action="https://example.com/x"><button>go</button></form>',
    '<div style="position:fixed">x</div>',
    '<link rel="stylesheet" href="https://example.com/x.css">',
    '<meta http-equiv="refresh" content="0;url=https://example.com">',
    '<base href="https://example.com/">',
    '<iframe src="https://example.com"></iframe>',
    '<button formaction="https://example.com/x">go</button>',
  ])("keeps raw markup from reaching the page: %s", async (raw) => {
    const md = await freshMarkdown();
    await md.loadMarkdown();
    let el!: MarkupElement;
    await act(async () => {
      el = md.renderMarkup({ kind: "markdown", value: `text\n\n${raw}\n` });
      mounted.push(el);
    });
    await vi.waitFor(() => expect(el.querySelector(".prose")).not.toBeNull());
    expect(el.querySelector("style, form, link, meta, base, iframe, [style], [formaction]")).toBeNull();
    expect(el.textContent).not.toContain("outline");
  });

  it("keeps the links and tables comments and docs rely on", async () => {
    const md = await freshMarkdown();
    await md.loadMarkdown();
    let el!: MarkupElement;
    await act(async () => {
      el = md.renderMarkup({
        kind: "markdown",
        value: "[doc](jdt://contents/a.class) [web](https://example.com)\n\n| A |\n| - |\n| 1 |\n",
      });
      mounted.push(el);
    });
    await vi.waitFor(() => expect(el.querySelector("td")?.textContent).toBe("1"));
    expect([...el.querySelectorAll("a")].map((a) => a.getAttribute("href"))).toEqual([
      "jdt://contents/a.class",
      "https://example.com",
    ]);
  });

  it("shows plain text until DishUI loads, then renders sanitized markup", async () => {
    const md = await freshMarkdown();
    const el = md.renderMarkup({ kind: "markdown", value: "**bold** <img src=x onerror=alert(1)>" });
    mounted.push(el);
    expect(el.querySelector(".cm-lsp-plain")?.textContent).toBe("**bold** <img src=x onerror=alert(1)>");
    await act(async () => {
      await md.loadMarkdown();
    });
    await vi.waitFor(() => expect(el.querySelector("strong")?.textContent).toBe("bold"));
    expect(el.querySelector("img")?.getAttribute("onerror")).toBeNull();
    expect(el.querySelector("img")?.getAttribute("src")).toBeNull();
  });

  it("renders through DishUI once loaded and keeps plaintext literal", async () => {
    const md = await freshMarkdown();
    await md.loadMarkdown();
    let el!: MarkupElement;
    await act(async () => {
      el = md.renderMarkup({ kind: "markdown", value: "Use `x`.\n\n```js\nconst x = 1;\n```" });
      mounted.push(el);
    });
    expect(el.querySelector(".prose")).not.toBeNull();
    expect(el.querySelector("p > code")?.textContent).toBe("x");
    expect(el.querySelector("pre .token")).not.toBeNull();
    const plain = md.renderMarkup({ kind: "plaintext", value: "<b>" });
    mounted.push(plain);
    expect(plain.querySelector(".cm-lsp-plain")?.textContent).toBe("<b>");
    expect(plain.querySelector("b")).toBeNull();
  });

  it("preserves source links and resolves relative links without loading remote images", async () => {
    const md = await freshMarkdown();
    await md.loadMarkdown();
    const onLink = vi.fn(() => true);
    let el!: MarkupElement;
    await act(async () => {
      el = md.renderMarkup(
        {
          kind: "markdown",
          value:
            "[relative](../src/a.ts#L2) [java](jdt://contents/Foo#L42) [unsafe](javascript:alert%281%29) ![remote](https://example.com/a.png)",
        },
        null,
        onLink,
        "/repo/docs/readme.md",
      );
      mounted.push(el);
    });
    const [relative, java, unsafe] = el.querySelectorAll("a");
    relative!.click();
    expect(onLink).toHaveBeenLastCalledWith("file:///repo/src/a.ts#L2", expect.any(MouseEvent));
    java!.click();
    expect(onLink).toHaveBeenLastCalledWith("jdt://contents/Foo#L42", expect.any(MouseEvent));
    expect(unsafe!.getAttribute("href") ?? "").toBe("");
    expect(el.querySelector("img")?.getAttribute("src")).toBeNull();
  });

  it("does not mount after disposal while loading, and destroy is idempotent", async () => {
    const md = await freshMarkdown();
    const el = md.renderMarkup({ kind: "markdown", value: "**late**" });
    mounted.push(el);
    el.destroy();
    await act(async () => {
      await md.loadMarkdown();
    });
    expect(el.childElementCount).toBe(0);
    expect(() => el.destroy()).not.toThrow();
  });

  it("does not mount a stale completion panel that CodeMirror never attached", async () => {
    const md = await freshMarkdown();
    await md.loadMarkdown();
    const el = md.renderMarkup({ kind: "markdown", value: "**stale**" }, null, undefined, undefined, true);
    mounted.push(el);
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 10));
    });
    expect(el.querySelector(".prose")).toBeNull();
  });
});

// On Windows, opening `//server/share` signs in to that server with the user's credentials.
describe("sourceLink", () => {
  const project = (root: string | null) =>
    useProject.setState({ project: root === null ? null : ({ root } as ProjectInfo) });

  it("reads the file and position a documentation link names", () => {
    project("C:/repo");
    expect(sourceLink("file:///C:/repo/src/a.py#L12,5")).toEqual({ path: "/C:/repo/src/a.py", line: 11, col: 4 });
    expect(sourceLink("file:///p/src/cart.ts#L20%2C3")).toEqual({ path: "/p/src/cart.ts", line: 19, col: 2 });
    expect(sourceLink("https://example.com/a.py")).toBeNull();
  });

  it("names no share the project is not on", () => {
    for (const root of ["C:/repo", "//nas/work/app", null]) {
      project(root);
      expect(sourceLink("file:////evil/share/a.py#L3"), String(root)).toBeNull();
      expect(sourceLink("file:///%5C%5Cevil/share/a.py"), String(root)).toBeNull();
    }
    project("//nas/work/app");
    expect(sourceLink("file:////NAS/work/lib/a.py#L3")).toEqual({ path: "//NAS/work/lib/a.py", line: 2, col: 0 });
  });
});
