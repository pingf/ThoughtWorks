import type { ConversationVectorHit } from "@/bindings";
import { usePaneHighlights } from "@/ui/paneHighlights";
import { usePaneShown } from "@/workbench/contributions";
import { useTx } from "@/platform/i18n";
import { Icon, IconButton, SearchField } from "dishui/host";
import clsx from "clsx";
import { useCallback, useEffect, useMemo, useRef, useState, type RefObject } from "react";
import styles from "../Session.module.css";
import { findRanges, isFindRangeShown } from "../conversation";
import type { ConversationRow } from "./conversationRows";
import { revealRowsAt } from "./Stream";
import { searchConversationVectors, type FindMode } from "./vectorSearch";

export interface VectorHighlightState {
  active: boolean;
  engine: "neural" | "local";
  model: string | null;
  hits: ConversationVectorHit[];
  activeIndex: number;
  activeRowIndex: number | null;
}

function scrollRangeIntoView(range: Range, stream: HTMLElement) {
  const rects = range.getClientRects();
  const r = rects.length > 0 ? rects[0]! : range.getBoundingClientRect();
  if (r.width === 0 && r.height === 0 && r.top === 0 && r.bottom === 0) return;
  const box = stream.getBoundingClientRect();
  if (r.top < box.top + 28 || r.bottom > box.bottom - 28) {
    const targetTop = Math.max(0, stream.scrollTop + r.top - box.top - box.height / 3);
    revealRowsAt(stream, targetTop);
    stream.scrollTop = targetTop;
  }
}

/**
 * Scrolls `range` into view in `stream`, opening any collapsed `<details>` or DishUI `[hidden]`
 * fold holding it. Returns `true` when an async React fold toggle was triggered.
 */
function revealRange(range: Range, stream: HTMLElement): boolean {
  let toggledAsync = false;
  const startEl =
    range.startContainer.nodeType === Node.ELEMENT_NODE
      ? (range.startContainer as Element)
      : range.startContainer.parentElement;
  for (let el = startEl; el && el !== stream; el = el.parentElement) {
    if (el instanceof HTMLDetailsElement && !el.open) {
      el.open = true;
    } else if (el instanceof HTMLElement && el.hidden && el.id) {
      const btn = stream.querySelector<HTMLElement>(`[aria-controls="${el.id.replace(/["\\]/g, "\\$&")}"]`);
      if (btn) {
        btn.click();
        toggledAsync = true;
      }
    }
  }
  if (!toggledAsync) {
    scrollRangeIntoView(range, stream);
  }
  return toggledAsync;
}

/**
 * Paints crisp visual highlight rects into `overlay` inside `.stream` so every exact match
 * (including inside `<code>`, syntax-highlighted `<pre>`, and WebKit composited layers) is
 * reliably highlighted without mutating conversation text nodes.
 */
function paintOverlayRects(
  overlay: HTMLElement | null,
  stream: HTMLElement,
  visibleRanges: Range[],
  currentRange: Range | null,
) {
  if (!overlay) return;
  if (!visibleRanges.length) {
    if (overlay.childElementCount > 0) overlay.replaceChildren();
    return;
  }
  const streamRect = stream.getBoundingClientRect();
  const overlayRect = overlay.getBoundingClientRect();
  if (streamRect.width <= 0 || streamRect.height <= 0) {
    if (overlay.childElementCount > 0) overlay.replaceChildren();
    return;
  }
  const minY = streamRect.top - 4;
  const maxY = streamRect.bottom + 4;
  const frag = document.createDocumentFragment();

  for (const range of visibleRanges) {
    const isCurrent = range === currentRange;
    const rects = range.getClientRects();
    for (let i = 0; i < rects.length; i++) {
      const rect = rects[i]!;
      if (rect.width < 0.5 || rect.height < 0.5) continue;
      if (rect.bottom < minY || rect.top > maxY) continue;
      const mark = document.createElement("div");
      mark.className = (isCurrent ? styles.findOverlayCurrent : styles.findOverlayMatch) ?? "";
      const top = rect.top - overlayRect.top;
      const left = rect.left - overlayRect.left;
      mark.style.transform = `translate3d(${left.toFixed(1)}px, ${top.toFixed(1)}px, 0)`;
      mark.style.width = `${rect.width.toFixed(1)}px`;
      mark.style.height = `${rect.height.toFixed(1)}px`;
      frag.appendChild(mark);
    }
  }
  overlay.replaceChildren(frag);
}

