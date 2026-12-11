import { describe, expect, it } from "vitest";
import {
  computeNoteStats,
  createEmptyNote,
  exportFileName,
  exportNoteAsHtml,
  exportNoteAsMarkdown,
  parseNoteText,
  serializeNoteDocument,
} from "./document";

describe("note document helpers", () => {
  it("creates an empty note using the file stem as title", () => {
    const doc = createEmptyNote("meeting-notes.note");
    expect(doc.title).toBe("meeting-notes");
    expect(doc.version).toBe(1);
    expect(doc.content).toBe("<p></p>");
    expect(doc.comments).toEqual([]);
  });

  it("round-trips structured JSON notes including AI settings", () => {
    const original = {
      version: 1 as const,
      title: "Architecture",
      content: "<h2>Overview</h2><p>Hello <strong>world</strong></p>",
      comments: [],
      ai: {
        enabled: true,
        providerId: "thought-agent",
        model: "gpt-5",
        systemPrompt: "Be concise.",
      },
    };
    const text = serializeNoteDocument(original);
    const parsed = parseNoteText(text, "arch.note");
    expect(parsed.ok).toBe(true);
    if (parsed.ok) {
      expect(parsed.document).toEqual(original);
    }
  });

  it("opens empty and plain-text .note files gracefully", () => {
    const empty = parseNoteText("   ", "scratch.note");
    expect(empty.ok).toBe(true);
    if (empty.ok) expect(empty.document.title).toBe("scratch");

    const plain = parseNoteText("First line\nSecond line\n\nNext paragraph", "ideas.note");
    expect(plain.ok).toBe(true);
    if (plain.ok) {
      expect(plain.document.content).toBe("<p>First line<br>Second line</p><p>Next paragraph</p>");
    }
  });

  it("reports parse errors for malformed JSON objects", () => {
    const broken = parseNoteText("{ not valid json", "broken.note");
    expect(broken.ok).toBe(false);
  });

  it("computes word and CJK character counts", () => {
    const stats = computeNoteStats("<p>Hello world 你好世界</p>");
    expect(stats.words).toBe(6);
    expect(stats.chars).toBe(14);
    expect(stats.minutes).toBe(1);
  });

  it("exports Markdown and HTML cleanly", () => {
    const doc = {
      version: 1 as const,
      title: "Release Plan",
      content: "<h2>Steps</h2><p>Ship <strong>v1</strong></p>",
      comments: [],
    };
    const md = exportNoteAsMarkdown(doc);
    expect(md).toContain("# Release Plan");
    expect(md).toContain("## Steps");
    expect(md).toContain("Ship **v1**");

    const html = exportNoteAsHtml(doc);
    expect(html).toContain("<title>Release Plan</title>");
    expect(html).toContain("<article><h2>Steps</h2><p>Ship <strong>v1</strong></p></article>");
    expect(exportFileName("release.note", "md")).toBe("release.md");
  });
});
