import { describe, expect, it } from "vitest";
import { countOutputLines, pathInTitle, resolveEditDiffs, sliceOutputPreview } from "./toolEntries";

const span = (title: string, path: string) => {
  const at = pathInTitle(title, path);
  return at && title.slice(at.from, at.to);
};

describe("pathInTitle", () => {
  it("finds the word of the title that names the file", () => {
    expect(span("Read src/index.ts", "/repo/src/index.ts")).toBe("src/index.ts");
    expect(span("Read pom.xml", "/repo/pom.xml")).toBe("pom.xml");
    expect(span("Read src\\index.ts", "C:/repo/src/index.ts")).toBe("src\\index.ts");
    // A line suffix stays part of the link text.
    expect(span("Read src/a.ts (1 - 40)", "/repo/src/a.ts")).toBe("src/a.ts");
    expect(span("Read src/a.ts:12", "/repo/src/a.ts")).toBe("src/a.ts:12");
  });
  it("is null when the title doesn't name the file", () => {
    expect(pathInTitle("Search for foo", "/repo/src/a.ts")).toBeNull();
    expect(pathInTitle("Read", "/")).toBeNull();
  });
});

describe("sliceOutputPreview", () => {
  it("keeps short outputs intact", () => {
    const short = "line 1\nline 2\nline 3";
    expect(sliceOutputPreview(short)).toEqual({
      truncated: false,
      preview: short,
      totalLines: 3,
      hiddenLines: 0,
    });
  });

  it("truncates outputs exceeding 80 lines and reports remaining line count", () => {
    const lines = Array.from({ length: 200 }, (_, i) => `line ${i + 1}`);
    const out = sliceOutputPreview(lines.join("\n"));
    expect(out.truncated).toBe(true);
    expect(out.totalLines).toBe(200);
    expect(out.hiddenLines).toBe(120);
    expect(out.preview.split("\n")).toHaveLength(80);
  });

  it("truncates single huge lines exceeding the char budget", () => {
    const huge = "x".repeat(12_000);
    const out = sliceOutputPreview(huge);
    expect(out.truncated).toBe(true);
    expect(out.preview.length).toBe(8_000);
    expect(out.totalLines).toBe(1);
    expect(out.hiddenLines).toBe(0);
  });

  it("keeps the latest 80 lines in tail mode for live streaming command output", () => {
    const lines = Array.from({ length: 200 }, (_, i) => `line ${i + 1}`);
    const out = sliceOutputPreview(lines.join("\n"), "tail");
    expect(out.truncated).toBe(true);
    expect(out.totalLines).toBe(200);
    expect(out.hiddenLines).toBe(120);
    const previewLines = out.preview.split("\n");
    expect(previewLines).toHaveLength(80);
    expect(previewLines[0]).toBe("line 121");
    expect(previewLines[79]).toBe("line 200");
  });
});

describe("resolveEditDiffs & countOutputLines", () => {
  it("preserves structured diffs when present", () => {
    const diffs = [{ path: "/repo/a.ts", added: 4, removed: 2 }];
    expect(resolveEditDiffs({ kind: "edit", diffs, locations: [], output: null })).toBe(diffs);
  });

  it("synthesizes edit card diffs from locations and output stats when structured diffs are absent", () => {
    expect(
      resolveEditDiffs({
        kind: "edit",
        diffs: [],
        locations: ["/repo/src/a.ts"],
        output: "Applied 4 edits (4 replacements) in /repo/src/a.ts (+69/-3 lines).",
      }),
    ).toEqual([{ path: "/repo/src/a.ts", added: 69, removed: 3 }]);
  });

  it("falls back to extracting file path from edit output when locations are empty", () => {
    expect(
      resolveEditDiffs({
        kind: "edit",
        diffs: [],
        locations: [],
        output: "Made 1 replacement in /repo/src/Markdown.tsx starting at line 407 (+6/-5 lines).",
      }),
    ).toEqual([{ path: "/repo/src/Markdown.tsx", added: 6, removed: 5 }]);
  });

  it("ignores non-edit tools without structured diffs", () => {
    expect(resolveEditDiffs({ kind: "read", diffs: [], locations: ["/repo/a.ts"], output: "a\nb\nc" })).toEqual([]);
    expect(countOutputLines("a\nb\nc")).toBe(3);
  });
});
