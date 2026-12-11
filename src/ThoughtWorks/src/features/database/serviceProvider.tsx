/**
 * Services tree provider for Database Consoles: lists configured data sources
 * and their open query consoles inside the Services tool window with one-click
 * Run, Open Console, and New Console actions.
 */
import { useMemo } from "react";
import { editorsFor, useEditorRegistry } from "@/editor/api";
import { basename } from "@/platform/project";
import type { MenuItem } from "dishui/host";
import type {
  ServiceItemAction,
  ServiceProviderContribution,
  ServiceTreeItem,
} from "@/workbench/contributions";
import { tx } from "@/platform/i18n";
import { sourceIcon, splitTarget } from "./model";
import {
  executeConsole,
  newConsole,
  openConsole,
  openConsoleFile,
  openSourceDialog,
  sourceById,
  useDatabase,
} from "./store";
import { ResultsView } from "./ResultsView";

const ROOT_KEY = "db:root";
const SOURCE_PREFIX = "db:source:";
const CONSOLE_PREFIX = "db:console:";

function runConsolePath(path: string, sourceId: string) {
  const handle = editorsFor(path)[0];
  if (!handle) {
    void openConsoleFile(sourceId, path);
    return;
  }
  const { state } = handle.view;
  const sel = state.selection.main;
  void executeConsole(path, state.doc.toString(), sel.from, sel.to);
}

function parseConsoleKey(key: string): { sourceId: string; path: string } | null {
  if (!key.startsWith(CONSOLE_PREFIX)) return null;
  const rest = key.slice(CONSOLE_PREFIX.length);
  const sep = rest.indexOf("\0");
  if (sep < 0) return null;
  return { sourceId: rest.slice(0, sep), path: rest.slice(sep + 1) };
}

const EMPTY_ROOTS: ServiceTreeItem[] = [];

function useRoots(): ServiceTreeItem[] {
  const sources = useDatabase((s) => s.sources);
  const consoles = useDatabase((s) => s.consoles);
  const connected = useDatabase((s) => s.connected);
  const editors = useEditorRegistry((s) => s.editors);

  return useMemo(() => {
    if (!sources.length) return EMPTY_ROOTS;

    const openPaths = new Set([...editors].map((e) => e.ctx.path));
    const bySource = new Map<string, string[]>();
    for (const [path, target] of Object.entries(consoles)) {
      const baseId = splitTarget(target).id;
      const list = bySource.get(baseId) ?? [];
      list.push(path);
      bySource.set(baseId, list);
    }

    const sourceNodes: ServiceTreeItem[] = sources
      .filter((src): src is typeof src & { id: string } => !!src.id)
      .map((src) => {
        const srcName = src.name || src.id;
        const paths = (bySource.get(src.id) ?? []).sort((a, b) => {
          const aOpen = openPaths.has(a) ? 0 : 1;
          const bOpen = openPaths.has(b) ? 0 : 1;
          return aOpen - bOpen || a.localeCompare(b);
        });
        const isConnected = [...connected].some((c) => c === src.id || c.startsWith(`${src.id}\0`));
        const children: ServiceTreeItem[] = paths.map((path) => {
          const targetId = consoles[path] ?? src.id;
          const name = basename(path).replace(/\.sql$/i, "");
          const isOpen = openPaths.has(path);
          return {
            key: `${CONSOLE_PREFIX}${targetId}\0${path}`,
            label: `${name} [${srcName}]`,
            detail: isOpen ? tx("open") : undefined,
            icon: "db-console",
            dim: !isOpen,
          };
        });
        return {
          key: `${SOURCE_PREFIX}${src.id}`,
          label: srcName,
          detail: src.database || src.driver,
          icon: sourceIcon(src),
          running: isConnected,
          expanded: children.length > 0,
          children,
        };
      });

    if (!sourceNodes.length) return EMPTY_ROOTS;

    return [
      {
        key: ROOT_KEY,
        label: tx("Database Consoles"),
        icon: "database",
        expanded: true,
        children: sourceNodes,
      },
    ];
  }, [sources, consoles, connected, editors]);
}

function actions(item: ServiceTreeItem): ServiceItemAction[] {
  const consoleRef = parseConsoleKey(item.key);
  if (consoleRef) {
    return [
      {
        id: "db.service.run",
        title: "Execute",
        icon: "run",
        run: () => runConsolePath(consoleRef.path, consoleRef.sourceId),
      },
      {
        id: "db.service.open",
        title: "Open Query Console",
        icon: "db-console",
        run: () => void openConsoleFile(consoleRef.sourceId, consoleRef.path),
      },
    ];
  }
  if (item.key.startsWith(SOURCE_PREFIX)) {
    const id = item.key.slice(SOURCE_PREFIX.length);
    return [
      {
        id: "db.service.openDefault",
        title: "Open Query Console",
        icon: "db-console",
        run: () => void openConsole(id),
      },
      {
        id: "db.service.newConsole",
        title: "New Query Console",
        icon: "plus",
        run: () => void newConsole(id),
      },
    ];
  }
  return [];
}

function menu(item: ServiceTreeItem): MenuItem[] {
  const list = actions(item);
  return list.map((a) => ({ label: a.title, icon: a.icon, disabled: a.disabled, run: a.run }));
}

function addMenu(): MenuItem[] {
  const sources = useDatabase.getState().sources.filter((s): s is typeof s & { id: string } => !!s.id);
  if (!sources.length) {
    return [{ label: "Data Source…", icon: "database", run: () => openSourceDialog(null) }];
  }
  return [
    {
      label: "Database Query Console",
      icon: "db-console",
      submenu: sources.map((s) => ({
        label: s.name || s.id,
        icon: sourceIcon(s),
        run: () => void newConsole(s.id),
      })),
    },
  ];
}

function DatabaseServiceDetail() {
  return <ResultsView />;
}

export const databaseServiceProvider: ServiceProviderContribution = {
  id: "database",
  order: 5,
  useRoots,
  actions,
  menu,
  activate: (item) => {
    const consoleRef = parseConsoleKey(item.key);
    if (consoleRef) {
      void openConsoleFile(consoleRef.sourceId, consoleRef.path);
      return;
    }
    if (item.key.startsWith(SOURCE_PREFIX)) {
      const id = item.key.slice(SOURCE_PREFIX.length);
      if (sourceById(id)) void openConsole(id);
    }
  },
  detail: DatabaseServiceDetail,
  addMenu,
};
