import { useTx } from "@/platform/i18n";
import { Icon, IconButton } from "dishui/host";
import clsx from "clsx";
import { useCallback, useEffect, useMemo, useRef, useState, type PointerEvent as ReactPointerEvent, type RefObject } from "react";
import styles from "../Session.module.css";
import { formatSentAt } from "../conversation";
import { filterOutlineItems, type OutlineFile, type OutlineItem } from "./outlineModel";

const STORAGE_KEY = "tw.agent.outline.v1";
const MARGIN = 10;
const PANEL_WIDTH = 272;
const MIN_PANEL_HEIGHT = 120;
const PILL_WIDTH = 96;
const PILL_HEIGHT = 28;
const DRAG_THRESHOLD_PX = 4;

interface OutlinePrefs {
  open: boolean;
  /** Floating position relative to `.streamArea` top-left; null uses default top-left dock. */
  pos: { x: number; y: number } | null;
}

function readPrefs(): OutlinePrefs {
  try {
    const raw = globalThis.localStorage?.getItem(STORAGE_KEY);
    if (!raw) return { open: false, pos: null };
    const parsed = JSON.parse(raw) as Partial<OutlinePrefs>;
    const pos =
      parsed.pos && typeof parsed.pos.x === "number" && typeof parsed.pos.y === "number"
        ? { x: parsed.pos.x, y: parsed.pos.y }
        : null;
    return { open: Boolean(parsed.open), pos };
  } catch {
    return { open: false, pos: null };
  }
}

function writePrefs(prefs: OutlinePrefs) {
  try {
    globalThis.localStorage?.setItem(STORAGE_KEY, JSON.stringify(prefs));
  } catch {
    // Ignore storage quota / sandbox failures.
  }
}

function clampPosition(
  pos: { x: number; y: number },
  bounds: { width: number; height: number },
  size: { width: number; height: number },
  topOffset: number,
  minHeight: number,
): { x: number; y: number } {
  const maxX = Math.max(MARGIN, bounds.width - size.width - MARGIN);
  const maxY = Math.max(topOffset + MARGIN, bounds.height - Math.max(minHeight, size.height) - MARGIN);
  return {
    x: Math.round(Math.min(maxX, Math.max(MARGIN, pos.x))),
    y: Math.round(Math.min(maxY, Math.max(topOffset + MARGIN, pos.y))),
  };
}

function FileChip({ file }: { file: OutlineFile }) {
  const isEdited = file.kind === "edit" || file.kind === "delete" || file.kind === "move";
  const icon = file.kind === "search" ? "search" : isEdited ? "edit" : "file";
  return (
    <span
      className={clsx(styles.outlineFileChip, isEdited ? styles.outlineFileEdited : styles.outlineFileRead)}
      title={`${file.kind.toUpperCase()}: ${file.path}`}
    >
      <Icon name={icon} size={10} />
      <span className={styles.outlineFileName}>{file.name}</span>
    </span>
  );
}

/**
 * Floating, freely draggable, hideable conversation navigation outline for every Agent session.
 * Shows each turn & reply's initiation time, concise summary, and modified/searched files,
 * with built-in filtering and quick jump.
 */
