/**
 * DishUI × A2UI renderer integration for Envision Nova HTTP Server:
 * - Detects & renders inline A2UI fenced blocks (```a2ui, ```jsonl, ```json, or unlabeled)
 *   supporting A2UI v1.0, v0.9.1 / v0.9, AND automatic v0.8 -> v1.0 normalization.
 * - Renders interactive `interaction.request` / `approval.request` A2UI surfaces pinned
 *   above the composer (`A2uiInteractionCard`) and dispatches `RendererAction` back to Nova.
 */
import { useMemo, useState } from "react";
import { A2UISurface, BLADE_CATALOG_ID, Dispatcher, SurfaceStore, type RendererAction } from "dishui/a2ui";
import { Button } from "dishui/host";
import type { AgentTask } from "@/bindings";
import { useTx } from "@/platform/i18n";
import { T } from "@/ui";
import type { PermissionEntry } from "./permission";
import { respond } from "./store";
import styles from "./A2uiSurfaceCard.module.css";

/** Explicitly supported A2UI protocol versions and Nova SSE delivery modes. */
export const A2UI_SUPPORTED_VERSIONS = ["v1.0", "v0.9.1", "v0.9", "v0.8"] as const;
export const A2UI_SUPPORTED_MODES = ["approval.request", "interaction.request", "surface.stream"] as const;

const A2UI_ENVELOPE_KEYS = [
  "createSurface",
  "updateComponents",
  "updateDataModel",
  "deleteSurface",
  "surfaceUpdate",
  "beginRendering",
  "dataModelUpdate",
] as const;

function isA2uiEnvelopeObject(value: unknown): value is Record<string, unknown> {
  if (!value || typeof value !== "object" || Array.isArray(value)) return false;
  const obj = value as Record<string, unknown>;
  return A2UI_ENVELOPE_KEYS.some((k) => k in obj);
}

/**
 * Extracts raw A2UI JSONL when a markdown block is a fenced code block containing A2UI
 * envelopes (```a2ui, ```jsonl, ```json, or an unlabeled fence).
 */
export function extractA2uiFence(block: string): string | null {
  const trimmed = block.trim();
  const match = /^```([a-z0-9_-]*)[ \t]*\n([\s\S]*?)\n```$/i.exec(trimmed);
  if (!match?.[2]) return null;
  const lang = (match[1] ?? "").toLowerCase();
  const body = match[2].trim();
  if (!body) return null;
  if (lang === "a2ui") return body;
  if (lang !== "" && lang !== "jsonl" && lang !== "json" && lang !== "ndjson") return null;

  // Verify every non-empty line is a JSON object with an A2UI envelope key (or a single JSON array of them).
  const lines = body
    .split("\n")
    .map((l) => l.trim())
    .filter(Boolean);
  if (lines.length === 0) return null;

  let allLinesValid = true;
  for (const line of lines) {
    try {
      const parsed: unknown = JSON.parse(line);
      if (!isA2uiEnvelopeObject(parsed)) {
        allLinesValid = false;
        break;
      }
    } catch {
      allLinesValid = false;
      break;
    }
  }
  if (allLinesValid) return body;

  // Also support a pretty-printed single JSON object or array of A2UI envelopes.
  try {
    const parsed: unknown = JSON.parse(body);
    if (isA2uiEnvelopeObject(parsed)) return JSON.stringify(parsed);
    if (Array.isArray(parsed) && parsed.length > 0 && parsed.every(isA2uiEnvelopeObject)) {
      return parsed.map((item) => JSON.stringify(item)).join("\n");
    }
  } catch {
    /* not a single JSON payload */
  }
  return null;
}

/** Unwraps A2UI v0.8 value wrappers (`literalString`, `literalNumber`, `literalBoolean`, `explicitList`). */
function unwrapV08Value(val: unknown): unknown {
  if (Array.isArray(val)) return val.map(unwrapV08Value);
  if (!val || typeof val !== "object") return val;
  const obj = val as Record<string, unknown>;
  if (typeof obj.literalString === "string") return obj.literalString;
  if (typeof obj.literalNumber === "number") return obj.literalNumber;
  if (typeof obj.literalBoolean === "boolean") return obj.literalBoolean;
  if (Array.isArray(obj.literalArray)) return obj.literalArray.map(unwrapV08Value);
  if (Array.isArray(obj.explicitList)) return obj.explicitList;
  if (typeof obj.path === "string" && Object.keys(obj).length === 1) return { path: obj.path };
  const out: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(obj)) {
    out[k] = unwrapV08Value(v);
  }
  return out;
}

