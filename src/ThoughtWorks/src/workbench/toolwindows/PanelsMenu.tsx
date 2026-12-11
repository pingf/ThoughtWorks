import { useEffect, useLayoutEffect, useMemo, useRef, useState, type PointerEvent as ReactPointerEvent } from "react";
import { createPortal } from "react-dom";
import clsx from "clsx";
import { Icon, IconButton, type MenuItem } from "dishui/host";
import { shortcutLabel } from "@/platform/keymap";
import { tx, useI18n } from "@/platform/i18n";
import { useChromeIconSize } from "@/ui/density";
import type { ToolWindowContribution } from "../contributions";
import {
  attachAllDetachedToolWindows,
  attachToolWindow,
  attachToolWindowToCenter,
  detachedPanelOf,
  detachToolWindow,
  EDITOR_PANEL_ID,
  isPanelInCenter,
  isToolWindowDetached,
  isToolWindowVisible,
  moveToolWindow,
  placed,
  resetToolWindowPlacements,
  slotOf,
  toggleToolWindow,
  useToolWindowLayout,
  type CenterArea,
  type CenterRegion,
  type DetachedPanel,
  type SlotRecord,
  type ToolWindowPlacement,
  type ToolWindowSlot,
} from "./store";
import { toolWindowTitle } from "./title";
import { useToolWindows } from "./ToolWindows";
import styles from "./PanelsMenu.module.css";

export type PanelDropRegion = ToolWindowSlot | CenterRegion | "floating";

const ORDERED_REGIONS: readonly { key: ToolWindowSlot | CenterRegion; label: string }[] = [
  { key: "left", label: "Left Top" },
  { key: "left-split", label: "Left Bottom" },
  { key: "center", label: "Center Top" },
  { key: "center-bottom", label: "Center Bottom" },
  { key: "right", label: "Right Top" },
  { key: "right-split", label: "Right Bottom" },
  { key: "bottom", label: "Bottom Left" },
  { key: "bottom-split", label: "Bottom Right" },
];

const EDITOR_PANEL: ToolWindowContribution = {
  id: EDITOR_PANEL_ID,
  title: "Editor",
  icon: "file",
  anchor: "right",
  component: () => null,
};

interface PanelGroupSection {
  id: string;
  header: string;
  dropRegion: PanelDropRegion;
  members: ToolWindowContribution[];
}

interface PanelsLayoutSnapshot {
  visible: SlotRecord;
  detached: Readonly<Record<string, DetachedPanel>>;
  placements: Readonly<Record<string, ToolWindowPlacement>>;
  center: CenterArea;
  centerBottom: CenterArea;
  maximized: string | null;
}

function makePanelItem(tw: ToolWindowContribution): MenuItem {
  return {
    id: `panels.toggle.${tw.id}`,
    label: toolWindowTitle(tw),
    verbatim: true,
    icon: tw.icon,
    shortcut: shortcutLabel(`toolwindow.${tw.id}`),
    checked: isToolWindowVisible(tw.id),
    run: () => toggleToolWindow(tw.id),
  };
}

