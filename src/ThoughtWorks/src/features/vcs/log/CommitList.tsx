import type { Commit } from "@/bindings";
import { setContext } from "@/platform/context";
import { registerKeyClaim } from "@/platform/keymap";
import { tx } from "@/platform/i18n";
import { call, commands } from "@/platform/ipc";
import { useRowHeight } from "@/ui/density";
import { useGitLogChecks } from "@/workbench/contributions";
import { CommitLog, type CommitLogCommit, type CommitLogHandle } from "dishui";
import { Button, Icon, Popup, TOOLTIP_DELAY, showContextMenu } from "dishui/host";
import {
  memo,
  useCallback,
  useContext,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
  type KeyboardEvent,
  type MouseEvent as ReactMouseEvent,
} from "react";
import styles from "../GitLog.module.css";
import { useDiffSource } from "../diffSource";
import { reachableFrom } from "../graph";
import { IssueText } from "../issueLinks";
import { LogIdContext } from "../logContext";
import { loadLogDetails } from "../logDetails";
import { useLogOptions } from "../logOptions";
import { presentLogGraph } from "../logPresentation";
import { nextSpeedMatch } from "../logSearch";
import { changesDiffData, showChangesDiff, useLogChanges } from "../logChanges";
import {
  PAGE,
  extendCommitSelection,
  goToChild,
  goToParent,
  goToRef,
  isMine,
  loadMore,
  loadNewer,
  selectCommit,
  selectedCommits,
  toggleCommitSelection,
  useGitLog,
} from "../logStore";
import { formatTime } from "../model";
import { commitKey, commitRepo, graphCommit, type RepoCommit } from "../multiRoot";
import { currentRepo, currentRepoRoot, repoName, useVcs } from "../store";
import { useColumnHeaders } from "./ColumnHeaders";
import { CommitMessage, CommitSignature, RefLabels } from "./CommitMessage";
import { GraphCell } from "./GraphCell";
import { commitMenu } from "./commitMenu";
import { LANE, ROW, SUBJECT_COLUMN, columnSequence, type LogColumn, type RowEvents } from "./shared";

const remoteNameSets = new WeakMap<readonly string[], ReadonlySet<string>>();

/** A commit's own remote names (multi-root logs) as one set per array, else the shared one. */
function rowRemoteNames(own: readonly string[] | undefined, shared: ReadonlySet<string>): ReadonlySet<string> {
  if (!own) return shared;
  let set = remoteNameSets.get(own);
  if (!set) remoteNameSets.set(own, (set = new Set(own)));
  return set;
}

