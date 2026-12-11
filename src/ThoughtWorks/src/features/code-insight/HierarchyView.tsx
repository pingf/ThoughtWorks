import { persistentState } from "@/platform/persistentState";
/** "hierarchy" tool window: call hierarchy (⌃⌥H) and type hierarchy (⌃H). */
import { useCallback, useEffect, useMemo, useRef } from "react";
import { create } from "zustand";
import { useShallow } from "zustand/react/shallow";
import clsx from "clsx";
import { basename, relativePath, useProject } from "@/platform/project";
import { useOccurrenceNavigator } from "@/workbench/contributions";
import { revealAndFlash, type NavTarget } from "@/editor/navigation/navFlash";
import {
  EmptyState,
  Icon,
  IconButton,
  SymbolBadge,
  Tabs,
  Tree,
  showContextMenu,
  type TreeHandle,
  type TreeRowState,
} from "dishui/host";
import { badgeKind, T } from "@/ui";
import {
  closeHierarchyTab,
  pinHierarchyTab,
  ROOT_ID,
  selectHierarchyTab,
  directionLabel,
  hierarchyTitle,
  hierarchyTarget,
  loadChildren,
  prefetchLevel,
  refreshHierarchy,
  noneFoundLabel,
  setDirection,
  useHierarchy,
  type HierarchyNode,
} from "./hierarchy";
import styles from "./HierarchyView.module.css";
import { tx } from "@/platform/i18n";
import { useIconRowHeight } from "@/ui/iconAppearance";

/** `note`: the status line of a level that has nothing to show (why it failed, or that it is empty). */
type Node =
  | { kind: "root"; id: string }
  | { kind: "item"; id: string; node: HierarchyNode }
  | { kind: "note"; id: string; text: string; tone: "error" | "info" };

// v2: Autoscroll to Source became the default; v1 only ever stored the old default (off).
const OPTIONS_KEY = "thoughtworks.hierarchy.view.v2";

/** Autoscroll to Source: selecting a node shows (and highlights) it in the editor. Persisted. */
export const useHierarchyOptions = create<{ autoscroll: boolean }>(() => {
  try {
    return { autoscroll: true, ...JSON.parse(persistentState?.getItem(OPTIONS_KEY) ?? "{}") };
  } catch {
    return { autoscroll: true };
  }
});

useHierarchyOptions.subscribe((s) => {
  try {
    persistentState?.setItem(OPTIONS_KEY, JSON.stringify(s));
  } catch {
    /* storage unavailable */
  }
});

/** Tool window header: the `Callers of foo` content tabs. */
export function HierarchyTabs() {
  const { tabs: rawTabs, active, mode, direction, root } = useHierarchy(
    useShallow((s) => ({
      tabs: s.tabs,
      active: s.active,
      mode: s.mode,
      direction: s.direction,
      root: s.root,
    })),
  );
  const tabs = rawTabs.flatMap((tab) => {
    const h = tab.saved ?? { mode, direction, root };
    return h.root ? [{ tab, label: hierarchyTitle(h.mode, h.direction, h.root.name) }] : [];
  });
  if (!tabs.length || active === null) return null;
  return (
    <Tabs
      variant="compact"
      className={styles.tabs}
      aria-label="Hierarchies"
      items={tabs.map(({ tab, label }) => ({ id: String(tab.id), label, closable: true, pinned: tab.pinned }))}
      activeId={String(active)}
      onSelect={(id) => selectHierarchyTab(Number(id))}
      onClose={(id) => closeHierarchyTab(Number(id))}
      onTogglePin={(id) => {
        const tab = tabs.find((t) => t.tab.id === Number(id))?.tab;
        if (tab) pinHierarchyTab(tab.id, !tab.pinned);
      }}
      onContextMenu={(id, e) => {
        const tab = tabs.find((t) => t.tab.id === Number(id))?.tab;
        if (!tab) return;
        // IDEA's content tab menu.
        showContextMenu(e, [
          { id: "close", label: "Close Tab", run: () => closeHierarchyTab(tab.id) },
          { id: "closeAll", label: "Close All Tabs", run: () => tabs.forEach((t) => closeHierarchyTab(t.tab.id)) },
          {
            id: "closeOthers",
            label: "Close Other Tabs",
            disabled: tabs.length < 2,
            run: () => tabs.forEach((t) => t.tab.id !== tab.id && closeHierarchyTab(t.tab.id)),
          },
          { kind: "separator" },
          { id: "pin", label: tab.pinned ? "Unpin Tab" : "Pin Tab", run: () => pinHierarchyTab(tab.id, !tab.pinned) },
        ]);
      }}
    />
  );
}