function buildPanelSections(
  windows: readonly ToolWindowContribution[],
  state: PanelsLayoutSnapshot,
): PanelGroupSection[] {
  const allPanels: ToolWindowContribution[] = windows.some((w) => w.id === EDITOR_PANEL_ID)
    ? [...windows]
    : [...windows, placed(EDITOR_PANEL, state.placements)];
  const byId = new Map(allPanels.map((w) => [w.id, w]));
  const sections: PanelGroupSection[] = [];
  const sortMembers = (list: ToolWindowContribution[]) =>
    [...list].sort((a, b) => toolWindowTitle(a).localeCompare(toolWindowTitle(b)));

  // 1. Detached floating panels
  const standaloneFloating: ToolWindowContribution[] = [];
  const groupedFloating: Array<{ id: string; members: ToolWindowContribution[] }> = [];
  const detachedPanels = Object.values(state.detached).sort((a, b) => a.z - b.z);
  for (const panel of detachedPanels) {
    const members = panel.tabs.map((id) => byId.get(id)).filter((w): w is ToolWindowContribution => !!w);
    if (members.length === 1) standaloneFloating.push(members[0]!);
    else if (members.length >= 2) groupedFloating.push({ id: panel.id, members });
  }
  if (standaloneFloating.length) {
    sections.push({
      id: "floating-standalone",
      header: tx("Floating (Independent)"),
      dropRegion: "floating",
      members: sortMembers(standaloneFloating),
    });
  }
  for (const group of groupedFloating) {
    sections.push({
      id: `floating-group-${group.id}`,
      header: tx("Floating Group (Exclusive)"),
      dropRegion: "floating",
      members: sortMembers(group.members),
    });
  }

  // 2. All 8 workbench regions in canonical order:
  //    Left Top, Left Bottom, Center Top, Center Bottom, Right Top, Right Bottom, Bottom Left, Bottom Right.
  const centerTopTabs = state.center?.tabs ?? [];
  const centerBottomTabs = state.centerBottom?.tabs ?? [];
  for (const region of ORDERED_REGIONS) {
    let members: ToolWindowContribution[];
    if (region.key === "center") {
      members = centerTopTabs
        .map((id) => byId.get(id))
        .filter((w): w is ToolWindowContribution => !!w && !detachedPanelOf(w.id, state.detached));
    } else if (region.key === "center-bottom") {
      members = centerBottomTabs
        .map((id) => byId.get(id))
        .filter((w): w is ToolWindowContribution => !!w && !detachedPanelOf(w.id, state.detached));
    } else {
      const slot = region.key;
      members = allPanels.filter((w) => {
        if (detachedPanelOf(w.id, state.detached) || isPanelInCenter(w.id, state.center, state.centerBottom))
          return false;
        if (w.id === EDITOR_PANEL_ID) {
          return (
            state.visible[slot] === EDITOR_PANEL_ID ||
            (!!state.placements[EDITOR_PANEL_ID] && slotOf(placed(w, state.placements)) === slot)
          );
        }
        return slotOf(placed(w, state.placements)) === slot;
      });
    }
    const regionName = tx(region.label);
    const header = members.length >= 2 ? tx`${regionName} (Exclusive)` : regionName;
    sections.push({
      id: `region-${region.key}`,
      header,
      dropRegion: region.key,
      members: sortMembers(members),
    });
  }

  return sections;
}

/**
 * Pure builder for the dedicated Panels visibility menu:
 * groups panels by their floating container or workbench region so mutually exclusive panels
 * (sharing one container) are clearly indicated together.
 */
export function panelsMenuItems(
  windows: readonly ToolWindowContribution[],
  state: PanelsLayoutSnapshot,
): MenuItem[] {
  const sections = buildPanelSections(windows, state);
  const items: MenuItem[] = [];
  for (const section of sections) {
    if (items.length) items.push({ kind: "separator" });
    items.push({ kind: "header", label: section.header });
    if (section.members.length) {
      for (const tw of section.members) items.push(makePanelItem(tw));
    } else {
      items.push({
        id: `panels.empty.${section.dropRegion}`,
        label: tx("No panels"),
        verbatim: true,
        disabled: true,
        run: () => {},
      });
    }
  }

  const hasDetached = Object.keys(state.detached).length > 0;
  if (items.length) items.push({ kind: "separator" });
  if (hasDetached) {
    items.push({
      id: "panels.attachAll",
      label: tx("Attach All Floating Panels"),
      verbatim: true,
      icon: "pin",
      run: attachAllDetachedToolWindows,
    });
  }
  items.push({
    id: "panels.resetLayout",
    label: tx("Reset Panel Layout"),
    verbatim: true,
    run: resetToolWindowPlacements,
  });

  return items;
}

function movePanelToRegion(panelId: string, target: PanelDropRegion) {
  if (target === "floating") {
    detachToolWindow(panelId);
    return;
  }
  if (target === "center" || target === "center-bottom") {
    attachToolWindowToCenter(panelId, target);
    return;
  }
  if (isToolWindowDetached(panelId)) {
    attachToolWindow(panelId, target);
  } else {
    moveToolWindow(panelId, target);
  }
}

