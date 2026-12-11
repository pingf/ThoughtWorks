import { registerAction, registerActions, retitleAction, type Action } from "@/platform/actions";
import { formatMessage, tx } from "@/platform/i18n";
import { occurrenceNavigator, showStatusInfo, useContributions } from "../contributions";

function scrollFocusedTreeToCenter(): void {
  const tree = document.activeElement?.closest<HTMLElement>('[role="tree"]');
  const selected = tree?.querySelector<HTMLElement>('[role="treeitem"][aria-selected="true"]');
  selected?.scrollIntoView({ block: "center" });
}
import { focusEditor } from "../focus";
import { toggleMaximizeActiveView } from "../maximizeActiveView";
import { closeSelectedContent } from "./content";
import { toggleMoreToolWindowsSide } from "./stripes";
import {
  activateToolWindow,
  attachAllDetachedToolWindows,
  attachToolWindow,
  detachToolWindow,
  hideActiveToolWindow,
  hideAllToolWindows,
  hideSideToolWindows,
  hideToolWindow,
  isToolWindowDetached,
  isToolWindowVisible,
  jumpToLastToolWindow,
  lastUsedToolWindow,
  resizeActiveToolWindow,
  setToolWindowViewMode,
  toolWindowsRestorable,
  useToolWindowLayout,
  toggleMaximizeToolWindow,
  viewModeOf,
} from "./store";

/**
 * Next / Previous Occurrence: steps through the results of the focused tool
 * window, else of the last active one, else of a shown one, so it also works
 * from the editor. The editor gets the focus only when the action ran outside
 * the tool window.
 */
export function goToOccurrence(dir: 1 | -1): boolean {
  const s = useToolWindowLayout.getState();
  for (const id of new Set([s.focused, s.lastActive, lastUsedToolWindow(), ...Object.values(s.visible)])) {
    const nav = id ? occurrenceNavigator(id) : null;
    if (!nav) continue;
    const step = nav.go(dir, s.focused !== id);
    if (step) showStatusInfo(formatMessage(tx("{index} of {total}"), { index: step.index, total: step.total }));
    return !!step;
  }
  return false;
}