function normalizeV08Action(action: unknown): unknown {
  if (!action || typeof action !== "object" || Array.isArray(action)) return action;
  const obj = action as Record<string, unknown>;
  if ("event" in obj || "functionCall" in obj) return action;
  const name = typeof obj.name === "string" ? obj.name : "submit";
  const context: Record<string, unknown> = {};
  if (Array.isArray(obj.context)) {
    for (const item of obj.context) {
      if (item && typeof item === "object" && "key" in item) {
        const entry = item as Record<string, unknown>;
        if (typeof entry.key === "string") {
          context[entry.key] = unwrapV08Value(entry.value);
        }
      }
    }
  } else if (obj.context && typeof obj.context === "object") {
    for (const [k, v] of Object.entries(obj.context as Record<string, unknown>)) {
      context[k] = unwrapV08Value(v);
    }
  }
  return { event: { name, ...(Object.keys(context).length ? { context } : {}) } };
}

function normalizeV08Component(raw: unknown): Record<string, unknown> | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const entry = raw as Record<string, unknown>;
  const id = typeof entry.id === "string" ? entry.id : null;
  if (!id) return null;
  // Already v1.0 / v0.9 (`component` is a string)
  if (typeof entry.component === "string") return entry;
  if (!entry.component || typeof entry.component !== "object" || Array.isArray(entry.component)) return null;
  const compEntries = Object.entries(entry.component as Record<string, unknown>);
  const first = compEntries[0];
  if (!first) return null;
  const [rawType, rawProps] = first;
  const props =
    rawProps && typeof rawProps === "object" && !Array.isArray(rawProps)
      ? (unwrapV08Value(rawProps) as Record<string, unknown>)
      : {};

  let component = rawType;
  if (rawType === "Divider") component = "Separator";
  else if (rawType === "MultipleChoice" || rawType === "ChoicePicker" || rawType === "RadioGroup") {
    const maxSel = typeof props.maxAllowedSelections === "number" ? props.maxAllowedSelections : 1;
    component = maxSel > 1 ? "MultiSelect" : "Radio";
    if ("selections" in props && !("value" in props)) {
      props.value = props.selections;
      delete props.selections;
    }
    delete props.maxAllowedSelections;
    if (Array.isArray(props.options)) {
      props.options = props.options.map((opt) => {
        if (!opt || typeof opt !== "object") return opt;
        const o = opt as Record<string, unknown>;
        return {
          value: String(o.value ?? o.id ?? o.label ?? ""),
          label: String(o.label ?? o.name ?? o.value ?? ""),
        };
      });
    }
  }
  if ("action" in props) {
    props.action = normalizeV08Action(props.action);
  }
  return { id, component, ...props };
}

function decodeV08DataContents(contents: unknown): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  if (!Array.isArray(contents)) return out;
  for (const item of contents) {
    if (!item || typeof item !== "object") continue;
    const entry = item as Record<string, unknown>;
    if (typeof entry.key !== "string") continue;
    if ("valueString" in entry) out[entry.key] = entry.valueString;
    else if ("valueNumber" in entry) out[entry.key] = entry.valueNumber;
    else if ("valueBoolean" in entry) out[entry.key] = entry.valueBoolean;
    else if ("valueMap" in entry) out[entry.key] = decodeV08DataContents(entry.valueMap);
    else if ("value" in entry) out[entry.key] = entry.value;
  }
  return out;
}