/** Find in Conversation: exact & vector semantic matching, Enter / ⇧Enter step through hits. */
export function FindBar({
  streamRef,
  overlayRef,
  rows,
  focus,
  onClose,
  onBeforeNavigate,
  onJumpToRow,
  onVectorStateChange,
  vectorJumpRequest,
}: {
  streamRef: RefObject<HTMLDivElement | null>;
  overlayRef: RefObject<HTMLDivElement | null>;
  rows: readonly ConversationRow[];
  focus: number;
  onClose: () => void;
  onBeforeNavigate?: () => void;
  onJumpToRow?: (rowIndex: number) => void;
  onVectorStateChange?: (state: VectorHighlightState) => void;
  /** External selection of a vector hit (e.g. clicking a match badge on a row). */
  vectorJumpRequest?: { rowIndex: number; seq: number } | null;
}) {
  const tx = useTx();
  const visible = usePaneShown();
  const setPaneHighlights = usePaneHighlights();
  const input = useRef<HTMLInputElement>(null);
  const [mode, setMode] = useState<FindMode>("exact");
  const [query, setQuery] = useState("");
  const [ranges, setRanges] = useState<Range[]>([]);
  const [current, setCurrent] = useState(0);
  const [shown, setShown] = useState(0);

  // Vector mode state.
  const [vectorBusy, setVectorBusy] = useState(false);
  const [vectorEngine, setVectorEngine] = useState<"neural" | "local">("local");
  const [vectorModel, setVectorModel] = useState<string | null>(null);
  const [vectorHits, setVectorHits] = useState<ConversationVectorHit[]>([]);
  const [vectorIndex, setVectorIndex] = useState(0);
  const vectorReqId = useRef(0);

  useEffect(() => {
    input.current?.focus();
    input.current?.select();
  }, [focus]);

  const trimmedQuery = query.trim();

  // Exact mode: collect matching DOM ranges as the conversation streams or folds toggle.
  useEffect(() => {
    const stream = streamRef.current;
    if (!stream || !visible || mode !== "exact" || !trimmedQuery) {
      setRanges([]);
      return;
    }
    let frame = 0;
    const update = () => {
      cancelAnimationFrame(frame);
      frame = requestAnimationFrame(() => {
        setRanges(findRanges(stream, trimmedQuery));
        setShown((n) => n + 1);
      });
    };
    update();
    const observer = new MutationObserver((records) => {
      const overlay = overlayRef.current;
      if (overlay && records.every((rec) => overlay.contains(rec.target))) return;
      update();
    });
    observer.observe(stream, {
      subtree: true,
      childList: true,
      characterData: true,
      attributes: true,
      attributeFilter: ["hidden", "open"],
    });
    return () => {
      cancelAnimationFrame(frame);
      observer.disconnect();
    };
  }, [trimmedQuery, mode, streamRef, overlayRef, visible]);

  // Native `<details>` toggle events don't always trigger characterData/childList mutations.
  useEffect(() => {
    const stream = streamRef.current;
    if (!stream || !visible) return;
    const toggled = () => setShown((n) => n + 1);
    stream.addEventListener("toggle", toggled, true);
    return () => stream.removeEventListener("toggle", toggled, true);
  }, [streamRef, visible]);

  const activeRanges = useMemo(() => (mode === "exact" && trimmedQuery ? ranges : []), [mode, trimmedQuery, ranges]);
  const exactIndex = activeRanges.length ? Math.min(current, activeRanges.length - 1) : -1;

  // Paint both native CSS.highlights (scoped per pane) and the WebKit-safe visual overlay layer.
  const syncExactVisuals = useCallback(() => {
    const stream = streamRef.current;
    const overlay = overlayRef.current;
    if (!stream) return;
    if (!visible || mode !== "exact" || !activeRanges.length) {
      setPaneHighlights("agent-find", stream, []);
      setPaneHighlights("agent-find-current", stream, []);
      if (overlay && overlay.childElementCount > 0) overlay.replaceChildren();
      return;
    }
    const visibleRanges = activeRanges.filter((r) => isFindRangeShown(r, stream));
    const activeRange = exactIndex >= 0 ? activeRanges[exactIndex]! : null;
    const shownCurrent = activeRange && isFindRangeShown(activeRange, stream) ? activeRange : null;
    setPaneHighlights("agent-find", stream, visibleRanges);
    setPaneHighlights("agent-find-current", stream, shownCurrent ? [shownCurrent] : []);
    paintOverlayRects(overlay, stream, visibleRanges, shownCurrent);
  }, [activeRanges, exactIndex, mode, overlayRef, streamRef, visible, setPaneHighlights]);

  useEffect(() => {
    syncExactVisuals();
  }, [syncExactVisuals, shown]);

  // Keep overlay aligned during scroll & resize.
  useEffect(() => {
    const stream = streamRef.current;
    if (!stream || !visible || mode !== "exact" || !activeRanges.length) return;
    let raf = 0;
    const schedule = () => {
      cancelAnimationFrame(raf);
      raf = requestAnimationFrame(syncExactVisuals);
    };
    stream.addEventListener("scroll", schedule, { passive: true });
    const resize = typeof ResizeObserver !== "undefined" ? new ResizeObserver(schedule) : null;
    resize?.observe(stream);
    return () => {
      cancelAnimationFrame(raf);
      stream.removeEventListener("scroll", schedule);
      resize?.disconnect();
    };
  }, [streamRef, visible, mode, activeRanges.length, syncExactVisuals]);

  // Cleanup highlights & vector state when FindBar unmounts.
  useEffect(() => {
    const stream = streamRef.current;
    const overlay = overlayRef.current;
    return () => {
      if (stream) {
        setPaneHighlights("agent-find", stream, []);
        setPaneHighlights("agent-find-current", stream, []);
      }
      if (overlay) overlay.replaceChildren();
      onVectorStateChange?.({
        active: false,
        engine: "local",
        model: null,
        hits: [],
        activeIndex: -1,
        activeRowIndex: null,
      });
    };
  }, [streamRef, overlayRef, onVectorStateChange, setPaneHighlights]);

  // Vector mode: run semantic vector scoring (debounced) when query/rows change.
  useEffect(() => {
    if (mode !== "vector" || !trimmedQuery) return;
    const req = ++vectorReqId.current;
    const timer = window.setTimeout(() => {
      setVectorBusy(true);
      void searchConversationVectors(trimmedQuery, rows)
        .then((res) => {
          if (vectorReqId.current !== req) return;
          setVectorEngine(res.engine);
          setVectorModel(res.model);
          setVectorHits(res.hits);
          setVectorIndex(0);
          setVectorBusy(false);
          if (res.hits.length > 0) {
            onJumpToRow?.(res.hits[0]!.rowIndex);
          }
        })
        .catch(() => {
          if (vectorReqId.current !== req) return;
          setVectorHits([]);
          setVectorBusy(false);
        });
    }, 140);
    return () => window.clearTimeout(timer);
  }, [mode, trimmedQuery, rows, onJumpToRow]);

  const effectiveVectorHits = useMemo(
    () => (mode === "vector" && trimmedQuery ? vectorHits : []),
    [mode, trimmedQuery, vectorHits],
  );
  const clampedVectorIndex = effectiveVectorHits.length ? Math.min(vectorIndex, effectiveVectorHits.length - 1) : -1;
  const activeVectorHit = clampedVectorIndex >= 0 ? effectiveVectorHits[clampedVectorIndex]! : null;

  // Handle clicking a floating match badge on a row in Stream.
  const handledJumpSeq = useRef(0);
  useEffect(() => {
    if (!vectorJumpRequest || vectorJumpRequest.seq === handledJumpSeq.current) return;
    handledJumpSeq.current = vectorJumpRequest.seq;
    const idx = effectiveVectorHits.findIndex((h) => h.rowIndex === vectorJumpRequest.rowIndex);
    if (idx < 0) return;
    const frame = requestAnimationFrame(() => setVectorIndex(idx));
    return () => cancelAnimationFrame(frame);
  }, [vectorJumpRequest, effectiveVectorHits]);

  // Publish vector highlight state to Stream.
  useEffect(() => {
    onVectorStateChange?.({
      active: mode === "vector" && trimmedQuery.length > 0,
      engine: vectorEngine,
      model: vectorModel,
      hits: effectiveVectorHits,
      activeIndex: clampedVectorIndex,
      activeRowIndex: activeVectorHit?.rowIndex ?? null,
    });
  }, [
    mode,
    trimmedQuery,
    vectorEngine,
    vectorModel,
    effectiveVectorHits,
    clampedVectorIndex,
    activeVectorHit,
    onVectorStateChange,
  ]);

  const stepExact = (dir: 1 | -1) => {
    const stream = streamRef.current;
    if (!activeRanges.length || !stream) return;
    const next = (exactIndex + dir + activeRanges.length) % activeRanges.length;
    setCurrent(next);
    onBeforeNavigate?.();
    const target = activeRanges[next]!;
    const asyncFold = revealRange(target, stream);
    if (asyncFold) {
      requestAnimationFrame(() => {
        requestAnimationFrame(() => {
          scrollRangeIntoView(target, stream);
          setShown((n) => n + 1);
        });
      });
    } else {
      setShown((n) => n + 1);
    }
  };

  const stepVector = (dir: 1 | -1) => {
    if (!effectiveVectorHits.length) return;
    const next = (clampedVectorIndex + dir + effectiveVectorHits.length) % effectiveVectorHits.length;
    setVectorIndex(next);
    onJumpToRow?.(effectiveVectorHits[next]!.rowIndex);
  };

  const step = (dir: 1 | -1) => {
    if (mode === "vector") stepVector(dir);
    else stepExact(dir);
  };

  const close = () => {
    onClose();
    streamRef.current?.focus();
  };

  const switchMode = (nextMode: FindMode) => {
    if (nextMode === mode) return;
    vectorReqId.current++;
    setMode(nextMode);
    setCurrent(0);
    setVectorIndex(0);
    if (nextMode === "exact") {
      setVectorBusy(false);
    } else {
      const stream = streamRef.current;
      if (stream) {
        setPaneHighlights("agent-find", stream, []);
        setPaneHighlights("agent-find-current", stream, []);
      }
      overlayRef.current?.replaceChildren();
    }
    input.current?.focus();
  };

  const totalCount = mode === "vector" ? effectiveVectorHits.length : activeRanges.length;
  const activePct = activeVectorHit ? Math.round((activeVectorHit.score ?? 0) * 100) : null;

  return (
    <div className={styles.findBar} role="search">
      <div className={styles.findModeSwitch} role="group" aria-label={tx("Search match mode")}>
        <button
          type="button"
          className={clsx(styles.findModeBtn, mode === "exact" && styles.findModeBtnActive)}
          aria-pressed={mode === "exact"}
          title={tx("Exact substring match")}
          onClick={() => switchMode("exact")}
        >
          {tx("Exact")}
        </button>
        <button
          type="button"
          className={clsx(styles.findModeBtn, mode === "vector" && styles.findModeBtnActive)}
          aria-pressed={mode === "vector"}
          title={tx("Semantic vector similarity match")}
          onClick={() => switchMode("vector")}
        >
          <Icon name="toolwindow-agents" size={11} />
          <span>{tx("Vector")}</span>
        </button>
      </div>
      <SearchField
        ref={input}
        value={query}
        onChange={(v) => {
          setQuery(v);
          setCurrent(0);
          setVectorIndex(0);
        }}
        aria-label={tx("Find in Conversation")}
        placeholder={mode === "vector" ? tx("Vector search in conversation…") : tx("Find in conversation")}
        className={styles.findField}
        trailing={
          trimmedQuery ? (
            <span className={styles.findCount}>
              {mode === "vector" ? (
                vectorBusy ? (
                  tx("Matching…")
                ) : effectiveVectorHits.length ? (
                  <>
                    {`${clampedVectorIndex + 1}/${effectiveVectorHits.length}`}
                    {activePct !== null && (
                      <span className={styles.findMatchRate} title={tx("Semantic similarity score")}>
                        {` · ${activePct}%`}
                      </span>
                    )}
                  </>
                ) : (
                  tx("0 results")
                )
              ) : activeRanges.length ? (
                `${exactIndex + 1}/${activeRanges.length}`
              ) : (
                tx("0 results")
              )}
            </span>
          ) : null
        }
        onKeyDown={(e) => {
          if (e.key === "Enter") {
            e.preventDefault();
            step(e.shiftKey ? -1 : 1);
          } else if (e.key === "Escape") {
            e.preventDefault();
            e.stopPropagation();
            close();
          }
        }}
      />
      <IconButton
        icon="arrow-up"
        title={tx("Previous Occurrence")}
        size="small"
        disabled={!totalCount}
        onClick={() => step(-1)}
      />
      <IconButton
        icon="arrow-down"
        title={tx("Next Occurrence")}
        size="small"
        disabled={!totalCount}
        onClick={() => step(1)}
      />
      <IconButton icon="close" title={tx("Close")} size="small" onClick={close} />
    </div>
  );
}