function HierarchyToolbar() {
  const mode = useHierarchy((s) => s.mode);
  const direction = useHierarchy((s) => s.direction);
  const autoscroll = useHierarchyOptions((s) => s.autoscroll);
  return (
    <div className={styles.toolbar} role="toolbar" aria-label={tx("Hierarchy actions")}>
      <div className={styles.toolbarGroup}>
        <IconButton
          icon="arrow-up"
          size="small"
          iconSize={16}
          title={tx`${directionLabel(mode, "incoming")} Hierarchy`}
          pressed={direction === "incoming"}
          onClick={() => setDirection("incoming")}
        />
        <IconButton
          icon="arrow-down"
          size="small"
          iconSize={16}
          title={tx`${directionLabel(mode, "outgoing")} Hierarchy`}
          pressed={direction === "outgoing"}
          onClick={() => setDirection("outgoing")}
        />
      </div>
      <IconButton icon="refresh" size="small" iconSize={16} title="Refresh" onClick={refreshHierarchy} />
      <div className={styles.toolbarGroup}>
        <IconButton icon="arrow-up" action="navigate.prevOccurrence" size="small" iconSize={16} />
        <IconButton icon="arrow-down" action="navigate.nextOccurrence" size="small" iconSize={16} />
        <IconButton
          icon="autoscroll-to-source"
          size="small"
          iconSize={16}
          title="Autoscroll to Source"
          pressed={autoscroll}
          onClick={() => useHierarchyOptions.setState({ autoscroll: !autoscroll })}
        />
      </div>
    </div>
  );
}

/** The tree mounts only the rows on screen: each loads its level ahead while it is shown. */
function PrefetchLevel({ node }: { node: HierarchyNode }) {
  useEffect(() => prefetchLevel(node), [node]);
  return null;
}

