import { useCallback, useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from "react";
import { Button, Select } from "dishui/host";
import { GraphControls, GraphView, type GraphFilters, type GraphNode, type GraphTimeline } from "dishui/graph";
import type { LocalGraph, ProjectInfo, RemoteSession, WikiGraphFilters } from "@/bindings";
import { call, commands } from "@/platform/ipc";
import { useTx } from "@/platform/i18n";
import { onPersistentStateChange, persistentState } from "@/platform/persistentState";
import { useProject } from "@/platform/project";
import { projectLocation, useRemote } from "@/platform/remote";
import {
  dateMilliseconds, defaultGraphPreferences, readGraphPreferences,
  type GraphPreferences,
} from "./KnowledgeGraphState";
import styles from "./KnowledgeGraph.module.css";

export interface KnowledgeGraphProps {
  space: string;
  root?: string | null;
  focus?: string | null;
  revision?: unknown;
  compact?: boolean;
  onOpen: (id: string) => void;
  onCreate?: () => void;
}

const EMPTY_GRAPH: LocalGraph = { nodes: [], edges: [], omitted: 0 };
const EMPTY_PATH: string[] = [];

/** A changed owner remounts the view so data, selections and pending work never cross hosts or spaces. */
export function KnowledgeGraph(props: KnowledgeGraphProps) {
  const project = useProject((state) => state.project);
  const opening = useProject((state) => state.opening);
  const session = useRemote((state) => state.session);
  const host = session ? JSON.stringify(session.target) : "local";
  const owner = projectLocation(project?.root) ?? `/knowledge/${encodeURIComponent(host)}`;
  const key = `thoughtworks.knowledge.graph.v1:${encodeURIComponent(host)}:${encodeURIComponent(props.space)}:${owner}`;
  const identity = JSON.stringify([key, props.root ?? null]);
  const context = useMemo(() => ({ project, session, opening }), [project, session, opening]);
  return <ScopedKnowledgeGraph key={identity} {...props} storageKey={key} context={context} />;
}

type HostContext = {
  project: ProjectInfo | null;
  session: RemoteSession | null;
  opening: boolean;
};

function ScopedKnowledgeGraph({ space, root = null, focus, revision, compact = false, onOpen, onCreate,
  storageKey, context,
}: KnowledgeGraphProps & { storageKey: string; context: HostContext }) {
  const tx = useTx();
  const controlId = useId();
  const [preferences, setPreferences] = useState(() => readGraphPreferences(storageKey));
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [local, setLocal] = useState(!!root);
  const [retry, setRetry] = useState(0);
  const [pathRetry, setPathRetry] = useState(0);
  const [timeline, setTimeline] = useState<GraphTimeline | undefined>();
  const activeRoot = local ? root ?? focus ?? null : null;
  const filters = preferences.filters;
  const backendFilterKey = JSON.stringify({
    query: filters.query?.trim() || undefined,
    kinds: filters.kinds?.length ? [...filters.kinds] : undefined,
    tags: filters.tags?.length ? [...filters.tags] : undefined,
    showTags: filters.showTags ?? false,
    showSources: filters.showSources ?? false,
    showOrphans: filters.showOrphans ?? true,
    updatedAfter: filters.updatedAfter === undefined ? undefined : new Date(filters.updatedAfter).toISOString(),
    updatedBefore: filters.updatedBefore === undefined ? undefined : new Date(filters.updatedBefore).toISOString(),
  } satisfies WikiGraphFilters);
  const backendFilters = useMemo<WikiGraphFilters>(() => JSON.parse(backendFilterKey), [backendFilterKey]);
  const dateError = filters.updatedAfter !== undefined && filters.updatedBefore !== undefined
    && filters.updatedAfter > filters.updatedBefore;
  // Only server query inputs enter this identity. Forces, pins, timeline and viewport stay local.
  const request = useMemo(() => ({ context, space, activeRoot, depth: preferences.depth, backendFilters,
    ghosts: filters.showUnresolved !== false, revision, retry,
  }), [context, space, activeRoot, preferences.depth, backendFilters, filters.showUnresolved, revision, retry]);
  const currentRequest = useRef(request);
  useLayoutEffect(() => { currentRequest.current = request; }, [request]);
  const [loaded, setLoaded] = useState<{ request: typeof request; graph: LocalGraph }>();
  const [failure, setFailure] = useState<{ request: typeof request; message: string }>();
  const [selected, setSelected] = useState<{ request: typeof request; ids: string[] }>();
  const [pathResult, setPathResult] = useState<{
    request: typeof request; pair: string; path?: string[]; error?: string;
  }>();

  const updatePreferences = useCallback((patch: Partial<GraphPreferences>) => {
    // Read the latest persisted record so another local/global graph cannot overwrite unrelated settings.
    if (context.project !== useProject.getState().project || context.session !== useRemote.getState().session) return;
    const next = { ...readGraphPreferences(storageKey), ...patch };
    persistentState.setItem(storageKey, JSON.stringify(next));
    setPreferences((previous) => {
      if (JSON.stringify(previous.filters) === JSON.stringify(next.filters)) next.filters = previous.filters;
      return next;
    });
  }, [storageKey, context]);

  useEffect(() => onPersistentStateChange((event) => {
    if (event.key === null || event.key === storageKey) {
      setPreferences((previous) => {
        const next = readGraphPreferences(storageKey);
        // Preserve filter identity when only layout preferences changed in another graph.
        if (JSON.stringify(previous.filters) === JSON.stringify(next.filters)) next.filters = previous.filters;
        return next;
      });
    }
  }), [storageKey]);

  useEffect(() => {
    if (context.opening || dateError) return;
    let active = true;
    const isCurrent = () => active && currentRequest.current === request
      && context.project === useProject.getState().project
      && context.session === useRemote.getState().session && !useProject.getState().opening;
    void call(commands.wikiGraph(space, { root: activeRoot, depth: preferences.depth, ghosts: request.ghosts, maxNodes: 5000, filters: backendFilters }))
      .then((graph) => { if (isCurrent()) { setLoaded({ request, graph }); setFailure(undefined); } })
      .catch((error: unknown) => {
        if (isCurrent()) setFailure({ request, message: error instanceof Error ? error.message : String(error) });
      });
    return () => { active = false; };
  }, [request, context, dateError, space, activeRoot, preferences.depth, backendFilters]);

  const graph = loaded?.request.context === context ? loaded.graph : EMPTY_GRAPH;
  const graphError = failure?.request === request ? failure.message : undefined;
  const loading = !dateError && !graphError && loaded?.request !== request;
  const stale = graph !== EMPTY_GRAPH && loaded?.request !== request;
  const nodes = useMemo<GraphNode[]>(() => graph.nodes.map((node) => ({
    id: node.id,
    label: node.title,
    kind: node.kind,
    tags: node.tags,
    space,
    path: node.slug,
    degree: node.degree,
    createdAt: dateMilliseconds(node.createdAt),
    updatedAt: dateMilliseconds(node.updatedAt),
    unresolved: node.kind === "ghost",
  })), [graph, space]);
  const nodeById = useMemo(() => new Map(nodes.map((node) => [node.id, node])), [nodes]);
  const selection = selected?.request === request ? selected.ids : EMPTY_PATH;
  const pair = JSON.stringify(selection);
  const currentPair = useRef(pair);
  useLayoutEffect(() => { currentPair.current = pair; }, [pair]);
  const resolvedPath = pathResult?.request === request && pathResult.pair === pair ? pathResult : undefined;
  const timelineRange = useMemo<readonly [number, number] | undefined>(() => {
    let min = Infinity, max = -Infinity;
    for (const node of nodes) if (node.createdAt !== undefined) {
      min = Math.min(min, node.createdAt);
      max = Math.max(max, node.createdAt);
    }
    return Number.isFinite(min) ? [min, max] : undefined;
  }, [nodes]);
  const activeTimeline = timeline && timelineRange ? {
    ...timeline,
    at: Math.min(timelineRange[1], Math.max(timelineRange[0], timeline.at)),
  } : undefined;

  useEffect(() => {
    if (selection.length !== 2 || loading || graphError || dateError || stale) return;
    let active = true;
    const [from, to] = selection;
    void call(commands.wikiPath(space, from!, to!)).then((path) => {
      if (active && currentRequest.current === request && currentPair.current === pair
        && context.project === useProject.getState().project && context.session === useRemote.getState().session
        && !useProject.getState().opening) setPathResult({ request, pair, path: path ?? [] });
    }).catch((error: unknown) => {
      if (active && currentRequest.current === request && currentPair.current === pair
        && context.project === useProject.getState().project && context.session === useRemote.getState().session
        && !useProject.getState().opening) {
        setPathResult({ request, pair, error: error instanceof Error ? error.message : String(error) });
      }
    });
    return () => { active = false; };
  }, [request, pair, selection, space, context, loading, stale, graphError, dateError, pathRetry]);

  function selectNodes(ids: string[]) {
    if (loading || stale || graphError || dateError) return;
    const pages = ids.filter((id) => {
      const node = nodeById.get(id);
      return node && !node.unresolved && node.kind !== "tag" && node.kind !== "source";
    }).slice(-2);
    setPathResult(undefined);
    setSelected({ request, ids: pages });
  }

  function openNode(node: GraphNode) {
    if (node.kind === "tag" || node.kind === "source") return;
    onOpen(node.id);
  }

  function changeFilters(patch: Partial<GraphFilters>) {
    updatePreferences({ filters: { ...filters, ...patch } });
    setTimeline(undefined);
  }


  const filtered = !!(filters.query?.trim() || filters.kinds?.length || filters.tags?.length
    || filters.updatedAfter !== undefined || filters.updatedBefore !== undefined
    || filters.showUnresolved === false || filters.showOrphans === false);
  const noResults = !loading && !graphError && !dateError && graph.nodes.length === 0;
  const kindOptions = [...new Set(nodes
    .filter((node) => !node.unresolved && node.kind !== "tag" && node.kind !== "source")
    .map((node) => node.kind ?? ""))].filter(Boolean).sort();
  const tagOptions = [...new Set(nodes.flatMap((node) => node.tags ?? []))].sort();

  return <section className={`${styles.root} ${compact ? styles.compact : ""}`} aria-label={local ? tx`Local graph` : tx`Knowledge graph`}>
    <div className={styles.toolbar}>
      <label>{tx`Graph scope`}
        <Select
          aria-label={tx`Graph scope`}
          value={local ? "local" : "global"}
          options={[
            { value: "global", label: tx`Whole space`, verbatim: true },
            { value: "local", label: tx`Around this page`, verbatim: true, disabled: !root && !focus },
          ]}
          onChange={(value) => { setLocal(value === "local"); setTimeline(undefined); }}
        />
      </label>
      {local && <label>{tx`Link depth`}
        <Select
          aria-label={tx`Link depth`}
          value={String(preferences.depth)}
          options={[1, 2, 3, 4, 5].map((depth) => ({ value: String(depth), label: String(depth), verbatim: true }))}
          onChange={(value) => updatePreferences({ depth: Number(value) })}
        />
      </label>}
      <Button size="small" variant="ghost" aria-expanded={settingsOpen} aria-controls={`${controlId}-settings`} onClick={() => setSettingsOpen(!settingsOpen)}>{tx`Graph settings`}</Button>
      <Button size="small" variant="ghost" disabled={loading || context.opening} onClick={() => setRetry((value) => value + 1)}>{tx`Refresh graph`}</Button>
    </div>
    <div className={styles.layout} data-settings-open={settingsOpen || undefined}>
      <div id={`${controlId}-settings`} className={styles.settings} hidden={!settingsOpen}>
        <GraphControls
          translate={tx} filters={filters} onFiltersChange={changeFilters}
          allowCustomFilters kinds={kindOptions} tags={tagOptions}
          groups={preferences.groups} onGroupsChange={(groups) => updatePreferences({ groups })}
          forces={preferences.forces} onForcesChange={(forces) => updatePreferences({ forces })}
          timeline={activeTimeline} timelineRange={timelineRange} onTimelineChange={setTimeline}
          onTimelineEnabledChange={(enabled) => setTimeline(enabled && timelineRange
            ? { at: timelineRange[1], playing: false } : undefined)}
        />
        <p className={styles.hint}>{tx`Rules are saved automatically. The first matching group sets the color.`}</p>
        <div className={styles.settingsActions}>
          <Button size="small" variant="ghost" onClick={() => { updatePreferences({ filters: defaultGraphPreferences().filters }); setTimeline(undefined); }}>{tx`Reset filters`}</Button>
          <Button size="small" variant="ghost" disabled={!Object.keys(preferences.pins).length} onClick={() => updatePreferences({ pins: {} })}>{tx`Unpin all nodes`}</Button>
        </div>
      </div>
      <div className={styles.content}>
        {dateError && <p role="alert" className={styles.hint}>{tx`The end date must be on or after the start date.`}</p>}
        <p className={styles.hint}>{tx`Select two pages in the node list to find their shortest path. Drag a node to pin it.`}</p>
        {selection.length > 0 && <div className={styles.path}>
          <p role={resolvedPath?.error ? "alert" : "status"}>
            {selection.length === 1 ? tx`Select one more page to find a path.`
              : !resolvedPath ? tx`Finding the shortest path…`
              : resolvedPath.error ? tx`Path lookup failed: ${resolvedPath.error}`
              : !resolvedPath.path?.length ? tx`No path connects these pages in this space.`
              : tx`Shortest path: ${resolvedPath.path.map((id) => nodeById.get(id)?.label ?? id).join(" → ")}`}
          </p>
          {resolvedPath?.path && resolvedPath.path.some((id) => !nodeById.has(id)) && <p>{tx`Some pages on this path are outside the current graph filters.`}</p>}
          {resolvedPath?.error && <Button size="small" onClick={() => { setPathResult(undefined); setPathRetry((value) => value + 1); }}>{tx`Retry path`}</Button>}
          <Button size="small" variant="ghost" onClick={() => setSelected(undefined)}>{tx`Clear selection`}</Button>
        </div>}
        {noResults && <div className={styles.empty} role="status">
          <p>{filtered ? tx`No pages match these filters. Reset the filters to explore the space.`
            : activeRoot ? tx`This page is not available in the current graph. Try the whole space.`
            : tx`This space has no pages yet. Create a page to start exploring.`}</p>
          {filtered ? <Button size="small" onClick={() => { updatePreferences({ filters: defaultGraphPreferences().filters }); setTimeline(undefined); }}>{tx`Reset filters`}</Button>
            : activeRoot ? <Button size="small" onClick={() => setLocal(false)}>{tx`Whole space`}</Button>
            : onCreate ? <Button size="small" variant="primary" onClick={onCreate}>{tx`Create page`}</Button>
            : <Button size="small" onClick={() => setRetry((value) => value + 1)}>{tx`Refresh graph`}</Button>}
        </div>}
        {!noResults && !dateError && <GraphView
          nodes={nodes} edges={graph.edges} groups={preferences.groups}
          focus={focus ?? activeRoot} selection={selection} highlightPath={resolvedPath?.path ?? EMPTY_PATH}
          showPathStatus={false} translate={tx}
          pinned={preferences.pins} onPinnedChange={(pins) => updatePreferences({ pins })}
          forces={preferences.forces} timeline={activeTimeline} onTimelineChange={setTimeline}
          onNodeOpen={openNode} onSelectionChange={selectNodes}
          loading={loading} stale={stale} error={graphError ? tx`Graph loading failed: ${graphError}` : undefined}
          omittedCount={graph.omitted} onRetry={() => setRetry((value) => value + 1)}
          height={compact ? 300 : 480} aria-label={local ? tx`Local graph` : tx`Knowledge graph`}
        />}
        {graph.omitted > 0 && <p className={styles.hint}>{tx`The graph is capped at 5,000 nodes. Filters are applied before this limit.`}</p>}
      </div>
    </div>
  </section>;
}