export function ConversationOutline({
  containerRef,
  streamRef,
  items,
  agentName,
  topOffset = 0,
  onJumpToRow,
}: {
  containerRef: RefObject<HTMLDivElement | null>;
  streamRef: RefObject<HTMLDivElement | null>;
  items: readonly OutlineItem[];
  agentName: string;
  /** Extra top offset when `FindBar` is open so the floating widget never overlaps it. */
  topOffset?: number;
  onJumpToRow: (rowIndex: number) => void;
}) {
  const tx = useTx();
  const [prefs, setPrefs] = useState<OutlinePrefs>(() => readPrefs());
  const [query, setQuery] = useState("");
  const [dragging, setDragging] = useState(false);
  const [activeRowIndex, setActiveRowIndex] = useState<number | null>(null);
  const panelRef = useRef<HTMLDivElement>(null);
  const pillRef = useRef<HTMLButtonElement>(null);
  const suppressPillClickRef = useRef(false);
  const dragOrigin = useRef<{
    pointerId: number;
    startClientX: number;
    startClientY: number;
    startX: number;
    startY: number;
    moved: boolean;
  } | null>(null);

  const filtered = useMemo(() => filterOutlineItems(items, query), [items, query]);

  const updatePrefs = useCallback((updater: (prev: OutlinePrefs) => OutlinePrefs) => {
    setPrefs((prev) => {
      const next = updater(prev);
      writePrefs(next);
      return next;
    });
  }, []);

  // Track the currently visible turn only while the floating outline panel is open (never re-renders Stream).
  useEffect(() => {
    const stream = streamRef.current;
    if (!stream || !prefs.open || !items.length) return;
    let raf = 0;
    const sync = () => {
      cancelAnimationFrame(raf);
      raf = requestAnimationFrame(() => {
        const box = stream.getBoundingClientRect();
        const threshold = box.top + 88;
        let current: number | null = null;
        for (const item of items) {
          const rowEl = stream.querySelector<HTMLElement>(
            `:scope > .${styles.conversationRow}[data-row-index="${item.rowIndex}"]`,
          );
          if (!rowEl) continue;
          const r = rowEl.getBoundingClientRect();
          if (r.top <= threshold) current = item.rowIndex;
          else if (current === null) {
            current = item.rowIndex;
            break;
          }
        }
        if (current !== null) setActiveRowIndex(current);
      });
    };
    sync();
    stream.addEventListener("scroll", sync, { passive: true });
    return () => {
      cancelAnimationFrame(raf);
      stream.removeEventListener("scroll", sync);
    };
  }, [streamRef, prefs.open, items]);

  // Keep dragged position inside container bounds when viewport resizes or open state toggles.
  useEffect(() => {
    const container = containerRef.current;
    if (!container || !prefs.pos) return;
    const clampCurrent = () => {
      const box = container.getBoundingClientRect();
      if (box.width <= 0 || box.height <= 0) return;
      const activeEl = prefs.open ? panelRef.current : pillRef.current;
      const elBox = activeEl?.getBoundingClientRect();
      const w = elBox?.width || (prefs.open ? PANEL_WIDTH : PILL_WIDTH);
      const h = elBox?.height || (prefs.open ? 260 : PILL_HEIGHT);
      const minH = prefs.open ? MIN_PANEL_HEIGHT : PILL_HEIGHT;
      setPrefs((prev) => {
        if (!prev.pos) return prev;
        const clamped = clampPosition(prev.pos, { width: box.width, height: box.height }, { width: w, height: h }, topOffset, minH);
        if (clamped.x === prev.pos.x && clamped.y === prev.pos.y) return prev;
        const next = { ...prev, pos: clamped };
        writePrefs(next);
        return next;
      });
    };
    const raf = requestAnimationFrame(clampCurrent);
    const observer = typeof ResizeObserver !== "undefined" ? new ResizeObserver(clampCurrent) : null;
    observer?.observe(container);
    return () => {
      cancelAnimationFrame(raf);
      observer?.disconnect();
    };
  }, [containerRef, prefs.open, prefs.pos, topOffset]);

  const onDragStart = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (e.button !== 0) return;
    if ((e.target as HTMLElement).closest("button, input")) return;
    const container = containerRef.current;
    const panel = panelRef.current;
    if (!container || !panel) return;
    const cRect = container.getBoundingClientRect();
    const pRect = panel.getBoundingClientRect();
    dragOrigin.current = {
      pointerId: e.pointerId,
      startClientX: e.clientX,
      startClientY: e.clientY,
      startX: pRect.left - cRect.left,
      startY: pRect.top - cRect.top,
      moved: false,
    };
    e.currentTarget.setPointerCapture?.(e.pointerId);
    setDragging(true);
    e.preventDefault();
  };

  const onDragMove = (e: ReactPointerEvent<HTMLDivElement>) => {
    const drag = dragOrigin.current;
    const container = containerRef.current;
    const panel = panelRef.current;
    if (!drag || drag.pointerId !== e.pointerId || !container || !panel) return;
    const dx = e.clientX - drag.startClientX;
    const dy = e.clientY - drag.startClientY;
    if (Math.abs(dx) > 2 || Math.abs(dy) > 2) drag.moved = true;
    const cRect = container.getBoundingClientRect();
    const pRect = panel.getBoundingClientRect();
    const nextPos = clampPosition(
      { x: drag.startX + dx, y: drag.startY + dy },
      { width: cRect.width, height: cRect.height },
      { width: pRect.width || PANEL_WIDTH, height: pRect.height || 260 },
      topOffset,
      MIN_PANEL_HEIGHT,
    );
    setPrefs((prev) => ({ ...prev, pos: nextPos }));
  };

  const onDragEnd = (e: ReactPointerEvent<HTMLDivElement>) => {
    const drag = dragOrigin.current;
    if (!drag || drag.pointerId !== e.pointerId) return;
    e.currentTarget.releasePointerCapture?.(e.pointerId);
    dragOrigin.current = null;
    setDragging(false);
    if (drag.moved) {
      setPrefs((prev) => {
        writePrefs(prev);
        return prev;
      });
    }
  };

  const onPillPointerDown = (e: ReactPointerEvent<HTMLButtonElement>) => {
    if (e.button !== 0) return;
    const container = containerRef.current;
    const pill = pillRef.current;
    if (!container || !pill) return;
    const cRect = container.getBoundingClientRect();
    const pRect = pill.getBoundingClientRect();
    dragOrigin.current = {
      pointerId: e.pointerId,
      startClientX: e.clientX,
      startClientY: e.clientY,
      startX: pRect.left - cRect.left,
      startY: pRect.top - cRect.top,
      moved: false,
    };
  };

  const onPillPointerMove = (e: ReactPointerEvent<HTMLButtonElement>) => {
    const drag = dragOrigin.current;
    const container = containerRef.current;
    const pill = pillRef.current;
    if (!drag || drag.pointerId !== e.pointerId || !container || !pill) return;
    const dx = e.clientX - drag.startClientX;
    const dy = e.clientY - drag.startClientY;
    if (!drag.moved) {
      if (Math.hypot(dx, dy) < DRAG_THRESHOLD_PX) return;
      drag.moved = true;
      setDragging(true);
      e.currentTarget.setPointerCapture?.(e.pointerId);
    }
    const cRect = container.getBoundingClientRect();
    const pRect = pill.getBoundingClientRect();
    const nextPos = clampPosition(
      { x: drag.startX + dx, y: drag.startY + dy },
      { width: cRect.width, height: cRect.height },
      { width: pRect.width || PILL_WIDTH, height: pRect.height || PILL_HEIGHT },
      topOffset,
      PILL_HEIGHT,
    );
    setPrefs((prev) => ({ ...prev, pos: nextPos }));
  };

  const onPillPointerEnd = (e: ReactPointerEvent<HTMLButtonElement>) => {
    const drag = dragOrigin.current;
    if (!drag || drag.pointerId !== e.pointerId) return;
    dragOrigin.current = null;
    setDragging(false);
    if (e.currentTarget.hasPointerCapture?.(e.pointerId)) {
      e.currentTarget.releasePointerCapture(e.pointerId);
    }
    if (drag.moved) {
      suppressPillClickRef.current = true;
      window.setTimeout(() => {
        suppressPillClickRef.current = false;
      }, 0);
      setPrefs((prev) => {
        writePrefs(prev);
        return prev;
      });
    }
  };

  if (!items.length) return null;

  const floatingStyle = prefs.pos
    ? { left: `${prefs.pos.x}px`, top: `${Math.max(topOffset + MARGIN, prefs.pos.y)}px` }
    : { left: `${MARGIN}px`, top: `${topOffset + MARGIN}px` };

  if (!prefs.open) {
    return (
      <button
        ref={pillRef}
        type="button"
        className={clsx(styles.outlineTogglePill, dragging && styles.outlineTogglePillDragging)}
        style={floatingStyle}
        aria-label={tx("Show conversation outline")}
        title={tx("Show conversation outline · Drag to move")}
        onPointerDown={onPillPointerDown}
        onPointerMove={onPillPointerMove}
        onPointerUp={onPillPointerEnd}
        onPointerCancel={onPillPointerEnd}
        onClick={() => {
          if (suppressPillClickRef.current) {
            suppressPillClickRef.current = false;
            return;
          }
          updatePrefs((prev) => ({ ...prev, open: true }));
        }}
      >
        <Icon name="toolwindow-structure" size={13} />
        <span className={styles.outlineToggleLabel}>{tx("Outline")}</span>
        <span className={styles.outlineToggleCount}>{items.length}</span>
      </button>
    );
  }

  return (
    <aside
      ref={panelRef}
      className={clsx(styles.outlinePanel, dragging && styles.outlinePanelDragging)}
      style={floatingStyle}
      aria-label={tx("Conversation Outline")}
    >
      <div
        className={styles.outlineHeader}
        onPointerDown={onDragStart}
        onPointerMove={onDragMove}
        onPointerUp={onDragEnd}
        onPointerCancel={onDragEnd}
        onDoubleClick={() => updatePrefs((prev) => ({ ...prev, pos: null }))}
        title={tx("Drag to move · Double-click to reset")}
      >
        <span className={styles.outlineGrip} aria-hidden="true">
          ⋮⋮
        </span>
        <span className={styles.outlineTitle}>{tx("Outline")}</span>
        <span className={styles.outlineCount}>
          {query.trim() ? `${filtered.length}/${items.length}` : items.length}
        </span>
        <div className={styles.outlineHeaderActions}>
          {prefs.pos && (
            <IconButton
              icon="undo"
              size="small"
              title={tx("Reset outline position")}
              onClick={() => updatePrefs((prev) => ({ ...prev, pos: null }))}
            />
          )}
          <IconButton
            icon="close"
            size="small"
            title={tx("Hide conversation outline")}
            onClick={() => updatePrefs((prev) => ({ ...prev, open: false }))}
          />
        </div>
      </div>

      <div className={styles.outlineSearchWrap}>
        <Icon name="search" size={12} className={styles.outlineSearchIcon} />
        <input
          type="text"
          className={styles.outlineSearchInput}
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          placeholder={tx("Filter summary, file, or time…")}
          aria-label={tx("Filter conversation outline")}
          onKeyDown={(e) => {
            if (e.key === "Escape") {
              e.stopPropagation();
              if (query) setQuery("");
              else updatePrefs((prev) => ({ ...prev, open: false }));
            } else if (e.key === "Enter" && filtered.length > 0) {
              e.preventDefault();
              onJumpToRow(filtered[0]!.rowIndex);
            }
          }}
        />
        {query && (
          <button
            type="button"
            className={styles.outlineSearchClear}
            aria-label={tx("Clear filter")}
            onClick={() => setQuery("")}
          >
            <Icon name="close" size={11} />
          </button>
        )}
      </div>

      <div className={styles.outlineList} role="list">
        {filtered.length === 0 ? (
          <div className={styles.outlineEmpty}>{tx("No matching turns")}</div>
        ) : (
          filtered.map((item) => {
            const isActive = activeRowIndex === item.rowIndex;
            const files = [...item.editedFiles, ...item.referencedFiles];
            const shownFiles = files.slice(0, 3);
            const extraFiles = files.length - shownFiles.length;
            return (
              <button
                key={item.id}
                type="button"
                role="listitem"
                className={clsx(
                  styles.outlineItem,
                  item.kind === "user" ? styles.outlineItemUser : styles.outlineItemAgent,
                  isActive && styles.outlineItemActive,
                )}
                onClick={() => {
                  setActiveRowIndex(item.rowIndex);
                  onJumpToRow(item.rowIndex);
                }}
              >
                <div className={styles.outlineItemTop}>
                  <span className={styles.outlineRole}>
                    <span
                      className={clsx(
                        styles.outlineDot,
                        item.kind === "user" ? styles.outlineDotUser : styles.outlineDotAgent,
                      )}
                    />
                    <span>{item.kind === "user" ? tx("You") : agentName}</span>
                  </span>
                  {item.timestampMs != null && (
                    <time
                      className={styles.outlineTime}
                      dateTime={new Date(item.timestampMs).toISOString()}
                      title={new Date(item.timestampMs).toLocaleString()}
                    >
                      {formatSentAt(item.timestampMs)}
                    </time>
                  )}
                </div>
                <div className={styles.outlineSummary}>{item.summary}</div>
                {(shownFiles.length > 0 || item.searchCalls > 0) && (
                  <div className={styles.outlineFiles}>
                    {shownFiles.map((file) => (
                      <FileChip key={`${file.kind}:${file.path}`} file={file} />
                    ))}
                    {extraFiles > 0 && (
                      <span
                        className={styles.outlineFileMore}
                        title={files
                          .slice(3)
                          .map((f) => f.path)
                          .join("\n")}
                      >
                        {`+${extraFiles}`}
                      </span>
                    )}
                    {shownFiles.length === 0 && item.searchCalls > 0 && (
                      <span className={clsx(styles.outlineFileChip, styles.outlineFileRead)}>
                        <Icon name="search" size={10} />
                        <span className={styles.outlineFileName}>{tx`${item.searchCalls} searches`}</span>
                      </span>
                    )}
                  </div>
                )}
              </button>
            );
          })
        )}
      </div>
    </aside>
  );
}
