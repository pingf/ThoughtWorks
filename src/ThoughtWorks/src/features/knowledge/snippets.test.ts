import { expect, it } from "vitest";
import { highlightedRanges, snippetSegments } from "./snippets";

it("highlights literal CJK and punctuation without interpreting regex syntax", () => {
  expect(snippetSegments("Use C++ with 知识库, not C.", "C++ 知识库").filter((part) => part.matched).map((part) => part.text)).toEqual(["C++", "知识库"]);
});

it("preserves source markup as text and all unmatched content", () => {
  const text = '<script>alert("source")</script>';
  const parts = snippetSegments(text, "source");
  expect(parts.map((part) => part.text).join("")).toBe(text);
  expect(parts.filter((part) => part.matched)).toEqual([{ text: "source", matched: true }]);
});

it("uses longest overlapping query term and keeps matching case", () => {
  expect(snippetSegments("DATABASE data", "data database")).toEqual([
    { text: "DATABASE", matched: true }, { text: " ", matched: false }, { text: "data", matched: true },
  ]);
});

it("uses backend character offsets without splitting supplementary Unicode characters", () => {
  expect(highlightedRanges("𠮷知识库 text", [[1, 4]])).toEqual([
    { text: "𠮷", matched: false }, { text: "知识库", matched: true }, { text: " text", matched: false },
  ]);
});
