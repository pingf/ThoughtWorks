/**
 * Interactive infinite-canvas pan and zoom viewport for Swarm Graph views (Flow, Hive, Mentions).
 * Supports free pointer drag panning (plus middle-click / Space+drag over draggable nodes),
 * trackpad two-finger pan, trackpad pinch & Ctrl/Cmd+wheel cursor-anchored zoom, keyboard navigation,
 * double-click fit-to-view, and floating zoom/fit controls.
 */
import clsx from "clsx";
import { Button, IconButton } from "dishui/host";
import {
  useCallback,
  useEffect,
  useImperativeHandle,
  useLayoutEffect,
  useRef,
  useState,
  type KeyboardEvent as ReactKeyboardEvent,
  type MouseEvent as ReactMouseEvent,
  type PointerEvent as ReactPointerEvent,
  type ReactNode,
  type Ref,
} from "react";
import { fitZoom, stepZoom, wheelZoomFactor, zoomAt, zoomLabel, type View } from "@/features/viewers/imageZoom";
import { useTx } from "@/platform/i18n";
import { isMacHost } from "@/platform/keymap";
import styles from "./Swarm.module.css";

export const MIN_SWARM_GRAPH_ZOOM = 0.05;
export const MAX_SWARM_GRAPH_ZOOM = 5;
const FIT_MARGIN = 24;
const DRAG_THRESHOLD_PX = 4;
const BASE_GRID_STEP = 18;

export function clampSwarmZoom(z: number): number {
  return Math.min(MAX_SWARM_GRAPH_ZOOM, Math.max(MIN_SWARM_GRAPH_ZOOM, z));
}

