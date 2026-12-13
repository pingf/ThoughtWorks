import { afterEach, describe, expect, it } from "vitest";
import { act, cleanup, render } from "@testing-library/react";
import { createElement } from "react";
import { MarkdownBody } from "./preview";
import {
  anchorIds,
  createMarkdownRenderer,
  frontMatter,
  headingLine,
  joinPath,
  previewOffsetForLine,
  previewLineAtOffset,
  previewUrl,
  renderMarkdown,
  resolveLink,
  slugify,
  sourceLineOf,
  topLevelBlocks,
} from "./render";

async function preview(md: string): Promise<HTMLElement> {
  const { container } = render(createElement(MarkdownBody, { path: "/p/README.md", text: md }));
  // Code highlighting resolves asynchronously.
  await act(async () => {});
  return container;
}

describe("front matter", () => {
  const skill =
    "---\nname: review\ndescription: Reviews a diff: bugs first\ntools:\n  - Read\n  - Grep\nmeta:\n  owner: team\n---\n\n# Review\n\nBody\n";

  it("extracts every top-level field, keeping nested values as written", () => {
    expect(frontMatter(skill)).toEqual({
      fields: [
        ["name", "review"],
        ["description", "Reviews a diff: bugs first"],
        ["tools", "  - Read\n  - Grep"],
        ["meta", "  owner: team"],
      ],
      lines: 9,
    });
  });
});

afterEach(cleanup);