/** Normalizes A2UI v0.8 envelopes into v1.0 while passing native v1.0 / v0.9.1 / v0.9 lines through cleanly. */
function normalizeA2uiStream(jsonl: string): string {
  const outLines: string[] = [];
  const createdSurfaces = new Set<string>();

  // Expand a JSON array string (`[{...}, {...}]`) into individual JSONL lines before processing.
  let rawLines: string[];
  const trimmedWhole = jsonl.trim();
  if (trimmedWhole.startsWith("[") && trimmedWhole.endsWith("]")) {
    try {
      const arr: unknown = JSON.parse(trimmedWhole);
      rawLines = Array.isArray(arr)
        ? arr.map((item) => (typeof item === "string" ? item : JSON.stringify(item)))
        : jsonl.split("\n");
    } catch {
      rawLines = jsonl.split("\n");
    }
  } else {
    rawLines = jsonl.split("\n");
  }

  const ensureCreated = (surfaceId: string) => {
    if (!createdSurfaces.has(surfaceId)) {
      createdSurfaces.add(surfaceId);
      outLines.push(
        JSON.stringify({
          version: "v1.0",
          createSurface: { surfaceId, catalogId: BLADE_CATALOG_ID },
        }),
      );
    }
  };

  for (const rawLine of rawLines) {
    const line = rawLine.trim();
    if (!line) continue;
    let parsed: unknown;
    try {
      parsed = JSON.parse(line);
    } catch {
      outLines.push(line);
      continue;
    }
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
      outLines.push(line);
      continue;
    }
    const obj = parsed as Record<string, unknown>;
    if ("createSurface" in obj && obj.createSurface && typeof obj.createSurface === "object") {
      const cs = obj.createSurface as Record<string, unknown>;
      const sid = typeof cs.surfaceId === "string" && cs.surfaceId ? cs.surfaceId : "default";
      createdSurfaces.add(sid);
      if (!cs.catalogId) {
        outLines.push(
          JSON.stringify({
            ...obj,
            version: typeof obj.version === "string" ? obj.version : "v1.0",
            createSurface: { ...cs, surfaceId: sid, catalogId: BLADE_CATALOG_ID },
          }),
        );
      } else {
        outLines.push(line);
      }
      continue;
    }
    if ("updateComponents" in obj && obj.updateComponents && typeof obj.updateComponents === "object") {
      const uc = obj.updateComponents as Record<string, unknown>;
      const sid = typeof uc.surfaceId === "string" && uc.surfaceId ? uc.surfaceId : "default";
      ensureCreated(sid);
      outLines.push(line);
      continue;
    }
    if ("updateDataModel" in obj && obj.updateDataModel && typeof obj.updateDataModel === "object") {
      const udm = obj.updateDataModel as Record<string, unknown>;
      const sid = typeof udm.surfaceId === "string" && udm.surfaceId ? udm.surfaceId : "default";
      ensureCreated(sid);
      outLines.push(line);
      continue;
    }
    if ("deleteSurface" in obj) {
      outLines.push(line);
      continue;
    }
    if ("surfaceUpdate" in obj && obj.surfaceUpdate && typeof obj.surfaceUpdate === "object") {
      const su = obj.surfaceUpdate as Record<string, unknown>;
      const surfaceId = typeof su.surfaceId === "string" && su.surfaceId ? su.surfaceId : "default";
      const components = Array.isArray(su.components)
        ? su.components.map(normalizeV08Component).filter((c): c is Record<string, unknown> => c !== null)
        : [];
      ensureCreated(surfaceId);
      if (components.length > 0) {
        outLines.push(
          JSON.stringify({
            version: "v1.0",
            updateComponents: { surfaceId, components },
          }),
        );
      }
      continue;
    }
    if ("dataModelUpdate" in obj && obj.dataModelUpdate && typeof obj.dataModelUpdate === "object") {
      const dmu = obj.dataModelUpdate as Record<string, unknown>;
      const surfaceId = typeof dmu.surfaceId === "string" && dmu.surfaceId ? dmu.surfaceId : "default";
      ensureCreated(surfaceId);
      const path = typeof dmu.path === "string" ? dmu.path : "/";
      const value = Array.isArray(dmu.contents) ? decodeV08DataContents(dmu.contents) : dmu.value;
      outLines.push(
        JSON.stringify({
          version: "v1.0",
          updateDataModel: { surfaceId, path, value },
        }),
      );
      continue;
    }
    if ("beginRendering" in obj && obj.beginRendering && typeof obj.beginRendering === "object") {
      const br = obj.beginRendering as Record<string, unknown>;
      const surfaceId = typeof br.surfaceId === "string" && br.surfaceId ? br.surfaceId : "default";
      ensureCreated(surfaceId);
      continue;
    }
    outLines.push(line);
  }
  return outLines.join("\n");
}

