import type { GraphFilters, GraphForces, GraphGroup, GraphPins } from "dishui/graph";
import { persistentState } from "@/platform/persistentState";

export interface GraphPreferences {
  filters: GraphFilters;
  groups: GraphGroup[];
  forces: GraphForces;
  pins: GraphPins;
  depth: number;
}


export function defaultGraphPreferences(): GraphPreferences {
  return {
    filters: { showUnresolved: true, showTags: false, showSources: false, showOrphans: true },
    groups: [],
    forces: {},
    pins: {},
    depth: 2,
  };
}

const record = (value: unknown): value is Record<string, unknown> =>
  typeof value === "object" && value !== null && !Array.isArray(value);
const finite = (value: unknown): value is number => typeof value === "number" && Number.isFinite(value);
const strings = (value: unknown): value is string[] =>
  Array.isArray(value) && value.every((item) => typeof item === "string");

function readFilters(value: unknown): GraphFilters {
  if (!record(value)) return {};
  const result: GraphFilters = {};
  if (typeof value.query === "string") result.query = value.query;
  if (typeof value.cluster === "string") result.cluster = value.cluster;
  if (strings(value.kinds)) result.kinds = value.kinds;
  if (strings(value.tags)) result.tags = value.tags;
  for (const key of ["showUnresolved", "showTags", "showSources", "showOrphans"] as const) {
    if (typeof value[key] === "boolean") result[key] = value[key];
  }
  for (const key of ["updatedAfter", "updatedBefore"] as const) {
    if (finite(value[key]) && Math.abs(value[key]) <= 8.64e15) result[key] = value[key];
  }
  return result;
}

export function readGraphPreferences(key: string): GraphPreferences {
  const defaults = defaultGraphPreferences();
  try {
    const value: unknown = JSON.parse(persistentState.getItem(key) ?? "null");
    if (!record(value)) return defaults;
    const groups: GraphGroup[] = [];
    if (Array.isArray(value.groups)) for (const group of value.groups) {
      if (!record(group) || typeof group.id !== "string" || typeof group.label !== "string"
        || typeof group.color !== "string" || !/^var\(--dishui-[a-z0-9-]+\)$/.test(group.color)) continue;
      if (!groups.some((existing) => existing.id === group.id)) {
        groups.push({ id: group.id, label: group.label, color: group.color, filters: readFilters(group.filters) });
      }
    }
    const pins: Record<string, { x: number; y: number }> = {};
    if (record(value.pins)) for (const [id, point] of Object.entries(value.pins)) {
      if (record(point) && finite(point.x) && finite(point.y)) {
        Object.defineProperty(pins, id, { value: { x: point.x, y: point.y }, enumerable: true });
      }
    }
    const forces: GraphForces = {};
    if (record(value.forces)) for (const [name, min, max] of [
      ["center", 0, 1], ["repel", 0, 1000], ["link", 0, 1], ["distance", 10, 300],
    ] as const) {
      const force = value.forces[name];
      if (finite(force)) forces[name] = Math.min(max, Math.max(min, force));
    }
    return {
      filters: { ...defaults.filters, ...readFilters(value.filters) },
      groups,
      forces,
      pins,
      depth: finite(value.depth) ? Math.min(5, Math.max(1, Math.round(value.depth))) : defaults.depth,
    };
  } catch {
    return defaults;
  }
}

export function dateMilliseconds(value: string): number | undefined {
  // DuckDB TIMESTAMPTZ text uses a space, microseconds and offsets such as +00.
  // Normalize these to RFC3339 milliseconds before parsing (including in Safari).
  const normalized = value
    .replace(/^(\d{4}-\d{2}-\d{2}) /, "$1T")
    .replace(/(\.\d{3})\d+(?=Z|[+-]\d{2}(?::?\d{2})?$)/, "$1")
    .replace(/([+-]\d{2})$/, "$1:00")
    .replace(/([+-]\d{2})(\d{2})$/, "$1:$2");
  const timestamp = Date.parse(normalized);
  return Number.isFinite(timestamp) ? timestamp : undefined;
}