function dropRegionAt(container: HTMLElement | null, x: number, y: number): PanelDropRegion | null {
  if (!container) return null;
  for (const el of container.querySelectorAll<HTMLElement>("[data-panels-drop-region]")) {
    const r = el.getBoundingClientRect();
    if (r.width <= 0 || r.height <= 0) continue;
    if (x >= r.left && x <= r.right && y >= r.top && y <= r.bottom) {
      return el.getAttribute("data-panels-drop-region") as PanelDropRegion;
    }
  }
  return null;
}

/** Dedicated TitleBar button & draggable checkbox popover for showing/hiding and rearranging any panel. */
export function PanelsButton({ className }: { className?: string }) {
  useI18n((s) => s.texts);
  const iconSize = useChromeIconSize();
  const [open, setOpen] = useState(false);
  const [pos, setPos] = useState<{ top: number; right: number }>({ top: 38, right: 12 });
  const [drag, setDrag] = useState<{
    panelId: string;
    title: string;
    icon: string;
    sourceRegion: PanelDropRegion;
    targetRegion: PanelDropRegion | null;
    x: number;
    y: number;
  } | null>(null);
  const btnRef = useRef<HTMLButtonElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const suppressClickRef = useRef(false);
  const draggingRef = useRef(false);

  const windows = useToolWindows();
  const visible = useToolWindowLayout((s) => s.visible);
  const detached = useToolWindowLayout((s) => s.detached);
  const placements = useToolWindowLayout((s) => s.placements);
  const center = useToolWindowLayout((s) => s.center);
  const centerBottom = useToolWindowLayout((s) => s.centerBottom);
  const maximized = useToolWindowLayout((s) => s.maximized);

  const sections = useMemo(
    () => buildPanelSections(windows, { visible, detached, placements, center, centerBottom, maximized }),
    [windows, visible, detached, placements, center, centerBottom, maximized],
  );
  const hasDetached = Object.keys(detached).length > 0;

  useLayoutEffect(() => {
    if (!open || !btnRef.current) return;
    const rect = btnRef.current.getBoundingClientRect();
    const vw = window.innerWidth || 1280;
    setPos({
      top: Math.max(8, Math.round(rect.bottom + 4)),
      right: Math.max(8, Math.round(vw - rect.right)),
    });
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const onPointerDown = (e: globalThis.PointerEvent) => {
      if (draggingRef.current) return;
      const target = e.target as Node | null;
      if (menuRef.current?.contains(target) || btnRef.current?.contains(target)) return;
      setOpen(false);
    };
    const onKeyDown = (e: globalThis.KeyboardEvent) => {
      if (e.key === "Escape") setOpen(false);
    };
    window.addEventListener("pointerdown", onPointerDown, true);
    window.addEventListener("keydown", onKeyDown);
    return () => {
      window.removeEventListener("pointerdown", onPointerDown, true);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [open]);

  if (!windows.length) return null;

  const startItemDrag =
    (tw: ToolWindowContribution, sourceRegion: PanelDropRegion) => (e: ReactPointerEvent<HTMLButtonElement>) => {
      if (e.button !== 0) return;
      const startX = e.clientX;
      const startY = e.clientY;
      const title = toolWindowTitle(tw);
      let active = false;
      let latestTarget: PanelDropRegion | null = null;

      const move = (ev: globalThis.PointerEvent) => {
        if (!(ev.buttons & 1)) return finish(false);
        if (!active && Math.hypot(ev.clientX - startX, ev.clientY - startY) < 5) return;
        active = true;
        draggingRef.current = true;
        latestTarget = dropRegionAt(menuRef.current, ev.clientX, ev.clientY);
        setDrag({
          panelId: tw.id,
          title,
          icon: tw.icon,
          sourceRegion,
          targetRegion: latestTarget,
          x: ev.clientX,
          y: ev.clientY,
        });
      };

      const finish = (commit: boolean) => {
        window.removeEventListener("pointermove", move);
        window.removeEventListener("pointerup", up);
        window.removeEventListener("pointercancel", cancel);
        if (!active) return;
        suppressClickRef.current = true;
        window.setTimeout(() => {
          suppressClickRef.current = false;
        }, 0);
        draggingRef.current = false;
        setDrag(null);
        if (commit && latestTarget && latestTarget !== sourceRegion) {
          movePanelToRegion(tw.id, latestTarget);
        }
      };

      const up = () => finish(true);
      const cancel = () => finish(false);
      window.addEventListener("pointermove", move);
      window.addEventListener("pointerup", up);
      window.addEventListener("pointercancel", cancel);
    };

  const displaySections =
    drag && !hasDetached
      ? [
          {
            id: "floating-drop-target",
            header: tx("Floating (Independent)"),
            dropRegion: "floating" as const,
            members: [],
          },
          ...sections,
        ]
      : sections;

  return (
    <>
      <IconButton
        ref={btnRef}
        icon="layout"
        title={tx("Panels")}
        aria-label={tx("Panels")}
        iconSize={iconSize}
        className={className}
        aria-haspopup="menu"
        aria-expanded={open}
        onClick={() => setOpen((v) => !v)}
      />
      {open &&
        createPortal(
          <div
            ref={menuRef}
            role="menu"
            aria-label={tx("Panels")}
            className={styles.popover}
            style={{ top: `${pos.top}px`, right: `${pos.right}px` }}
          >
            <div className={styles.hint}>{tx("Drag panels between regions to rearrange")}</div>
            <div className={styles.list}>
              {displaySections.map((section) => {
                const isDropActive =
                  !!drag && drag.targetRegion === section.dropRegion && drag.sourceRegion !== section.dropRegion;
                return (
                  <div
                    key={section.id}
                    className={clsx(styles.group, isDropActive && styles.groupDropActive)}
                    data-panels-drop-region={section.dropRegion}
                    data-drop-active={isDropActive ? "" : undefined}
                  >
                    <div role="presentation" className={styles.groupHeader}>
                      {section.header}
                    </div>
                    {section.members.length ? (
                      section.members.map((tw) => {
                        const checked = isToolWindowVisible(tw.id);
                        const shortcut = shortcutLabel(`toolwindow.${tw.id}`);
                        const isDraggingThis = drag?.panelId === tw.id;
                        return (
                          <button
                            key={tw.id}
                            type="button"
                            role="menuitemcheckbox"
                            aria-checked={checked}
                            data-panel-menu-item={tw.id}
                            className={clsx(
                              styles.item,
                              checked && styles.itemChecked,
                              isDraggingThis && styles.itemDragging,
                            )}
                            onPointerDown={startItemDrag(tw, section.dropRegion)}
                            onClick={() => {
                              if (suppressClickRef.current) return;
                              toggleToolWindow(tw.id);
                            }}
                          >
                            <span className={styles.check} aria-hidden="true">
                              {checked ? <Icon name="check" size={13} /> : null}
                            </span>
                            <span className={styles.itemIcon} aria-hidden="true">
                              <Icon name={tw.icon} size={14} />
                            </span>
                            <span className={styles.label}>{toolWindowTitle(tw)}</span>
                            {shortcut && <span className={styles.shortcut}>{shortcut}</span>}
                            <span className={styles.grip} aria-hidden="true">
                              ⋮⋮
                            </span>
                          </button>
                        );
                      })
                    ) : (
                      <div className={styles.empty}>{tx("No panels")}</div>
                    )}
                  </div>
                );
              })}
            </div>
            <div className={styles.footer}>
              {hasDetached && (
                <button
                  type="button"
                  role="menuitem"
                  className={styles.footerBtn}
                  onClick={() => {
                    attachAllDetachedToolWindows();
                    setOpen(false);
                  }}
                >
                  <Icon name="pin" size={14} />
                  <span>{tx("Attach All Floating Panels")}</span>
                </button>
              )}
              <button
                type="button"
                role="menuitem"
                className={styles.footerBtn}
                onClick={() => {
                  resetToolWindowPlacements();
                  setOpen(false);
                }}
              >
                <Icon name="rotate-ccw" size={14} />
                <span>{tx("Reset Panel Layout")}</span>
              </button>
            </div>
          </div>,
          document.body,
        )}
      {drag &&
        createPortal(
          <div className={styles.dragGhost} style={{ left: `${drag.x}px`, top: `${drag.y}px` }}>
            <Icon name={drag.icon} size={13} />
            <span>{drag.title}</span>
          </div>,
          document.body,
        )}
    </>
  );
}