export function CommitList({ fileHistory = false }: { fileHistory?: boolean }) {
  const scope = useContext(LogIdContext);
  const shown = useGitLog((s) => s.shownLog);
  const active = !scope || scope === shown;
  const all = useGitLog((s) => s.commits);
  const selection = useGitLog((s) => s.selection);
  const fileHistoryTarget = useGitLog((s) => {
    const id = scope ?? s.shownLog;
    const tab = s.logTabs.find((t) => t.id === id);
    return tab?.kind === "history" ? tab.target : null;
  });
  const earlier = useMemo(() => {
    const seen = new Set<string | null | undefined>();
    return all.some((c) => {
      const repo = commitRepo(c);
      if (seen.has(repo)) return false;
      seen.add(repo);
      return (c.logPosition ?? 0) > 0;
    });
  }, [all]);
  const options = useLogOptions();
  const opts = useMemo(() => {
    if (!fileHistory || options.columnOrder.includes(SUBJECT_COLUMN.id)) return options;
    const extraColumns = options.columnOrder.filter((id) => id !== "author" && id !== "date");
    return { ...options, columnOrder: ["author", "date", SUBJECT_COLUMN.id, ...extraColumns] };
  }, [fileHistory, options]);
  const ChecksCell = useGitLogChecks((s) => s.cell);
  const bookmarks = useGitLog((s) => s.bookmarks);
  const fragments = useGitLog((s) => s.fragments);
  const { expanded: expandedFragments, collapsed: collapsedFragments, merges: expandedMerges } = fragments;
  const [hoverColor, setHoverColor] = useState<string | null>(null);
  const [boundaryTitles, setBoundaryTitles] = useState<ReadonlyMap<string, string>>(() => new Map());
  const boundaryRequests = useRef(new Set<string>());
  const [speedSearch, setSpeedSearch] = useState("");
  const speedGeneration = useRef(0);
  const speedTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  useEffect(() => () => clearTimeout(speedTimer.current), []);
  // React reports no blur for a focused list it removes.
  useEffect(
    () => () => {
      setContext("vcsLogRevisionFocus", false);
      setContext("vcsLogCommitsFocus", false);
    },
    [],
  );
  const columns = useMemo(() => {
    const builtins: LogColumn[] = [
      ...(opts.showAuthor ? [{ id: "author", title: "Author", width: 130, render: (c: Commit) => c.author }] : []),
      ...(opts.showDate
        ? [
            {
              id: "date",
              title: "Date",
              // Fits a 12-hour date and time ("11/05/2026 02:30 PM", "Yesterday 09:07 AM").
              width: 140,
              render: (c: Commit) => formatTime(opts.commitTimestamp ? (c.commitTimeMs ?? c.timeMs) : c.timeMs),
            },
          ]
        : []),
      ...(opts.showHash ? [{ id: "hash", title: "Hash", width: 72, render: (c: Commit) => c.shortId }] : []),
      ...(opts.showSignature
        ? [{ id: "signature", title: "Signature", width: 100, render: (c: Commit) => <CommitSignature commit={c} /> }]
        : []),
      ...(opts.showGitHubChecks && ChecksCell
        ? [
            {
              id: "github-checks",
              title: "GitHub Commit Checks",
              width: 44,
              render: (c: Commit) => {
                const root = commitRepo(c) ?? currentRepoRoot();
                return root && !(c as RepoCommit).readOnly ? <ChecksCell root={root} revision={c.id} /> : null;
              },
            },
          ]
        : []),
    ];
    const order = [...new Set([...opts.columnOrder, ...builtins.map((c) => c.id)])];
    return builtins.sort((a, b) => order.indexOf(a.id) - order.indexOf(b.id));
  }, [
    opts.showAuthor,
    opts.showDate,
    opts.showHash,
    opts.showSignature,
    opts.showGitHubChecks,
    opts.commitTimestamp,
    opts.columnOrder,
    ChecksCell,
  ]);
  const user = useGitLog((s) => s.user);
  const headCommit = useVcs((s) => s.branch?.headCommit ?? null);
  const branches = useVcs((s) => s.branches);
  const remoteNames = useMemo(() => new Set(branches.filter((b) => b.remote).map((b) => b.name)), [branches]);
  // Date, No Merges and First Parent are applied by the backend with parent rewriting,
  // so the graph stays connected under them.
  const heads = useVcs((s) => s.heads);
  const headKeys = useMemo(
    () =>
      new Set(
        all
          .filter(
            (c) => c.refs.includes("HEAD") || c.id === (commitRepo(c) ? heads[commitRepo(c)!]?.headCommit : headCommit),
          )
          .map(commitKey),
      ),
    [all, heads, headCommit],
  );
  // Only these options shape the graph: resizing a column or toggling the author must not lay it out again.
  const { collapseLinear, linearizeMerges, longEdges } = opts;
  const keep = useMemo(
    () =>
      collapseLinear || fragments.collapsed.size
        ? new Set([...headKeys, ...selection, ...Object.keys(bookmarks)])
        : null,
    [collapseLinear, fragments.collapsed, headKeys, selection, bookmarks],
  );
  const {
    commits,
    rows,
    linear,
    collapsed,
    graph: displayedGraph,
  } = useMemo(
    () => presentLogGraph(all, { collapseLinear, linearizeMerges, longEdges }, fragments, keep ?? new Set()),
    [all, collapseLinear, linearizeMerges, longEdges, fragments, keep],
  );
  const { edges: highlighted, nodes: highlightedNodes } = useMemo(() => {
    const empty = { edges: new Set<string>(), nodes: new Set<string>() };
    if (!hoverColor) return empty;
    const nodeId = hoverColor.startsWith("node:") ? hoverColor.slice(5) : null;
    const merge = nodeId ?? linear?.fragments.get(hoverColor);
    const fragment = merge ? linear?.nodes.get(merge) : null;
    const nodes = new Set(fragment);
    if (!fragment) {
      const source = nodeId
        ? displayedGraph.find((c) => c.id === nodeId)
        : displayedGraph.find((c) => c.parents.some((p) => `${c.id}\0${p}` === hoverColor));
      const target = source?.parents.find((p) => nodeId || `${source.id}\0${p}` === hoverColor);
      if (source) nodes.add(source.id);
      const byId = new Map(displayedGraph.map((c) => [c.id, c]));
      const children = new Map<string, number>();
      for (const c of displayedGraph) for (const p of c.parents) children.set(p, (children.get(p) ?? 0) + 1);
      for (let current = target; current && !nodes.has(current);) {
        nodes.add(current);
        const c = byId.get(current);
        if (!c || c.parents.length !== 1 || children.get(current) !== 1 || c.refs?.length || headKeys.has(current))
          break;
        current = c.parents[0];
      }
    }
    return {
      nodes,
      edges: new Set(
        displayedGraph.flatMap((c) =>
          nodes.has(c.id) ? c.parents.filter((p) => nodes.has(p)).map((p) => `${c.id}\0${p}`) : [],
        ),
      ),
    };
  }, [hoverColor, linear, displayedGraph, headKeys]);
  const filterBranches = useGitLog((s) => s.filters.branches);
  const currentBranch = useVcs((s) => s.branch?.head ?? null);
  // Nothing to tell apart when the log is filtered to the current branch.
  const onlyCurrent = filterBranches.length > 0 && filterBranches.every((b) => b === "HEAD" || b === currentBranch);
  const onBranch = useMemo(() => {
    if (!opts.highlightCurrentBranch || onlyCurrent) return null;
    const reach = all.some((c) => c.onCurrentBranch == null)
      ? reachableFrom(all.map(graphCommit), headKeys)
      : new Set<string>();
    for (const c of all) {
      if (c.onCurrentBranch === true) reach.add(commitKey(c));
      else if (c.onCurrentBranch === false) reach.delete(commitKey(c));
    }
    return reach;
  }, [all, headKeys, opts.highlightCurrentBranch, onlyCurrent]);
  const loading = useGitLog((s) => s.loading);
  const done = useGitLog((s) => s.done);
  const error = useGitLog((s) => s.error);
  const selected = useGitLog((s) => s.selected);
  const revealTick = useGitLog((s) => s.revealTick);
  const log = useRef<CommitLogHandle>(null);
  const listWrapRef = useRef<HTMLDivElement>(null);
  // Show Diff with focus in the list diffs the selected commit's changes (#7810): the changes
  // pane's file selection when it has one, else the commit's first file with every file in the
  // chain (F7). A file-history list keeps its own diff: its context routes Show Diff to the
  // target file's history (vcsLogRevisionFocus).
  const commitListDiff = useMemo(
    () => ({
      diff: () => {
        const changes = useLogChanges.getState();
        return changesDiffData(changes.selected.length ? changes.selected : changes.all, changes.all);
      },
      show: () => {
        const changes = useLogChanges.getState();
        void showChangesDiff(changes.selected.length ? changes.selected : changes.all, false, changes.all);
      },
    }),
    [],
  );
  useDiffSource(listWrapRef, fileHistoryTarget ? null : commitListDiff);
  // While a speed search is active, F3 moves between its matches instead of toggling a bookmark.
  const speedSearchRef = useRef(speedSearch);
  useEffect(() => {
    speedSearchRef.current = speedSearch;
  }, [speedSearch]);
  useEffect(
    () =>
      registerKeyClaim(
        (e, stroke) =>
          !!speedSearchRef.current &&
          (stroke === "F3" || stroke === "Shift+F3") &&
          !!listWrapRef.current?.contains(e.target as Node | null),
      ),
    [],
  );
  const row = useRowHeight(ROW);
  const multiRepo = useVcs((s) => s.roots.length > 1);
  const selectedIndex = selected ? commits.findIndex((c) => commitKey(c) === selected) : -1;
  const logCommits = useMemo(
    () => commits.map((c) => ({ ...c, key: commitKey(c), repo: commitRepo(c) ?? undefined })),
    [commits],
  );
  const byKey = useMemo(() => new Map(commits.map((c) => [commitKey(c), c])), [commits]);
  const getKey = useCallback((c: CommitLogCommit) => (c as CommitLogCommit & { key: string }).key, []);
  const original = (c: CommitLogCommit) => byKey.get(getKey(c))!;
  const renderColumnHeader = useColumnHeaders(columns, opts);
  const columnOrder = columnSequence(opts.columnOrder, columns);
  // Recycled rows can emit enter events without the pointer moving: hover pauses while scrolling.
  const hoverPaused = useRef(false);
  const hoverPointer = useRef<{ x: number; y: number } | null>(null);

  const visible = useRef(commits);
  useLayoutEffect(() => {
    visible.current = commits;
  }, [commits]);
  const pick = useCallback((id: string, e: ReactMouseEvent) => {
    if (e.button === 2) {
      if (!useGitLog.getState().selection.includes(id)) selectCommit(id);
    } else if (e.button !== 0) return;
    else if (e.shiftKey) extendCommitSelection(id, visible.current);
    else if (e.metaKey || e.ctrlKey) toggleCommitSelection(id);
    else selectCommit(id);
  }, []);
  // Keep graph handlers stable, but publish their closures only after commit so
  // events never observe an abandoned render's projection.
  const rowEvents = useRef<RowEvents | null>(null);
  const rowHandlers = useMemo<RowEvents>(
    () => ({
      onHover: (edge) => rowEvents.current?.onHover(edge),
      onFragment: (from, target, expand) => rowEvents.current?.onFragment(from, target, expand),
      onNavigate: (index, key) => rowEvents.current?.onNavigate(index, key),
    }),
    [],
  );
  // Called while a row renders its graph, so it changes with what it reads.
  const targetTitle = useCallback(
    (index: number, key?: string) => {
      const target = commits[index];
      return target
        ? `${target.shortId} ${target.summary} — ${target.author}`
        : (key && boundaryTitles.get(key)) ||
            `${tx("Commit is outside the loaded history")} · ${key?.split("\0").at(-1)?.slice(0, 8) ?? ""}`;
    },
    [commits, boundaryTitles],
  );

  const onKeyDown = (e: KeyboardEvent) => {
    if (!e.ctrlKey && !e.metaKey && !e.altKey && (e.key.length === 1 || e.key === "Backspace" || e.key === "Escape")) {
      const query = e.key === "Escape" ? "" : e.key === "Backspace" ? speedSearch.slice(0, -1) : speedSearch + e.key;
      setSpeedSearch(query);
      speedGeneration.current++;
      clearTimeout(speedTimer.current);
      speedTimer.current = setTimeout(() => setSpeedSearch(""), 1500);
      if (query) {
        const found = nextSpeedMatch(commits, query, opts, -1);
        if (found >= 0) {
          selectCommit(commitKey(commits[found]!), true);
          log.current?.scrollToKey(commitKey(commits[found]!), { align: "nearest" });
        } else if (query.length >= 2) {
          const generation = ++speedGeneration.current;
          const roots = [...new Set(all.map(commitRepo))];
          void Promise.all(
            roots.map(async (repo) => {
              const [hit] = await call(
                commands.vcsLog(repo ?? currentRepo(), {
                  skip: 0,
                  limit: 1,
                  summaryOnly: true,
                  speedSearch: query,
                  searchFields: [...(opts.showAuthor ? ["author"] : []), ...(opts.showHash ? ["hash"] : [])],
                  branch: null,
                  path: null,
                  author: null,
                  text: null,
                }),
              );
              return hit ? { ...hit, repo } : null;
            }),
          )
            .then((hits) => {
              const hit = hits.find(Boolean);
              if (hit && speedGeneration.current === generation) void goToRef(hit.id, commitRepo(hit));
            })
            .catch(() => undefined);
        }
      }
      e.preventDefault();
      return;
    }
    if (speedSearch && (e.key === "F3" || e.key === "Enter")) {
      e.preventDefault();
      const found = nextSpeedMatch(commits, speedSearch, opts, selectedIndex, e.shiftKey ? -1 : 1);
      if (found >= 0) selectCommit(commitKey(commits[found]!), true);
      return;
    }
    const lead = selectedIndex >= 0 ? commits[selectedIndex] : undefined;
    if (lead && (e.key === "ArrowLeft" || e.key === "ArrowRight") && !e.altKey && !e.metaKey && !e.ctrlKey) {
      e.preventDefault();
      if (e.key === "ArrowLeft") goToChild(lead);
      else void goToParent(lead);
      return;
    }
    let next: number;
    if (e.key === "ArrowDown") next = Math.min(commits.length - 1, selectedIndex + 1);
    else if (e.key === "ArrowUp") next = Math.max(0, selectedIndex - 1);
    else if (e.key === "Home") next = 0;
    else if (e.key === "End") next = commits.length - 1;
    else if (e.key === "PageDown") next = Math.min(commits.length - 1, selectedIndex + 20);
    else if (e.key === "PageUp") next = Math.max(0, selectedIndex - 20);
    else return;
    e.preventDefault();
    const c = commits[next];
    if (c) {
      if (e.shiftKey) extendCommitSelection(commitKey(c), commits);
      else selectCommit(commitKey(c));
      log.current?.scrollToKey(commitKey(commits[next]!), { align: "nearest" });
    }
  };

  const fragment = (from: string, target: string, expand: boolean) => {
    if (from === target && (expandedMerges.has("*") ? !expandedMerges.has(from) : expandedMerges.has(from))) {
      useGitLog.setState({
        fragments: {
          ...fragments,
          merges: expandedMerges.has("*")
            ? new Set([...expandedMerges, from])
            : new Set([...expandedMerges].filter((id) => id !== from)),
        },
      });
      return;
    }
    if (
      from === target &&
      linear &&
      all.find((c) => commitKey(c) === from)?.parents.length === 2 &&
      linear.graph.find((c) => c.id === from)?.parents.length === 1
    ) {
      useGitLog.setState({
        fragments: {
          ...fragments,
          merges: expandedMerges.has("*")
            ? new Set([...expandedMerges].filter((id) => id !== from))
            : new Set([...expandedMerges, from]),
        },
      });
      return;
    }
    if (from === target) {
      const shown = (linear?.graph ?? collapsed?.graph ?? all.map(graphCommit)).find((c) => c.id === from);
      target = shown?.parents[0] ?? target;
      expand = !!shown?.dashed?.[0];
    }
    const merge = linear?.fragments.get(`${from}\0${target}`);
    if (merge) {
      useGitLog.setState({
        fragments: {
          ...fragments,
          merges: expandedMerges.has("*")
            ? new Set([...expandedMerges].filter((id) => id !== merge))
            : new Set([...expandedMerges, merge]),
        },
      });
      return;
    }
    const graph = new Map(
      all.map((c) => {
        const g = graphCommit(c);
        return [g.id, g] as const;
      }),
    );
    const childCounts = new Map<string, number>();
    for (const c of graph.values())
      for (const parent of c.parents) childCounts.set(parent, (childCounts.get(parent) ?? 0) + 1);
    const hidden: string[] = [];
    for (const start of expand ? (graph.get(from)?.parents ?? []) : [target]) {
      const chain: string[] = [];
      let current: string | undefined = start;
      const seen = new Set<string>();
      while (current && !seen.has(current)) {
        seen.add(current);
        const node = graph.get(current);
        if (
          !node ||
          (expand && current === target) ||
          node.parents.length !== 1 ||
          childCounts.get(current) !== 1 ||
          node.refs.length ||
          headKeys.has(current)
        )
          break;
        chain.push(current);
        current = node.parents[0];
      }
      if (!expand || current === target) hidden.push(...chain);
    }
    if (expand) {
      useGitLog.setState({
        fragments: {
          ...fragments,
          expanded: new Set([...expandedFragments, ...hidden]),
          collapsed: new Set([...collapsedFragments].filter((id) => !hidden.includes(id))),
        },
      });
    } else {
      useGitLog.setState({
        fragments: {
          ...fragments,
          expanded: new Set([...expandedFragments].filter((id) => !hidden.includes(id))),
          collapsed: new Set([...collapsedFragments, ...hidden]),
        },
      });
    }
  };

  useLayoutEffect(() => {
    rowEvents.current = {
      onHover: (edge) => {
        if (edge === hoverColor || (edge && hoverPaused.current)) return;
        setHoverColor(edge);
        if (!edge) return;
        const source = displayedGraph.find((c) => c.parents.some((p) => `${c.id}\0${p}` === edge));
        const target = source?.parents.find((p) => `${source.id}\0${p}` === edge);
        if (!source || !target || commits.some((c) => commitKey(c) === target) || boundaryRequests.current.has(target))
          return;
        const original = all.find((c) => commitKey(c) === source.id);
        if (!original) return;
        boundaryRequests.current.add(target);
        const split = target.lastIndexOf("\0"),
          id = target.slice(split + 1);
        void loadLogDetails({ ...original, id })
          .then((details) =>
            setBoundaryTitles((current) =>
              new Map(current).set(target, `${id.slice(0, 8)} ${details.message.split("\n")[0]}`),
            ),
          )
          .catch(() => undefined);
      },
      onFragment: fragment,
      onNavigate: (index, key) => {
        const target = commits[index];
        if (target) selectCommit(commitKey(target), true);
        else if (key) {
          const split = key.lastIndexOf("\0");
          void goToRef(key.slice(split + 1), split >= 0 ? key.slice(0, split) : currentRepo());
        }
      },
    };
  });

  if (error && !commits.length) return <div className={styles.message}>{error}</div>;

  return (
    <div
      ref={listWrapRef}
      className={styles.listWrap}
      onFocusCapture={() => {
        setContext("vcsLogRevisionFocus", !!active && !!fileHistoryTarget);
        setContext("vcsLogCommitsFocus", !!active);
      }}
      onBlurCapture={(e) => {
        if (e.currentTarget.contains(e.relatedTarget as Node | null)) return;
        setContext("vcsLogRevisionFocus", false);
        setContext("vcsLogCommitsFocus", false);
      }}
      onScrollCapture={(e) => {
        if (e.target instanceof Element && e.target.closest("[data-popup]")) return;
        hoverPaused.current = true;
        if (!e.currentTarget.hasAttribute("data-hover-paused")) e.currentTarget.dataset.hoverPaused = "";
        if (hoverColor) setHoverColor(null);
      }}
      onPointerMoveCapture={(e) => {
        const previous = hoverPointer.current;
        hoverPointer.current = { x: e.clientX, y: e.clientY };
        if (!previous || previous.x !== e.clientX || previous.y !== e.clientY) {
          hoverPaused.current = false;
          delete e.currentTarget.dataset.hoverPaused;
        }
      }}
      onPointerLeave={(e) => {
        hoverPointer.current = { x: e.clientX, y: e.clientY };
      }}
    >
      {earlier && (
        <Button variant="secondary" size="small" disabled={loading} onClick={() => void loadNewer(scope ?? undefined)}>
          {tx("Load Newer Commits")}
        </Button>
      )}
      {speedSearch && (
        <div role="status" className={styles.speedSearch}>
          {speedSearch}
        </div>
      )}
      {error && (
        <div role="alert" className={styles.message}>
          {error}
        </div>
      )}
      <CommitLog
        ref={log}
        className={styles.commitLog}
        style={
          {
            "--commit-log-column-gap": "8px",
            "--commit-log-row-padding": "0 8px",
          } as CSSProperties
        }
        commits={logCommits}
        getKey={getKey}
        selectedIds={selection}
        primaryKey={selected}
        revealKey={selected ?? undefined}
        revealNonce={revealTick}
        preserveScrollAnchor
        onRowPointerDown={(c, event) => {
          event.preventDefault();
          pick(getKey(c), event);
        }}
        onListKeyDown={onKeyDown}
        onSelectionChange={(ids, primary) => useGitLog.setState({ selection: ids, selected: primary ?? null })}
        onCommitContextMenu={(c, _event, _ids, position) => {
          const key = getKey(c);
          if (!useGitLog.getState().selection.includes(key)) selectCommit(key);
          showContextMenu(position, commitMenu(original(c), selectedCommits(), fileHistoryTarget));
        }}
        onCopy={(e) => {
          if (window.getSelection()?.toString()) return;
          const selected = commits.filter((c) => selection.includes(commitKey(c)));
          if (!selected.length) return;
          e.preventDefault();
          e.clipboardData.setData(
            "text/plain",
            selected
              .map((c) =>
                [
                  c.summary,
                  c.refs.join(" "),
                  ...(opts.showRepository ? [commitRepo(c) ?? ""] : []),
                  ...columns.map((column) => (typeof column.render(c) === "string" ? column.render(c) : "")),
                ].join("\t"),
              )
              .join("\n"),
          );
          e.clipboardData.setData(
            "application/x-thoughtworks-vcs-commits",
            JSON.stringify({ version: 1, commits: selected.map((c) => ({ root: commitRepo(c), hash: c.id })) }),
          );
        }}
        headKeys={headKeys}
        highlightIds={onBranch ?? undefined}
        highlightMerges={opts.highlightMerges}
        currentUserFor={(c) => opts.highlightMine && isMine(original(c), user)}
        remoteNamesFor={(c) => rowRemoteNames((original(c) as RepoCommit).remoteNames, remoteNames)}
        compactRefs={opts.compactRefs}
        tagNames={opts.tagNames}
        refsPosition={opts.refsOnLeft ? "left" : "right"}
        renderRefs={(c) => (
          <RefLabels
            refs={c.refs}
            compact={opts.compactRefs}
            tagNames={opts.tagNames}
            remoteNames={rowRemoteNames((original(c) as RepoCommit).remoteNames, remoteNames)}
            left={opts.refsOnLeft}
          />
        )}
        renderSubject={(c) => <CommitSubject commit={original(c)} />}
        renderDecoration={(c) =>
          bookmarks[getKey(c)] ? (
            <span aria-label={tx("Bookmarked commit")}>
              <Icon name="bookmark" size={12} />
            </span>
          ) : null
        }
        columns={{ repository: opts.showRepository && multiRepo }}
        columnOrder={columnOrder}
        repoLabel={repoName}
        showHeader={opts.showColumnHeaders}
        columnLabels={{ repository: tx("Repository"), subject: renderColumnHeader(SUBJECT_COLUMN) }}
        metadataColumns={columns.map((column) => ({
          id: column.id,
          label: tx(column.title),
          width: opts.columnWidths[column.id] ?? column.width,
          render: (c) => column.render(original(c)),
          renderHeader: () => renderColumnHeader(column),
        }))}
        renderGraph={(c, { index, head }) =>
          rows[index] && (
            <GraphCell
              row={rows[index]!}
              head={head}
              activeColor={hoverColor}
              highlighted={highlighted}
              highlightedNodes={highlightedNodes}
              onHover={rowHandlers.onHover}
              onFragment={(target, expand, source) => rowHandlers.onFragment(source ?? getKey(c), target, expand)}
              onNode={() => rowHandlers.onFragment(getKey(c), getKey(c), false)}
              onNavigate={rowHandlers.onNavigate}
              targetTitle={targetTitle}
            />
          )
        }
        hasMore={!done}
        loading={loading}
        onLoadMore={active ? () => void loadMore(scope ?? undefined) : undefined}
        loadMoreThreshold={PAGE}
        emptyText={headCommit ? tx("No commits match the filters") : tx("No commits yet")}
        loadingText={tx("Loading…")}
        rowHeight={row}
        graphLaneWidth={LANE}
        overscan={20}
        aria-label={tx("Commits")}
      />
    </div>
  );
}