/** Registers `toolwindow.<id>` for every tool window plus the generic tool window actions. */
export function installToolWindowActions(): () => void {
  const perWindow = new Map<string, { title: string; icon: string; dispose: () => void }>();

  const sync = () => {
    const windows = useContributions.getState().toolWindows;
    for (const [id, entry] of perWindow) {
      const tw = windows.get(id);
      if (!tw || tw.title !== entry.title || tw.icon !== entry.icon) {
        entry.dispose();
        perWindow.delete(id);
      }
    }
    for (const [id, tw] of windows) {
      if (perWindow.has(id)) continue;
      const dispose = registerAction({
        id: `toolwindow.${id}`,
        title: tw.title,
        verbatim: tw.verbatim,
        category: "Tool Windows",
        icon: tw.icon,
        keywords: ["tool window", "panel", "show", "hide"],
        toggled: () => isToolWindowVisible(id),
        run: () => activateToolWindow(id),
      });
      perWindow.set(id, { title: tw.title, icon: tw.icon, dispose });
    }
  };
  sync();
  const unsubscribe = useContributions.subscribe((s, prev) => {
    if (s.toolWindows !== prev.toolWindows) sync();
  });
  /** The window an Options menu names, else the active one. */
  const viewModeTarget = (arg?: unknown) => {
    const s = useToolWindowLayout.getState();
    return typeof arg === "string" ? arg : (s.focused ?? s.lastActive);
  };

  const disposeStatic = registerActions([
    {
      id: "toolwindow.moveMore",
      title: "Move More Tool Windows Button",
      category: "Window",
      run: toggleMoreToolWindowsSide,
    },
    {
      id: "toolwindow.hideAll",
      title: "Hide All Tool Windows",
      category: "Window",
      keywords: ["restore tool windows"],
      run: hideAllToolWindows,
    },
    {
      id: "toolwindow.jumpToLast",
      title: "Jump to Last Tool Window",
      category: "Window",
      keywords: ["tool window", "focus"],
      when: "projectOpen",
      run: jumpToLastToolWindow,
    },
    {
      // IDEA: also from the editor, hiding the last active window if it is still shown.
      id: "toolwindow.hideActive",
      title: "Hide Active Tool Window",
      category: "Window",
      when: "projectOpen && !popupOpen",
      run: hideActiveToolWindow,
    },
    {
      // IDEA's HideSideWindows: every window on the active window's side.
      id: "toolwindow.hideSide",
      title: "Hide Side Tool Windows",
      category: "Window",
      keywords: ["tool window"],
      when: "projectOpen && !popupOpen",
      run: hideSideToolWindows,
    },
    {
      // Close Content, as IDEA (⌘W / Ctrl+F4 in a tool window): the selected closable tab, else the window.
      id: "toolwindow.closeContent",
      title: "Close Tool Window Tab",
      category: "Window",
      when: "toolWindowFocus && !popupOpen",
      run: () => {
        const s = useToolWindowLayout.getState();
        const id = s.focused ?? s.lastActive;
        if (id && !closeSelectedContent(id)) hideToolWindow(id);
      },
    },
    {
      id: "toolwindow.focusEditor",
      title: "Focus Editor",
      category: "Window",
      when: "toolWindowFocus && !popupOpen",
      run: () => focusEditor(),
    },
    {
      id: "tree.scrollToCenter",
      title: "Scroll Tree to Center",
      category: "Navigate",
      keywords: ["tree", "selection", "scroll to center"],
      when: "treeFocus && !popupOpen",
      run: () => scrollFocusedTreeToCenter(),
    },
    {
      id: "navigate.nextOccurrence",
      title: "Next Occurrence",
      category: "Navigate",
      icon: "arrow-down",
      keywords: ["usage", "result", "find"],
      when: "projectOpen",
      run: () => void goToOccurrence(1),
    },
    {
      id: "navigate.prevOccurrence",
      title: "Previous Occurrence",
      category: "Navigate",
      icon: "arrow-up",
      keywords: ["usage", "result", "find"],
      when: "projectOpen",
      run: () => void goToOccurrence(-1),
    },
    {
      id: "toolwindow.maximize",
      title: "Maximize Tool Window",
      category: "Window",
      when: "toolWindowFocus",
      run: () => {
        const s = useToolWindowLayout.getState();
        const id = s.focused ?? s.lastActive;
        if (id) toggleMaximizeToolWindow(id);
      },
    },
    {
      id: "window.maximizeActiveView",
      title: "Maximize Active View",
      description:
        "Maximizes or restores the focused tool window, or hides all tool windows and squeezes other split editors to maximize the active editor tab.",
      category: "Window",
      keywords: ["maximize", "restore", "editor", "tool window", "split", "toggle", "squeeze", "pane"],
      run: toggleMaximizeActiveView,
    },
    ...(
      [
        ["dockPinned", "Dock Pinned"],
        ["dockUnpinned", "Dock Unpinned"],
        ["undock", "Undock"],
        ["float", "Float"],
        ["window", "Window"],
      ] as const
    ).map(([mode, title]): Action => ({
      id: `toolwindow.viewMode.${mode}`,
      title,
      category: "Window",
      keywords: ["tool window", "view mode"],
      toggled: () => {
        const id = viewModeTarget();
        return !!id && viewModeOf(id) === mode;
      },
      run: ({ arg }) => {
        const id = viewModeTarget(arg);
        if (id) setToolWindowViewMode(id, mode);
      },
    })),
    {
      id: "toolwindow.detach",
      title: "Detach Panel",
      category: "Window",
      keywords: ["tool window", "panel", "float", "detach"],
      run: ({ arg }) => {
        const id = viewModeTarget(arg);
        if (id) detachToolWindow(id);
      },
    },
    {
      id: "toolwindow.attach",
      title: "Attach Panel to Workbench",
      category: "Window",
      keywords: ["tool window", "panel", "dock", "attach"],
      run: ({ arg }) => {
        const id = viewModeTarget(arg);
        if (id && isToolWindowDetached(id)) attachToolWindow(id);
      },
    },
    {
      id: "toolwindow.attachAll",
      title: "Attach All Floating Panels",
      category: "Window",
      keywords: ["tool window", "panel", "dock", "attach"],
      run: attachAllDetachedToolWindows,
    },
    ...(["left", "right", "up", "down"] as const).map((dir): Action => ({
      id: `toolwindow.resize${dir[0]!.toUpperCase()}${dir.slice(1)}`,
      title: { left: "Stretch to Left", right: "Stretch to Right", up: "Stretch to Top", down: "Stretch to Bottom" }[
        dir
      ],
      category: "Window",
      keywords: ["resize tool window", "tool window size"],
      when: "toolWindowFocus",
      run: () => resizeActiveToolWindow(dir),
    })),
  ]);

  // Pressed again with every window hidden, Hide All restores them: its title says so.
  const retitleHideAll = () =>
    retitleAction("toolwindow.hideAll", toolWindowsRestorable() ? "Restore Tool Windows" : undefined);
  retitleHideAll();
  const unsubscribeHideAll = useToolWindowLayout.subscribe(retitleHideAll);

  return () => {
    unsubscribe();
    unsubscribeHideAll();
    retitleAction("toolwindow.hideAll", undefined);
    disposeStatic();
    perWindow.forEach((e) => e.dispose());
    perWindow.clear();
  };
}