function buildSurfaces(jsonl: string): { surfaces: ReturnType<SurfaceStore["getSnapshot"]>; error: string | null } {
  const store = new SurfaceStore();
  const dispatcher = new Dispatcher(store);
  try {
    const normalized = normalizeA2uiStream(jsonl);
    const results = dispatcher.applyStream(normalized);
    const failed = results.find((r) => !r.ok);
    const surfaces = store.getSnapshot();
    if (surfaces.size === 0 && failed && !failed.ok) {
      return { surfaces, error: failed.error.message };
    }
    return { surfaces, error: null };
  } catch (e) {
    return { surfaces: store.getSnapshot(), error: e instanceof Error ? e.message : String(e) };
  }
}

/** Formats a user-triggered inline A2UI `RendererAction` as a clear reply message to send back to the agent. */
export function formatA2uiActionReply(action: RendererAction): string {
  if (action.userMessage && action.userMessage.trim()) return action.userMessage.trim();
  const ctx = action.context && Object.keys(action.context).length > 0 ? JSON.stringify(action.context) : "";
  return ctx ? `${action.name}: ${ctx}` : action.name;
}

export interface A2uiActionSubmission {
  name: string;
  label: string;
  entries: { key: string; value: string }[];
}

function humanizeActionName(name: string): string {
  return name
    .replace(/[_-]+/g, " ")
    .replace(/([a-z])([A-Z])/g, "$1 $2")
    .replace(/\b\w/g, (c) => c.toUpperCase())
    .trim();
}

function formatSubmissionValue(val: unknown): string {
  if (val == null) return "";
  if (typeof val === "string") return val;
  if (typeof val === "number" || typeof val === "boolean") return String(val);
  if (Array.isArray(val)) return val.map(formatSubmissionValue).filter(Boolean).join(", ");
  try {
    return JSON.stringify(val);
  } catch {
    return String(val);
  }
}

/**
 * Parses a user message produced by an inline A2UI action submission
 * (e.g. `submit_choice: {"selected":"4"}`) so it can be rendered as an A2UI surface card.
 */
export function parseA2uiActionSubmission(text: string): A2uiActionSubmission | null {
  const trimmed = text.trim();
  const match = /^([A-Za-z][A-Za-z0-9_.-]{1,63}):\s*(\{[\s\S]*\})$/.exec(trimmed);
  if (!match?.[1] || !match[2]) return null;
  try {
    const parsed: unknown = JSON.parse(match[2]);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return null;
    const entries = Object.entries(parsed as Record<string, unknown>).map(([key, val]) => ({
      key,
      value: formatSubmissionValue(val),
    }));
    if (entries.length === 0) return null;
    return {
      name: match[1],
      label: humanizeActionName(match[1]),
      entries,
    };
  } catch {
    return null;
  }
}

/** Builds a DishUI A2UI v1.0 surface JSONL representing a submitted A2UI action for user message bubbles. */
function buildSubmissionA2uiJsonl(submission: A2uiActionSubmission): string {
  const surfaceId = "a2ui-submission";
  const components: Record<string, unknown>[] = [];
  const childIds: string[] = ["header-row"];

  components.push({
    id: "header-row",
    component: "Row",
    children: ["action-badge"],
  });
  components.push({
    id: "action-badge",
    component: "Badge",
    text: submission.label,
    variant: "success",
  });

  submission.entries.forEach((entry, idx) => {
    const rowId = `row-${idx}`;
    const keyId = `key-${idx}`;
    const valId = `val-${idx}`;
    childIds.push(rowId);
    components.push({
      id: rowId,
      component: "Row",
      children: [keyId, valId],
    });
    components.push({
      id: keyId,
      component: "Text",
      text: `${humanizeActionName(entry.key)}:`,
      usageHint: "caption",
    });
    components.push({
      id: valId,
      component: "Text",
      text: entry.value,
      usageHint: "body",
    });
  });

  components.unshift({
    id: "root",
    component: "Column",
    children: childIds,
  });

  return [
    JSON.stringify({ version: "v1.0", createSurface: { surfaceId, catalogId: BLADE_CATALOG_ID } }),
    JSON.stringify({ version: "v1.0", updateComponents: { surfaceId, components } }),
  ].join("\n");
}

