import { describe, expect, it } from "vitest";
import { dataUrlToBytes, exportFileName, parseFlowText, serializeFlowDocument } from "./document";

describe("flow document helpers", () => {
  it("parses empty text into a valid empty FlowDocument", () => {
    const res = parseFlowText("   \n");
    expect(res.ok).toBe(true);
    if (!res.ok) return;
    expect(res.document.stack).toEqual(["root"]);
    expect(res.document.canvases.root).toEqual({ nodes: [], edges: [], lines: [] });
  });

  it("parses standard FlowDocument JSON and preserves title and canvases", () => {
    const raw = JSON.stringify({
      title: "Checkout Flow",
      canvases: {
        root: {
          nodes: [{ id: "n1", type: "shapeRect", position: { x: 10, y: 20 }, width: 120, height: 60, data: { label: "Start" } }],
          edges: [],
          lines: [],
        },
      },
      stack: ["root"],
    });
    const res = parseFlowText(raw);
    expect(res.ok).toBe(true);
    if (!res.ok) return;
    expect(res.document.title).toBe("Checkout Flow");
    expect(res.document.canvases.root?.nodes).toHaveLength(1);
    const serialized = serializeFlowDocument(res.document);
    expect(serialized.endsWith("\n")).toBe(true);
    expect(parseFlowText(serialized)).toEqual(res);
  });

  it("normalizes single-canvas shorthand JSON into a root canvas document", () => {
    const res = parseFlowText(JSON.stringify({ title: "Quick", nodes: [{ id: "a" }] }));
    expect(res.ok).toBe(true);
    if (!res.ok) return;
    expect(res.document.title).toBe("Quick");
    expect(res.document.stack).toEqual(["root"]);
    expect(res.document.canvases.root?.nodes).toHaveLength(1);
    expect(res.document.canvases.root?.edges).toEqual([]);
    expect(res.document.canvases.root?.lines).toEqual([]);
  });

  it("returns a non-destructive error for malformed JSON or invalid root", () => {
    expect(parseFlowText("{broken").ok).toBe(false);
    expect(parseFlowText("[]").ok).toBe(false);
    expect(parseFlowText('{"foo": 1}').ok).toBe(false);
  });

  it("derives clean export filenames for .flow and .flow.json", () => {
    expect(exportFileName("architecture.flow", "png")).toBe("architecture.png");
    expect(exportFileName("architecture.flow.json", "png")).toBe("architecture.png");
    expect(exportFileName("", "png")).toBe("diagram.png");
  });

  it("decodes base64 data URLs to Uint8Array", () => {
    const bytes = dataUrlToBytes("data:text/plain;base64,SGVsbG8=");
    expect(new TextDecoder().decode(bytes)).toBe("Hello");
  });
});