const CommitSubject = memo(function CommitSubject({ commit: c }: { commit: Commit }) {
  const subjectRef = useRef<HTMLSpanElement>(null);
  const [tooltip, setTooltip] = useState(false);
  const tooltipBody = useRef<HTMLDivElement>(null);
  const tooltipTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  useEffect(() => () => clearTimeout(tooltipTimer.current), []);
  useEffect(() => {
    if (!tooltip) return;
    // Scrolling the log moves the anchor away; scrolling a long message inside the card doesn't.
    const hide = (e: Event) => {
      const card = tooltipBody.current?.closest("[data-popup]");
      if (e.target instanceof Node && card?.contains(e.target)) return;
      setTooltip(false);
    };
    window.addEventListener("scroll", hide, true);
    return () => window.removeEventListener("scroll", hide, true);
  }, [tooltip]);
  const enterTooltip = () => {
    clearTimeout(tooltipTimer.current);
    if (tooltip || subjectRef.current?.closest("[data-hover-paused]")) return;
    tooltipTimer.current = setTimeout(() => {
      if (!subjectRef.current?.closest("[data-hover-paused]")) setTooltip(true);
    }, TOOLTIP_DELAY);
  };
  const leaveTooltip = () => {
    clearTimeout(tooltipTimer.current);
    tooltipTimer.current = setTimeout(() => setTooltip(false), 120);
  };
  return (
    <>
      <span
        ref={subjectRef}
        className={styles.subject}
        onPointerEnter={enterTooltip}
        onPointerMove={enterTooltip}
        onPointerLeave={leaveTooltip}
        onPointerDown={() => {
          clearTimeout(tooltipTimer.current);
          setTooltip(false);
        }}
      >
        <IssueText text={c.summary} />
      </span>
      <Popup
        open={tooltip}
        anchor={subjectRef}
        role="tooltip"
        autoFocus={false}
        restoreFocus={false}
        onClose={() => setTooltip(false)}
        className={styles.commitTooltip}
      >
        <div ref={tooltipBody} onPointerEnter={() => clearTimeout(tooltipTimer.current)} onPointerLeave={leaveTooltip}>
          <CommitMessage commit={c} />
        </div>
      </Popup>
    </>
  );
});