/** Renders a submitted A2UI choice/form action inside a user message bubble via `dishui/a2ui`. */
export function A2uiSubmissionView({ submission }: { submission: A2uiActionSubmission }) {
  const jsonl = useMemo(() => buildSubmissionA2uiJsonl(submission), [submission]);
  return <A2uiSurfaceView jsonl={jsonl} inline={false} />;
}

/** Resolves option values in `action.context` against option labels defined on the surface (e.g. "4" -> "4. 随便聊聊"). */
function enrichActionContextWithLabels(
  surface: ReturnType<SurfaceStore["getSnapshot"]> extends ReadonlyMap<string, infer S> ? S : never,
  action: RendererAction,
): RendererAction {
  if (!action.context || Object.keys(action.context).length === 0) return action;
  const labelByValue = new Map<string, string>();
  for (const comp of surface.components.getSnapshot().values()) {
    const rawOptions = (comp as unknown as Record<string, unknown>).options;
    if (!Array.isArray(rawOptions)) continue;
    for (const opt of rawOptions) {
      if (!opt || typeof opt !== "object") continue;
      const o = opt as Record<string, unknown>;
      const val = o.value != null ? String(o.value) : null;
      const lbl = typeof o.label === "string" && o.label.trim() ? o.label.trim() : null;
      if (val && lbl && lbl !== val) labelByValue.set(val, lbl);
    }
  }
  if (labelByValue.size === 0) return action;
  let changed = false;
  const nextContext: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(action.context)) {
    if (typeof v === "string" && labelByValue.has(v)) {
      nextContext[k] = labelByValue.get(v)!;
      changed = true;
    } else if (Array.isArray(v)) {
      const mapped = v.map((item) => (typeof item === "string" && labelByValue.has(item) ? labelByValue.get(item)! : item));
      if (mapped.some((m, i) => m !== v[i])) changed = true;
      nextContext[k] = mapped;
    } else {
      nextContext[k] = v;
    }
  }
  return changed ? { ...action, context: nextContext } : action;
}

export function A2uiSurfaceView({
  jsonl,
  onAction,
  inline = true,
}: {
  jsonl: string;
  onAction?: (action: RendererAction) => void;
  inline?: boolean;
}) {
  const { surfaces, error } = useMemo(() => buildSurfaces(jsonl), [jsonl]);
  const entries = useMemo(() => [...surfaces.entries()], [surfaces]);

  if (entries.length === 0) {
    return error ? <div className={styles.error}>{error}</div> : null;
  }

  return (
    <div className={inline ? styles.inlineSurface : styles.surfaceHost}>
      {entries.map(([surfaceId, surface]) => (
        <A2UISurface
          key={surfaceId}
          surface={surface}
          onAction={onAction ? (action) => onAction(enrichActionContextWithLabels(surface, action)) : undefined}
        />
      ))}
    </div>
  );
}

export function A2uiInteractionCard({
  task,
  entry,
  a2ui,
}: {
  task: Pick<AgentTask, "id">;
  entry: PermissionEntry;
  a2ui: string;
}) {
  const tx = useTx();
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const hasAlwaysAllow = entry.options.some((o) => o.id === "allow_always");

  const submitOption = async (option: string | null) => {
    if (submitting) return;
    setSubmitting(true);
    setError(null);
    try {
      await respond(task.id, entry.id, option);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      setSubmitting(false);
    }
  };

  const handleAction = (action: RendererAction) => {
    void submitOption(JSON.stringify({ __a2uiAction: action }));
  };

  return (
    <div className={styles.card} aria-label={entry.title || tx("Agent interaction")}>
      <div className={styles.header}>
        <span className={styles.title}>{entry.title}</span>
        <div className={styles.actions}>
          {hasAlwaysAllow && (
            <Button
              size="small"
              variant="secondary"
              disabled={submitting}
              onClick={() => void submitOption("allow_always")}
            >
              <T>Always Allow</T>
            </Button>
          )}
          <Button size="small" variant="secondary" disabled={submitting} onClick={() => void submitOption(null)}>
            <T>Cancel</T>
          </Button>
        </div>
      </div>
      <A2uiSurfaceView jsonl={a2ui} onAction={handleAction} inline={false} />
      {error && (
        <div className={styles.error} role="alert">
          {error}
        </div>
      )}
    </div>
  );
}