describe("markdown preview rendering", () => {
  it("tags top-level blocks with their source line", async () => {
    const root = await preview("# Title\n\nPara one\nstill one\n\n- a\n- b\n\n| a |\n| - |\n| 1 |\n\n```js\nx\n```\n");
    const lines = topLevelBlocks(root).map((e) => [sourceLineOf(e), e.tagName]);
    expect(lines).toEqual([
      [0, "H1"],
      [2, "P"],
      [5, "UL"],
      [8, "TABLE"],
      [12, "PRE"],
    ]);
    expect(root.querySelector("h1")?.id).toBe("user-content-title");
  });

  it("renders single newlines as <br> only when breaks is enabled, preserving hard and paragraph breaks", () => {
    const source = "First line\nSecond line\nThird line\n\nHard one  \nHard two\n\nNext paragraph";

    const standard = document.createElement("div");
    standard.innerHTML = renderMarkdown(source);
    const standardParagraphs = standard.querySelectorAll("p");
    expect(standardParagraphs).toHaveLength(3);
    expect(standardParagraphs[0]?.querySelectorAll("br")).toHaveLength(0);
    expect(standardParagraphs[1]?.querySelectorAll("br")).toHaveLength(1);
    expect(standardParagraphs[2]?.textContent).toBe("Next paragraph");

    const broken = document.createElement("div");
    broken.innerHTML = renderMarkdown(source, { breaks: true });
    const brokenParagraphs = broken.querySelectorAll("p");
    expect(brokenParagraphs).toHaveLength(3);
    expect(brokenParagraphs[0]?.querySelectorAll("br")).toHaveLength(2);
    expect(brokenParagraphs[1]?.querySelectorAll("br")).toHaveLength(1);
    expect(brokenParagraphs[2]?.textContent).toBe("Next paragraph");

    const stateful = createMarkdownRenderer({ breaks: true });
    expect(stateful(source)).toBe(broken.innerHTML);
  });

  it("records nested list item offsets relative to their top-level block", () => {
    const root = document.createElement("div");
    root.innerHTML = renderMarkdown("# Title\n\n- parent\n  continued\n  - nested\n  - next\n\n- last\n");
    expect([...root.querySelectorAll<HTMLElement>("li")].map((item) => item.dataset.markdownLineOffset)).toEqual([
      "0",
      "2",
      "3",
      "5",
    ]);
  });

  it("keeps embedded image destinations and code samples intact", () => {
    const url = "data:image/png;base64," + "abcd".repeat(100);
    const line = `![](${url})`;
    const render = createMarkdownRenderer();
    const root = document.createElement("div");
    root.innerHTML = render([line, "", "## Next", "", line].join("\n"));
    expect([...root.querySelectorAll("img")].map((img) => img.dataset.src)).toEqual([url, url]);
    expect(root.querySelector("h2")?.parentElement?.dataset.line).toBe("2");
    root.innerHTML = render([line, "", "```md", line, "```"].join("\n"));
    expect(root.querySelector("code")?.textContent?.trimEnd()).toBe(line);
    expect(root.querySelector("img")?.dataset.src).toBe(url);
  });

  it("sanitizes raw HTML and defers image loading", async () => {
    const root = await preview(
      '<script>alert(1)</script>\n\n![x](img/a.png) <a href="javascript:alert(1)">j</a> <img src="y.png" onerror="alert(2)"> <b style="color:red">b</b>\n',
    );
    expect(root.querySelector("script")).toBeNull();
    // Raw HTML loses handlers and its own `style` (the container's max-width style is the renderer's).
    expect(root.querySelector("[onerror]")).toBeNull();
    expect(root.querySelector("b")?.getAttribute("style")).toBeNull();
    const img = root.querySelector("img")!;
    expect(img.getAttribute("src")).toBeNull();
    expect(img.dataset.src).toBe("img/a.png");
    expect(root.querySelector("a")?.getAttribute("href") ?? "").toBe("");
    expect(root.querySelector("b")?.textContent).toBe("b");
  });

  it.each([
    "<style>body{outline:7px solid red}</style>",
    '<form action="https://example.com/x"><button>go</button></form>',
    '<div style="position:fixed">x</div>',
    '<link rel="stylesheet" href="https://example.com/x.css">',
    '<meta http-equiv="refresh" content="0;url=https://example.com">',
    '<base href="https://example.com/">',
    '<iframe src="https://example.com"></iframe>',
    '<button formaction="https://example.com/x">go</button>',
  ])("keeps document-scoped raw markup out of the preview: %s", async (raw) => {
    const root = await preview(`text\n\n${raw}\n`);
    // The prose container's own max-width is trusted renderer styling.
    const prose = root.querySelector(".prose")!;
    expect(prose.querySelector("style, form, link, meta, base, iframe, [style], [formaction]")).toBeNull();
    expect(prose.textContent).not.toContain("outline");
  });

  it("keeps the raw HTML READMEs rely on", async () => {
    const root = await preview(
      '<div align="center"><img src="a.png" width="20"></div>\n\n<details><summary>More</summary>x</details>\n\n- [x] done\n',
    );
    expect(root.querySelector("div[align='center'] img")?.getAttribute("width")).toBe("20");
    expect(root.querySelector("details summary")?.textContent).toBe("More");
    const checkbox = root.querySelector<HTMLInputElement>("input[type='checkbox']");
    expect(checkbox?.checked).toBe(true);
    expect(checkbox?.disabled).toBe(true);
  });

  it("keeps Markdown between HTML container tags inside the container (#1524)", async () => {
    const root = await preview("<details>\n<summary>Summary</summary>\n\nContent\n\n</details>\n\nAfter\n");
    const details = root.querySelector("details")!;
    expect(details.open).toBe(false);
    expect(details.querySelector(":scope > summary")?.textContent).toBe("Summary");
    expect(details.querySelector(":scope > p")?.textContent).toBe("Content");
    expect(topLevelBlocks(root).map((e) => [sourceLineOf(e), e.tagName])).toEqual([
      [0, "DETAILS"],
      [7, "P"],
    ]);
  });

  it.each([
    ["close right after the text", "<details>\n<summary>S</summary>\n\nContent\n</details>\n", "details > p"],
    ["kept open", "<details open>\n<summary>S</summary>\n\n- a\n- b\n\n</details>\n", "details[open] > ul > li"],
    ["a centred README header", '<div align="center">\n\n# Title\n\n</div>\n', "div[align='center'] > h1"],
    [
      "an aligned mermaid container",
      '<div align="left" style="width: 960px;">\n\n```mermaid\nflowchart LR\n  A --> B\n```\n\n</div>\n',
      "div[align='left']:not([style]) :is(.mermaid-diagram, [data-mermaid])",
    ],
    ["a section", "<section>\n\n```js\nx\n```\n\n</section>\n", "section pre code"],
    ["upper case", "<DETAILS>\n<SUMMARY>S</SUMMARY>\n\nContent\n\n</DETAILS>\n", "details > p"],
    ["list item", "- item\n  <details>\n  <summary>S</summary>\n\n  body\n\n  </details>\n", "li details"],
  ])("renders Markdown in an HTML container: %s", async (_, text, selector) => {
    const root = await preview(text);
    expect(root.querySelector(selector), root.innerHTML).not.toBeNull();
  });

  it("nests containers and ends each at its own closing tag", async () => {
    const root = await preview(
      "<details>\n<summary>A</summary>\n\n<details>\n<summary>B</summary>\n\ninner\n\n</details>\n\nouter\n\n</details>\n\nafter\n",
    );
    const [outer, inner] = [...root.querySelectorAll("details")];
    expect(inner!.parentElement).toBe(outer);
    expect(inner!.querySelector(":scope > p")?.textContent).toBe("inner");
    expect(outer!.querySelector(":scope > p")?.textContent).toBe("outer");
    expect(topLevelBlocks(root).map((e) => [sourceLineOf(e), e.tagName])).toEqual([
      [0, "DETAILS"],
      [14, "P"],
    ]);
  });

  it("does not interpret comments, code or quoted attributes as container tags", async () => {
    const root = await preview(
      '<!-- <details> -->\n\nOne\n\n```html\n<details>\n```\n\n`<div>` code\n\n<img src="a.png" alt="<div>">\n\nTwo',
    );
    expect(root.querySelector("details")).toBeNull();
    expect(root.querySelector("pre code")?.textContent).toBe("<details>");
    expect(root.querySelector("img")?.alt).toBe("<div>");
    expect([...root.querySelectorAll("p")].map((p) => p.textContent)).toContain("Two");
  });

  it("keeps an unclosed container open to the end and ignores stray closing tags", async () => {
    const root = await preview("Intro\n\n</div>\n\n<details>\n<summary>S</summary>\n\nOne\n\nTwo\n");
    expect([...root.querySelectorAll("details > p")].map((p) => p.textContent)).toEqual(["One", "Two"]);
    expect(topLevelBlocks(root).map((e) => [sourceLineOf(e), e.tagName])).toEqual([
      [0, "P"],
      [4, "DETAILS"],
    ]);
  });

  it("shows inline data images and blocks remote ones", async () => {
    const png = "data:image/png;base64,iVBORw0KGgo=";
    const root = await preview(`![a](${png}) ![b](https://example.com/b.png)`);
    const [inline, remote] = [...root.querySelectorAll("img")];
    expect(inline!.getAttribute("src")).toBe(png);
    expect(remote!.getAttribute("src")).toBeNull();
    expect(remote!.title).toBe("Remote images are not loaded");
  });

  it("highlights fenced code with dishui's renderer and leaves inline code alone", async () => {
    const root = await preview("Use `let`.\n\n```js\nlet a = 1;\n```\n");
    const code = root.querySelector("pre code")!;
    expect(code.textContent).toBe("let a = 1;");
    const keyword = code.querySelector(".token")!;
    expect(keyword.textContent).toBe("let");
    expect((keyword as HTMLElement).style.color).not.toBe("");
    expect(root.querySelector("p > code")?.textContent).toBe("let");
  });

  it("dedupes heading anchors", async () => {
    const root = await preview("## Same\n\n## Same\n");
    expect([...root.querySelectorAll("h2")].map((h) => h.id)).toEqual(["user-content-same", "user-content-same-1"]);
    expect(slugify("Hello, World! v2")).toBe("hello-world-v2");
    expect(anchorIds("Same")).toEqual(["user-content-Same", "user-content-same", "user-content-user-content-Same"]);
  });

  it("allows only safe URLs", () => {
    expect(previewUrl("javascript:alert(1)", "href")).toBe("");
    expect(previewUrl("data:image/png;base64,AA", "href")).toBe("");
    expect(previewUrl("data:image/png;base64,AA", "src")).toBe("data:image/png;base64,AA");
    expect(previewUrl("../a.md#x", "href")).toBe("../a.md#x");
    expect(previewUrl("file:///a.md", "href")).toBe("file:///a.md");
    expect(previewUrl("https://x.dev", "href")).toBe("https://x.dev");
  });

  it("reserves literal and generated heading anchors in document order", () => {
    const titles = ["Setup", "Setup-1", "Setup", "Setup-2", "Setup"];
    const text = titles.map((title) => "## " + title).join("\n\n");
    const slugs = ["setup", "setup-1", "setup-2", "setup-2-1", "setup-3"];
    const root = document.createElement("div");
    root.innerHTML = renderMarkdown(text);
    expect([...root.querySelectorAll("h2")].map((heading) => heading.id)).toEqual(
      slugs.map((slug) => "user-content-" + slug),
    );
    expect(slugs.map((slug) => headingLine(text, slug))).toEqual([0, 2, 4, 6, 8]);
  });

  it("finds the source line of a heading anchor, as a link from another file opens there", () => {
    const text = [
      "---",
      "title: x",
      "---",
      "# 成交对账",
      "",
      "```md",
      "## 5.2 状态机",
      "```",
      "",
      "## 5.2 状态机",
      "",
      "正文",
      "",
      "## 5.2 状态机",
      "",
      "### 4.1 Dubbo（`otcs-t0-server` client）",
    ].join("\n");
    expect(headingLine(text, "成交对账")).toBe(3);
    expect(headingLine(text, "52-状态机")).toBe(9);
    expect(headingLine(text, "52-状态机-1")).toBe(13);
    expect(headingLine(text, "user-content-52-状态机")).toBe(9);
    expect(headingLine(text, "41-dubbootcs-t0-server-client")).toBe(15);
    const link = resolveLink("/repo/a.md", "b.md#52-%E7%8A%B6%E6%80%81%E6%9C%BA");
    expect(link).toEqual({ kind: "file", path: "/repo/b.md", anchor: "52-状态机" });
    expect(headingLine(text, "missing")).toBeNull();
    expect(headingLine(text, "")).toBeNull();
  });

  it("resolves links against the file", () => {
    const file = "/repo/docs/guide.md";
    expect(resolveLink(file, "https://x.dev")).toEqual({ kind: "external", url: "https://x.dev" });
    expect(resolveLink(file, "#setup")).toEqual({ kind: "anchor", id: "setup" });
    expect(resolveLink(file, "../src/main.rs#L12")).toEqual({ kind: "file", path: "/repo/src/main.rs", line: 11 });
    expect(resolveLink(file, "other%20file.md#intro")).toEqual({
      kind: "file",
      path: "/repo/docs/other file.md",
      anchor: "intro",
    });
    expect(resolveLink(file, "javascript:alert(1)")).toBeNull();
    // Not percent-encoding (raw HTML, docutils): taken as written.
    expect(resolveLink(file, "50%off.png")).toEqual({ kind: "file", path: "/repo/docs/50%off.png" });
    expect(resolveLink(file, "#100%")).toEqual({ kind: "anchor", id: "100%" });
    expect(joinPath("C:/repo/docs", "../a.md")).toBe("C:/repo/a.md");
    expect(joinPath("C:/repo/docs", "D:/shared/a.md")).toBe("D:/shared/a.md");
    expect(joinPath("/repo", "../../a.md")).toBe("/a.md");
  });

  it.each(["/tmp/code%00.png", "other.md#%00"])("ignores control characters in local URLs: %s", (url) => {
    expect(resolveLink("/repo/README.md", url)).toBeNull();
  });

  // On Windows, opening `//server/share` signs in to that server with the user's credentials.
  it("resolves no link to a network share, however the file spells it", () => {
    const file = "C:/repo/docs/guide.md";
    for (const href of [
      "/\\evil/share/x.png",
      "/%5Cevil/share/x.png",
      "//evil/share/x.png",
      "/%2Fevil/share/x.png",
      "file:///%5Cevil/share/x.png",
      "file:////evil/share/x.png",
      "%5C%5Cevil%5Cshare%5Cx.png",
    ]) {
      expect(resolveLink(file, href), href).toBeNull();
    }
    expect(resolveLink("/guide.md", "../%5Cevil/share/x.png"), "file at the root").toBeNull();
    expect(resolveLink(file, "/docs/a.png")).toEqual({ kind: "file", path: "/docs/a.png" });
  });

  it("interpolates the preview offset between blocks", () => {
    const blocks = [
      { line: 0, top: 0 },
      { line: 10, top: 100 },
    ];
    expect(previewOffsetForLine(blocks, 5, 400)).toBe(50);
    expect(previewOffsetForLine(blocks, 10, 400)).toBe(100);
    expect(previewOffsetForLine(blocks, 10.5, 400)).toBe(250);
    expect(previewOffsetForLine([], 3, 400)).toBe(0);
  });
  it("follows source characters inside a wrapped block and crosses the gap below its rendered box", () => {
    const blocks = [
      { line: 0, endLine: 2, top: 10, bottom: 110 },
      { line: 4, endLine: 5, top: 130, bottom: 160 },
    ];
    const sourceOffsets = [0, 80, 100, 101, 102, 110];
    expect(previewOffsetForLine(blocks, 0.5, 400, sourceOffsets)).toBe(50);
    expect(previewOffsetForLine(blocks, 1, 400, sourceOffsets)).toBe(90);
    expect(previewOffsetForLine(blocks, 2, 400, sourceOffsets)).toBe(110);
    expect(previewOffsetForLine(blocks, 3, 400, sourceOffsets)).toBe(120);
    expect(previewOffsetForLine(blocks, 4, 400, sourceOffsets)).toBe(130);
  });
  it("finds the block at the top of a scrolled preview", () => {
    const blocks = [
      { line: 2, top: 0 },
      { line: 10, top: 100 },
      { line: 20, top: 300 },
    ];
    expect(previewLineAtOffset(blocks, 0)).toBe(2);
    expect(previewLineAtOffset(blocks, 99)).toBe(10);
    expect(previewLineAtOffset(blocks, 299)).toBe(20);
    expect(previewLineAtOffset(blocks, 250)).toBe(10);
    expect(previewLineAtOffset(blocks, 5000)).toBe(20);
    expect(previewLineAtOffset([], 50)).toBe(0);
  });

  it("reads only the offsets needed to locate the last block at the viewport top", () => {
    let reads = 0;
    const blocks = Array.from({ length: 1024 }, (_, line) => ({
      line,
      get top() {
        reads++;
        return Math.floor(line / 2) * 20;
      },
    }));
    expect(previewLineAtOffset(blocks, 999)).toBe(101);
    expect(reads).toBe(10);
  });
});