export function HierarchyView() {
  const iconRowHeight = useIconRowHeight();
  const { mode, direction, root, children, failed, notes, expanded, generation } = useHierarchy(
    useShallow((s) => ({
      mode: s.mode,
      direction: s.direction,
      root: s.root,
      children: s.children,
      failed: s.failed,
      notes: s.notes,
      expanded: s.expanded,
      generation: s.generation,
    })),
  );
  const projectRoot = useProject((s) => s.project?.root ?? "");
  const roots = useMemo<Node[]>(() => (root ? [{ kind: "root", id: ROOT_ID }] : []), [root]);

  // A failed level (and an empty root) gets a note row instead of no row, so the reason has the
  // panel's full width; an empty nested level just loses its chevron.
  const noteOf = useCallback(
    (n: Node): Node | null => {
      const failure = failed.get(n.id);
      if (failure) return { kind: "note", id: `${n.id}\u0000note`, text: tx(failure.text), tone: failure.tone };
      if (n.kind === "root" && children.get(ROOT_ID)?.length === 0)
        return { kind: "note", id: `${n.id}\u0000note`, text: noneFoundLabel(mode, direction), tone: "info" };
      return null;
    },
    [failed, children, mode, direction],
  );
  const getChildren = useCallback(
    (n: Node): Node[] | undefined => {
      if (n.kind === "note") return undefined;
      const note = noteOf(n);
      if (note) return [note];
      return children.get(n.id)?.map((c) => ({ kind: "item", id: c.id, node: c }) as Node);
    },
    [children, noteOf],
  );
  const isExpandable = useCallback(
    (n: Node) => {
      if (n.kind === "note") return false;
      if (noteOf(n)) return true;
      const loaded = children.get(n.id);
      return loaded === undefined || loaded.length > 0;
    },
    [children, noteOf],
  );
  const tree = useRef<TreeHandle>(null);
  // Next / Previous Occurrence opens its node itself (with its own focus rule).
  const stepping = useRef(false);
  const targetOf = (n: Node): NavTarget | null => {
    if (n.kind === "note") return null;
    if (n.kind === "item") return hierarchyTarget(mode, direction, n.node.item);
    return root ? { path: root.path, line: root.line, col: root.col } : null;
  };
  const show = (n: Node, focus: boolean) => {
    const t = targetOf(n);
    if (t) void revealAndFlash(t, { focus });
  };

  // Every node is an occurrence, as in IDEA's hierarchy views.
  useOccurrenceNavigator("hierarchy", (dir, focus) => {
    stepping.current = true;
    let step;
    try {
      step = tree.current?.selectOccurrence(dir);
    } finally {
      stepping.current = false;
    }
    if (!step) return null;
    show(step.node as Node, focus);
    return step;
  });

  if (!root)
    return (
      <EmptyState>
        <T>Use Call Hierarchy (⌃⌥H) or Type Hierarchy (⌃H) on a symbol to see its hierarchy here</T>
      </EmptyState>
    );

  const renderNode = (n: Node, _state: TreeRowState) => {
    if (n.kind === "note") {
      return (
        <span className={clsx(styles.row, n.tone === "error" ? styles.error : styles.note)} title={n.text}>
          {n.tone === "error" && <Icon name="error" size={14} className={styles.noteIcon} />}
          <span className={styles.noteText}>{n.text}</span>
        </span>
      );
    }
    if (n.kind === "root") {
      return (
        <span className={styles.row} title={`${root.name}\n${relativePath(projectRoot, root.path)}:${root.line + 1}`}>
          <SymbolBadge kind={mode === "call" ? "function" : "class"} />
          <span className={styles.name}>{root.name}</span>
          {root.detail && <span className={styles.detail}>{root.detail}</span>}
          <span className={styles.muted}>
            {basename(root.path)}:{root.line + 1}
          </span>
        </span>
      );
    }
    const { item } = n.node;
    const calls = item.fromRanges.length;
    return (
      <span
        className={styles.row}
        title={`${item.name}\n${relativePath(projectRoot, item.path)}:${item.selectionRange.start.line + 1}`}
      >
        <PrefetchLevel node={n.node} />
        <SymbolBadge kind={badgeKind(item.kind, item.path)} />
        <span className={styles.name}>{item.name}</span>
        {item.detail && <span className={styles.detail}>{item.detail}</span>}
        <span className={styles.muted}>
          {basename(item.path)}:{item.selectionRange.start.line + 1}
        </span>
        {calls > 1 && <span className={styles.muted}>{tx`(${calls} calls)`}</span>}
        {n.node.recursion && (
          <span className={styles.muted}>
            <T>recursive</T>
          </span>
        )}
        {notes.has(n.id) && (
          <span className={styles.muted} title={notes.get(n.id)}>
            {notes.get(n.id)}
          </span>
        )}
      </span>
    );
  };

  return (
    <div className={styles.view}>
      <HierarchyToolbar />
      {notes.has(ROOT_ID) && (
        <div className={styles.note} role="note">
          {notes.get(ROOT_ID)}
        </div>
      )}
      <div className={styles.body}>
        <Tree<Node>
          rowHeight={iconRowHeight ?? 24}
          key={generation}
          aria-label={mode === "call" ? "Call hierarchy" : "Type hierarchy"}
          horizontalScroll
          roots={roots}
          getKey={(n) => n.id}
          getLabel={(n) => (n.kind === "root" ? root.name : n.kind === "note" ? n.text : n.node.item.name)}
          getChildren={getChildren}
          isExpandable={isExpandable}
          loadChildren={(n) => (n.kind === "item" ? loadChildren(n.node) : undefined)}
          onExpandedChange={(opened) => useHierarchy.setState({ expanded: [...opened] })}
          defaultExpanded={expanded}
          handleRef={tree}
          isOccurrence={(n) => n.kind !== "note"}
          onSelectionChange={(_sel, n) => {
            if (n && !stepping.current && useHierarchyOptions.getState().autoscroll) show(n, false);
          }}
          renderNode={renderNode}
          activateExpandable
          multiSelect={false}
          onActivate={(n) => show(n, true)}
        />
      </div>
    </div>
  );
}