export interface ContentBounds {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface SwarmGraphViewportHandle {
  fit: () => void;
  resetZoom: () => void;
  getZoom: () => number;
  markUserControlled: () => void;
}

interface GestureLikeEvent extends Event {
  scale: number;
  clientX: number;
  clientY: number;
}

function gridStepForZoom(z: number): number {
  let step = BASE_GRID_STEP * z;
  if (!Number.isFinite(step) || step <= 0) return BASE_GRID_STEP;
  while (step < 10) step *= 2;
  while (step > 40) step /= 2;
  return step;
}

export function SwarmGraphViewport({
  bounds,
  dotGrid = false,
  ariaLabel,
  extraControls,
  testId = "swarm-graph-viewport",
  onZoomChange,
  ref,
  children,
}: {
  bounds: ContentBounds;
  dotGrid?: boolean;
  ariaLabel: string;
  extraControls?: ReactNode;
  testId?: string;
  onZoomChange?: (zoom: number) => void;
  ref?: Ref<SwarmGraphViewportHandle>;
  children: ReactNode | ((view: View) => ReactNode);
}) {
  const tx = useTx();
  const viewportRef = useRef<HTMLDivElement>(null);
  const [view, setView] = useState<View>({ x: 0, y: 0, z: 1 });
  const [panning, setPanning] = useState(false);
  const [spacePressed, setSpacePressed] = useState(false);
  const viewRef = useRef(view);
  const boundsRef = useRef(bounds);
  useLayoutEffect(() => {
    viewRef.current = view;
  }, [view]);
  useLayoutEffect(() => {
    boundsRef.current = bounds;
  }, [bounds]);
  const userControlledRef = useRef(false);
  const spacePressedRef = useRef(false);
  const suppressClickRef = useRef(false);
  const panDragRef = useRef<{
    id: number;
    startX: number;
    startY: number;
    lastX: number;
    lastY: number;
    moved: boolean;
  } | null>(null);

  useEffect(() => {
    onZoomChange?.(view.z);
  }, [view.z, onZoomChange]);

  const computeFitView = useCallback((b: ContentBounds, vw: number, vh: number): View => {
    if (vw <= 0 || vh <= 0 || b.width <= 0 || b.height <= 0) {
      return { x: 0, y: 0, z: 1 };
    }
    const availW = Math.max(1, vw - FIT_MARGIN * 2);
    const availH = Math.max(1, vh - FIT_MARGIN * 2);
    const z = Math.min(1, clampSwarmZoom(fitZoom(b.width, b.height, availW, availH)));
    return {
      z,
      x: (vw - b.width * z) / 2 - b.x * z,
      y: (vh - b.height * z) / 2 - b.y * z,
    };
  }, []);

  const fit = useCallback(() => {
    const el = viewportRef.current;
    if (!el) return;
    setView(computeFitView(boundsRef.current, el.clientWidth, el.clientHeight));
  }, [computeFitView]);

  const zoomToCenter = useCallback((nextZoom: (current: number) => number) => {
    const el = viewportRef.current;
    userControlledRef.current = true;
    setView((v) => {
      const targetZ = clampSwarmZoom(nextZoom(v.z));
      if (!el || el.clientWidth <= 0 || el.clientHeight <= 0) {
        return { ...v, z: targetZ };
      }
      return zoomAt(v, targetZ, el.clientWidth / 2, el.clientHeight / 2);
    });
  }, []);

  const resetToActualSize = useCallback(() => {
    const el = viewportRef.current;
    userControlledRef.current = true;
    const b = boundsRef.current;
    if (!el || el.clientWidth <= 0 || el.clientHeight <= 0) {
      setView({ x: 0, y: 0, z: 1 });
      return;
    }
    setView({
      z: 1,
      x: (el.clientWidth - b.width) / 2 - b.x,
      y: (el.clientHeight - b.height) / 2 - b.y,
    });
  }, []);

  useImperativeHandle(
    ref,
    () => ({
      fit: () => {
        userControlledRef.current = false;
        fit();
      },
      resetZoom: resetToActualSize,
      getZoom: () => viewRef.current.z,
      markUserControlled: () => {
        userControlledRef.current = true;
      },
    }),
    [fit, resetToActualSize],
  );

  // Auto-fit when layout bounds or viewport dimensions change until the user manually navigates.
  useLayoutEffect(() => {
    const el = viewportRef.current;
    if (!el) return;
    const applyAutoFit = () => {
      if (userControlledRef.current) return;
      if (el.clientWidth <= 0 || el.clientHeight <= 0) return;
      setView(computeFitView(boundsRef.current, el.clientWidth, el.clientHeight));
    };
    applyAutoFit();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(applyAutoFit);
    observer.observe(el);
    return () => observer.disconnect();
  }, [bounds.x, bounds.y, bounds.width, bounds.height, computeFitView]);

  // Track Spacebar while hovering/focused so users can pan even over draggable cards.
  useEffect(() => {
    const isEditable = (target: EventTarget | null) =>
      target instanceof HTMLElement &&
      (target.isContentEditable || ["INPUT", "TEXTAREA", "SELECT"].includes(target.tagName));
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.code === "Space" && !e.repeat && !isEditable(e.target)) {
        spacePressedRef.current = true;
        setSpacePressed(true);
      }
    };
    const onKeyUp = (e: KeyboardEvent) => {
      if (e.code === "Space") {
        spacePressedRef.current = false;
        setSpacePressed(false);
      }
    };
    const onBlur = () => {
      spacePressedRef.current = false;
      setSpacePressed(false);
    };
    window.addEventListener("keydown", onKeyDown);
    window.addEventListener("keyup", onKeyUp);
    window.addEventListener("blur", onBlur);
    return () => {
      window.removeEventListener("keydown", onKeyDown);
      window.removeEventListener("keyup", onKeyUp);
      window.removeEventListener("blur", onBlur);
    };
  }, []);

  // Native non-passive wheel & Safari/WKWebView trackpad pinch listeners.
  useEffect(() => {
    const el = viewportRef.current;
    if (!el) return;
    let gestureLastScale: number | null = null;

    const onWheel = (e: WheelEvent) => {
      e.preventDefault();
      e.stopPropagation();
      userControlledRef.current = true;
      if (e.metaKey || e.ctrlKey) {
        if (gestureLastScale !== null) return;
        const rect = el.getBoundingClientRect();
        const factor = wheelZoomFactor(e.deltaY, e.deltaMode);
        const px = e.clientX - rect.left;
        const py = e.clientY - rect.top;
        setView((v) => zoomAt(v, clampSwarmZoom(v.z * factor), px, py));
      } else {
        setView((v) => ({ ...v, x: v.x - e.deltaX, y: v.y - e.deltaY }));
      }
    };

    const onGestureStart = (raw: Event) => {
      const e = raw as GestureLikeEvent;
      e.preventDefault();
      gestureLastScale = e.scale || 1;
      userControlledRef.current = true;
    };

    const onGestureChange = (raw: Event) => {
      const e = raw as GestureLikeEvent;
      e.preventDefault();
      if (gestureLastScale === null || !e.scale) return;
      const factor = e.scale / gestureLastScale;
      gestureLastScale = e.scale;
      const rect = el.getBoundingClientRect();
      const px = (e.clientX || rect.left + rect.width / 2) - rect.left;
      const py = (e.clientY || rect.top + rect.height / 2) - rect.top;
      setView((v) => zoomAt(v, clampSwarmZoom(v.z * factor), px, py));
    };

    const onGestureEnd = (raw: Event) => {
      raw.preventDefault();
      gestureLastScale = null;
    };

    el.addEventListener("wheel", onWheel, { passive: false });
    el.addEventListener("gesturestart", onGestureStart, { passive: false });
    el.addEventListener("gesturechange", onGestureChange, { passive: false });
    el.addEventListener("gestureend", onGestureEnd, { passive: false });
    return () => {
      el.removeEventListener("wheel", onWheel);
      el.removeEventListener("gesturestart", onGestureStart);
      el.removeEventListener("gesturechange", onGestureChange);
      el.removeEventListener("gestureend", onGestureEnd);
    };
  }, []);

  const onPointerDown = (e: ReactPointerEvent<HTMLDivElement>) => {
    const target = e.target as Element;
    if (target.closest("[data-viewport-control]")) return;
    // Ignore macOS Control+click (context menu) and right-click.
    if (e.button === 2 || (e.button === 0 && e.ctrlKey && isMacHost())) return;

    const isMiddle = e.button === 1;
    const isSpacePan = e.button === 0 && spacePressedRef.current;
    if (!isMiddle && e.button !== 0) return;

    // Let individually draggable nodes handle their own left-click drag unless Space/middle pan is active.
    if (!isMiddle && !isSpacePan && target.closest("[data-graph-draggable]")) return;

    if (isMiddle || isSpacePan) {
      e.preventDefault();
    }

    panDragRef.current = {
      id: e.pointerId,
      startX: e.clientX,
      startY: e.clientY,
      lastX: e.clientX,
      lastY: e.clientY,
      moved: isMiddle || isSpacePan,
    };

    if (isMiddle || isSpacePan) {
      userControlledRef.current = true;
      setPanning(true);
      e.currentTarget.setPointerCapture?.(e.pointerId);
    }
  };

  const onPointerMove = (e: ReactPointerEvent<HTMLDivElement>) => {
    const drag = panDragRef.current;
    if (!drag || drag.id !== e.pointerId) return;

    if (!drag.moved) {
      if (Math.hypot(e.clientX - drag.startX, e.clientY - drag.startY) < DRAG_THRESHOLD_PX) return;
      drag.moved = true;
      userControlledRef.current = true;
      setPanning(true);
      e.currentTarget.setPointerCapture?.(e.pointerId);
    }

    const dx = e.clientX - drag.lastX;
    const dy = e.clientY - drag.lastY;
    drag.lastX = e.clientX;
    drag.lastY = e.clientY;
    setView((v) => ({ ...v, x: v.x + dx, y: v.y + dy }));
  };

  const endPan = (e: ReactPointerEvent<HTMLDivElement>) => {
    const drag = panDragRef.current;
    if (!drag || drag.id !== e.pointerId) return;
    panDragRef.current = null;
    setPanning(false);
    if (e.currentTarget.hasPointerCapture?.(e.pointerId)) {
      e.currentTarget.releasePointerCapture(e.pointerId);
    }
    if (drag.moved) {
      suppressClickRef.current = true;
      window.setTimeout(() => {
        suppressClickRef.current = false;
      }, 0);
    }
  };

  const onClickCapture = (e: ReactMouseEvent<HTMLDivElement>) => {
    if (!suppressClickRef.current) return;
    suppressClickRef.current = false;
    e.preventDefault();
    e.stopPropagation();
  };

  const onDoubleClick = (e: ReactMouseEvent<HTMLDivElement>) => {
    const target = e.target as Element;
    if (target.closest("[data-viewport-control], button, a, input, select, [role='button']")) return;
    e.preventDefault();
    userControlledRef.current = false;
    fit();
  };

  const onKeyDown = (e: ReactKeyboardEvent<HTMLDivElement>) => {
    if (e.target !== e.currentTarget || e.metaKey || e.ctrlKey || e.altKey) return;
    if (e.key === "+" || e.key === "=") {
      zoomToCenter((z) => stepZoom(z, 1));
    } else if (e.key === "-") {
      zoomToCenter((z) => stepZoom(z, -1));
    } else if (e.key === "0" || e.key === "Home") {
      userControlledRef.current = false;
      fit();
    } else if (e.key === "1") {
      resetToActualSize();
    } else if (e.key === "ArrowLeft") {
      userControlledRef.current = true;
      setView((v) => ({ ...v, x: v.x + 48 }));
    } else if (e.key === "ArrowRight") {
      userControlledRef.current = true;
      setView((v) => ({ ...v, x: v.x - 48 }));
    } else if (e.key === "ArrowUp") {
      userControlledRef.current = true;
      setView((v) => ({ ...v, y: v.y + 48 }));
    } else if (e.key === "ArrowDown") {
      userControlledRef.current = true;
      setView((v) => ({ ...v, y: v.y - 48 }));
    } else {
      return;
    }
    e.preventDefault();
    e.stopPropagation();
  };

  const gridStep = gridStepForZoom(view.z);
  const dotGridStyle = dotGrid
    ? {
        backgroundSize: `${gridStep}px ${gridStep}px`,
        backgroundPosition: `${view.x}px ${view.y}px`,
      }
    : undefined;

  return (
    <div
      ref={viewportRef}
      tabIndex={0}
      role="application"
      aria-label={ariaLabel}
      data-testid={testId}
      data-panning={panning ? "true" : undefined}
      data-space-pan={spacePressed ? "true" : undefined}
      className={clsx(
        styles.viewport,
        dotGrid && styles.viewportDotGrid,
        (panning || spacePressed) && styles.viewportGrab,
        panning && styles.viewportPanning,
      )}
      style={dotGridStyle}
      onPointerDown={onPointerDown}
      onPointerMove={onPointerMove}
      onPointerUp={endPan}
      onPointerCancel={endPan}
      onLostPointerCapture={endPan}
      onClickCapture={onClickCapture}
      onDoubleClick={onDoubleClick}
      onKeyDown={onKeyDown}
    >
      <div
        className={styles.viewportStage}
        data-testid={`${testId}-stage`}
        style={{
          transform: `translate(${view.x}px, ${view.y}px) scale(${view.z})`,
        }}
      >
        {typeof children === "function" ? children(view) : children}
      </div>

      <div className={styles.flowZoomBar} data-viewport-control="true">
        <IconButton
          icon="minus"
          size="small"
          title={tx("Zoom Out")}
          aria-label={tx("Zoom Out")}
          onClick={() => zoomToCenter((z) => stepZoom(z, -1))}
        />
        <Button
          variant="ghost"
          size="small"
          className={styles.flowZoomLabel}
          title={tx("Actual Size")}
          aria-label={tx("Actual Size")}
          onClick={resetToActualSize}
        >
          <span>{zoomLabel(view.z)}</span>
        </Button>
        <IconButton
          icon="plus"
          size="small"
          title={tx("Zoom In")}
          aria-label={tx("Zoom In")}
          onClick={() => zoomToCenter((z) => stepZoom(z, 1))}
        />
        <IconButton
          icon="maximize"
          size="small"
          title={tx("Fit Content")}
          aria-label={tx("Fit Content")}
          onClick={() => {
            userControlledRef.current = false;
            fit();
          }}
        />
        {extraControls}
      </div>
    </div>
  );
}
