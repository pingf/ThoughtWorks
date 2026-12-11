import {
  archifyToFlowDocument,
  createEmptyDocument,
  isArchifySpec,
  ROOT_CANVAS_ID,
  type FlowCanvasData,
  type FlowDocument,
} from "dishui/flow";

export type ParseFlowResult =
  | { ok: true; document: FlowDocument }
  | { ok: false; error: string };

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function normalizeCanvas(raw: unknown): FlowCanvasData {
  if (!isRecord(raw)) return { nodes: [], edges: [], lines: [] };
  return {
    nodes: Array.isArray(raw.nodes) ? raw.nodes : [],
    edges: Array.isArray(raw.edges) ? raw.edges : [],
    lines: Array.isArray(raw.lines) ? raw.lines : [],
  };
}

/**
 * Parses `.flow` / `.flow.json` text into a valid DishUI `FlowDocument`.
 * Supports:
 * - Empty files (returns a fresh empty document)
 * - Standard multi-canvas `FlowDocument` JSON (`{ canvases, stack, title? }`)
 * - Single-canvas shorthand JSON (`{ nodes, edges, lines?, title? }`)
 * - DishUI Archify specs (auto-converted via `archifyToFlowDocument`)
 */
export function parseFlowText(text: string): ParseFlowResult {
  const trimmed = text.trim();
  if (!trimmed) {
    return { ok: true, document: createEmptyDocument() };
  }

  let parsed: unknown;
  try {
    parsed = JSON.parse(trimmed);
  } catch (err) {
    return {
      ok: false,
      error: err instanceof Error ? err.message : "Invalid JSON",
    };
  }

  if (!isRecord(parsed)) {
    return { ok: false, error: "Flow file root must be a JSON object." };
  }

  // Standard multi-canvas FlowDocument
  if (isRecord(parsed.canvases)) {
    const canvases: Record<string, FlowCanvasData> = {};
    for (const [id, rawCanvas] of Object.entries(parsed.canvases)) {
      canvases[id] = normalizeCanvas(rawCanvas);
    }
    const keys = Object.keys(canvases);
    if (keys.length === 0) {
      canvases[ROOT_CANVAS_ID] = { nodes: [], edges: [], lines: [] };
    }
    const fallbackRoot = canvases[ROOT_CANVAS_ID] ? ROOT_CANVAS_ID : Object.keys(canvases)[0]!;
    const rawStack = Array.isArray(parsed.stack)
      ? parsed.stack.filter((id): id is string => typeof id === "string" && id in canvases)
      : [];
    const stack = rawStack.length > 0 ? rawStack : [fallbackRoot];
    const doc: FlowDocument = {
      canvases,
      stack,
      ...(typeof parsed.title === "string" ? { title: parsed.title } : {}),
    };
    return { ok: true, document: doc };
  }

  // Single-canvas shorthand: { nodes: [...], edges?: [...], lines?: [...] }
  if (Array.isArray(parsed.nodes)) {
    const doc: FlowDocument = {
      canvases: {
        [ROOT_CANVAS_ID]: normalizeCanvas(parsed),
      },
      stack: [ROOT_CANVAS_ID],
      ...(typeof parsed.title === "string" ? { title: parsed.title } : {}),
    };
    return { ok: true, document: doc };
  }

  // Archify spec shorthand
  if (isArchifySpec(parsed)) {
    return { ok: true, document: archifyToFlowDocument(parsed) };
  }

  return {
    ok: false,
    error: 'Unrecognized .flow JSON: expected a "canvases" object or a "nodes" array.',
  };
}

/** Canonical JSON formatting written back to `.flow` files. */
export function serializeFlowDocument(doc: FlowDocument): string {
  return `${JSON.stringify(doc, null, 2)}\n`;
}

/** Computes a clean export filename (e.g. `arch.flow.json` -> `arch.png`). */
export function exportFileName(fileName: string, ext: string): string {
  const base = fileName
    .replace(/\.flow\.json$/i, "")
    .replace(/\.flow$/i, "")
    .replace(/\.[^.]+$/, "");
  const safeBase = base.trim() || "diagram";
  return `${safeBase}.${ext.replace(/^\./, "")}`;
}

/** Converts a base64 `data:` URL (such as `exportPNG()`) into raw bytes for `thoughtworks.saveFile`. */
export function dataUrlToBytes(dataUrl: string): Uint8Array {
  const comma = dataUrl.indexOf(",");
  if (comma === -1) {
    throw new Error("Invalid data URL");
  }
  const binary = atob(dataUrl.slice(comma + 1));
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) {
    bytes[i] = binary.charCodeAt(i);
  }
  return bytes;
}
