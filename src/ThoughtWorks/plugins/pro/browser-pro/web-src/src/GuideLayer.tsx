import { useEffect, useMemo, useRef, useState } from "react";
import { t } from "./messages";
import styles from "./GuideLayer.module.css";

export interface GuideBox {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface GuideState {
  seq: number;
  clearHighlightSeq?: number;
  x?: number;
  y?: number;
  action?: string;
  phase?: "active" | "thinking" | "resting";
  box?: GuideBox;
  label?: string;
  tag?: string;
  text?: string;
  selectable?: boolean;
  durationMs?: number;
  dx?: number;
  dy?: number;
}

interface TrailDot {
  id: number;
  x: number;
  y: number;
}

interface ClickGlow {
  key: number;
  box: GuideBox;
  selectable: boolean;
  label?: string;
}

const CLICK_GLOW_MS = 3000;

function describeAction(guide: GuideState | undefined, locked: boolean, isBrainMode: boolean): string {
  if (!guide?.action) {
    if (isBrainMode) return t.guideThinking;
    return locked ? t.guideWorking : t.guideIdle;
  }
  const target = guide.label?.trim();
  const text = guide.text?.trim();
  switch (guide.action) {
    case "thinking":
      return t.guideThinking;
    case "navigate":
      return target ? `${t.guideActionNavigate} ${target}` : `${t.guideActionNavigate}…`;
    case "locate":
      return text ? `${t.guideActionLocate}「${text}」` : `${t.guideActionLocate}…`;
    case "snapshot":
      return t.guideActionSnapshot;
    case "click":
      return target ? `${t.guideActionClick}「${target}」` : `${t.guideActionClick}…`;
    case "move":
    case "hover":
      return target ? `${t.guideActionHover}「${target}」` : `${t.guideActionHover}…`;
    case "fill":
      return target ? `${t.guideActionFill}「${target}」` : `${t.guideActionFill}…`;
    case "select":
      if (text) return `${t.guideActionSelect}「${text}」`;
      return target ? `${t.guideActionSelect}「${target}」` : `${t.guideActionSelect}…`;
    case "press":
      return text ? `${t.guideActionPress} ${text}` : `${t.guideActionPress}…`;
    case "scroll":
      return t.guideActionScroll;
    case "screenshot":
      return t.guideActionScreenshot;
    case "evaluate":
      return t.guideActionEvaluate;
    case "wait_for":
      return text ? `${t.guideActionWaitFor}「${text}」` : `${t.guideActionWaitFor}…`;
    case "replay":
      if (target && text) return `${t.guideActionReplay} ${target} · ${text}`;
      return text ? `${t.guideActionReplay} · ${text}` : `${t.guideActionReplay}…`;
    default:
      if (isBrainMode) return t.guideThinking;
      return locked ? t.guideWorking : t.guideIdle;
  }
}

function clamp(value: number, min: number, max: number): number {
  return Math.max(min, Math.min(max, value));
}

export function GuideLayer({
  visible,
  locked,
  guide,
  scale,
  width,
  height,
}: {
  visible: boolean;
  locked: boolean;
  guide?: GuideState;
  scale: number;
  width: number;
  height: number;
}) {
  const targetX =
    guide && Number.isFinite(guide.x) && scale > 0
      ? clamp((guide.x as number) * scale, 8, Math.max(8, width - 8))
      : width * 0.52;
  const targetY =
    guide && Number.isFinite(guide.y) && scale > 0
      ? clamp((guide.y as number) * scale, 8, Math.max(8, height - 8))
      : height * 0.44;

  const prevPosRef = useRef<{ x: number; y: number } | null>(null);
  const trailIdRef = useRef(0);
  const lastClearSeqRef = useRef<number | undefined>(undefined);
  const [glideMs, setGlideMs] = useState(1100);
  const [moving, setMoving] = useState(false);
  const [pressing, setPressing] = useState(false);
  const [resting, setResting] = useState(true);
  const [rippleSeq, setRippleSeq] = useState<number | null>(null);
  const [trails, setTrails] = useState<TrailDot[]>([]);
  const [typedCount, setTypedCount] = useState(0);
  const [clickGlow, setClickGlow] = useState<ClickGlow | null>(null);

  const isSelect = Boolean(guide?.selectable || guide?.action === "select");
  const isClickAction = guide?.action === "click";
  const isMoveAction = guide?.action === "move";
  const isTypingAction = guide?.action === "fill" && !isSelect && Boolean(guide?.text);
  const typingChars = useMemo(
    () => (isTypingAction && guide?.text ? Array.from(guide.text) : []),
    [isTypingAction, guide?.text],
  );
  const isActivelyTyping = isTypingAction && typingChars.length > 0;
  const isReplayAction = guide?.action === "replay";
  const isBrainMode =
    !isReplayAction &&
    (guide?.action === "snapshot" ||
      guide?.action === "evaluate" ||
      guide?.action === "wait_for" ||
      guide?.action === "thinking" ||
      guide?.phase === "thinking" ||
      (locked && resting && !isActivelyTyping));

  // Smooth, slowed glide timing synchronized with backend `durationMs` + luminous motion trail.
  useEffect(() => {
    if (!visible || width <= 0 || height <= 0) return;
    const prev = prevPosRef.current;
    prevPosRef.current = { x: targetX, y: targetY };
    if (!prev) return;
    const dist = Math.hypot(targetX - prev.x, targetY - prev.y);
    if (dist < 4) return;

    const duration =
      guide?.durationMs && Number.isFinite(guide.durationMs)
        ? Math.round(clamp(guide.durationMs, 200, 2200))
        : Math.round(clamp(920 + dist * 1.15, 960, 1800));
    setGlideMs(duration);
    setMoving(true);

    const nextTrails: TrailDot[] = [0.2, 0.4, 0.6, 0.8].map((ratio) => ({
      id: ++trailIdRef.current,
      x: prev.x + (targetX - prev.x) * ratio,
      y: prev.y + (targetY - prev.y) * ratio,
    }));
    setTrails(nextTrails);

    const doneTimer = window.setTimeout(() => {
      setMoving(false);
      setTrails([]);
    }, duration + 180);
    return () => window.clearTimeout(doneTimer);
  }, [visible, targetX, targetY, width, height, guide?.durationMs]);

  // 3-second iridescent edge glow fade-out on click; cleared immediately on navigation / hard clear.
  useEffect(() => {
    if (!visible) {
      setClickGlow(null);
      return;
    }
    if (guide?.clearHighlightSeq !== undefined && guide.clearHighlightSeq !== lastClearSeqRef.current) {
      lastClearSeqRef.current = guide.clearHighlightSeq;
      setClickGlow(null);
      return;
    }
    if (!guide) return;
    if (guide.action === "click" && guide.box && guide.box.width > 0 && guide.box.height > 0) {
      const seq = guide.seq;
      setClickGlow({
        key: seq,
        box: guide.box,
        selectable: Boolean(guide.selectable),
        label: guide.label,
      });
      const fadeTimer = window.setTimeout(() => {
        setClickGlow((prev) => (prev?.key === seq ? null : prev));
      }, CLICK_GLOW_MS);
      return () => window.clearTimeout(fadeTimer);
    }
    if (guide.box && (guide.action === "fill" || guide.action === "select" || guide.action === "hover")) {
      setClickGlow(null);
    }
  }, [visible, guide]);

  // Click / select press dip + ripple pulse + resting shimmer state transition.
  useEffect(() => {
    if (!visible) {
      setPressing(false);
      return;
    }
    if (!guide || guide.phase === "resting" || guide.phase === "thinking") {
      setResting(true);
      setPressing(false);
      return;
    }
    setResting(false);
    let pressTimer: number | undefined;
    if (guide.action === "click" || guide.action === "select") {
      setRippleSeq(guide.seq);
      setPressing(true);
      pressTimer = window.setTimeout(() => setPressing(false), 520);
    } else {
      setPressing(false);
    }
    const restTimer = window.setTimeout(() => {
      setResting(true);
    }, 3000);
    return () => {
      if (pressTimer !== undefined) window.clearTimeout(pressTimer);
      window.clearTimeout(restTimer);
    };
  }, [visible, guide]);

  // Typewriter character-by-character reveal for `fill` actions.
  useEffect(() => {
    if (!visible || !isTypingAction || typingChars.length === 0) {
      setTypedCount(0);
      return;
    }
    setTypedCount(0);
    const stepMs = clamp(Math.floor(2400 / typingChars.length), 65, 120);
    let current = 0;
    const timer = window.setInterval(() => {
      current += 1;
      setTypedCount(current);
      if (current >= typingChars.length) {
        window.clearInterval(timer);
      }
    }, stepMs);
    return () => window.clearInterval(timer);
  }, [visible, isTypingAction, guide?.seq, typingChars.length]);

  if (!visible || width <= 0 || height <= 0) {
    return null;
  }

  // Click highlights use the independent 3-second fading edge glow; `move` glides cleanly before click ignites.
  const showActiveBox =
    Boolean(guide?.box) &&
    scale > 0 &&
    !isClickAction &&
    !isMoveAction &&
    !isBrainMode;

  const activeBox =
    showActiveBox && guide?.box && guide.box.width > 0 && guide.box.height > 0
      ? {
          left: clamp(guide.box.x * scale, 0, Math.max(0, width - 2)),
          top: clamp(guide.box.y * scale, 0, Math.max(0, height - 2)),
          width: clamp(guide.box.width * scale, 8, width),
          height: clamp(guide.box.height * scale, 8, height),
        }
      : null;

  const fadingClickBox =
    !activeBox && clickGlow && scale > 0
      ? {
          key: clickGlow.key,
          selectable: clickGlow.selectable,
          left: clamp(clickGlow.box.x * scale, 0, Math.max(0, width - 2)),
          top: clamp(clickGlow.box.y * scale, 0, Math.max(0, height - 2)),
          width: clamp(clickGlow.box.width * scale, 8, width),
          height: clamp(clickGlow.box.height * scale, 8, height),
        }
      : null;

  const layoutBox = activeBox ?? fadingClickBox;

  const caption = describeAction(guide, locked, isBrainMode);
  const typedPreview = typingChars.slice(0, typedCount).join("");
  const tagText = isSelect
    ? `${t.guideSelected}${guide?.text ? ` · ${guide.text}` : guide?.label ? ` · ${guide.label}` : ""}`
    : `${t.guideFocused}${guide?.label ? ` · ${guide.label}` : ""}`;

  // Place the floating pill cleanly below any focused element box so it never overlaps the box or another bubble.
  const boxBottomOffset = layoutBox ? Math.max(26, layoutBox.top + layoutBox.height - targetY + 10) : 26;
  const pillNearBottom = targetY + boxBottomOffset + 34 > height;
  const pillNearRight = targetX > width - 200;
  const pillNearLeft = targetX < 120;
  const pillStyle = pillNearBottom
    ? { bottom: layoutBox ? Math.max(28, targetY - layoutBox.top + 10) : 28 }
    : { top: boxBottomOffset };

  return (
    <div
      className={`${styles.guideLayer} ${resting ? styles.resting : styles.active} ${locked ? styles.agentActive : ""}`}
      data-layer="guide"
      data-guide-state={
        isBrainMode ? "thinking" : isActivelyTyping ? "typing" : isSelect ? "selecting" : resting ? "resting" : "active"
      }
      aria-hidden="true"
    >
      {/* Subtle iridescent ambient edge glow when agent is working or hovering */}
      <div className={styles.edgeAura} />

      {/* Click iridescent edge-glow outline that smoothly fades out over 3 seconds */}
      {fadingClickBox && (
        <div
          key={`click-glow-${fadingClickBox.key}`}
          className={`${styles.nodeHighlight} ${styles.clickEdgeGlow} ${fadingClickBox.selectable ? styles.clickEdgeSelect : ""}`}
          data-guide-highlight={fadingClickBox.selectable ? "select" : "focus"}
          data-guide-edge-fade="3s"
          style={{
            left: fadingClickBox.left,
            top: fadingClickBox.top,
            width: fadingClickBox.width,
            height: fadingClickBox.height,
          }}
        />
      )}

      {/* Active focused / selected DOM element luminous edge highlight frame */}
      {activeBox && (
        <div
          className={`${styles.nodeHighlight} ${isSelect ? styles.nodeSelect : styles.nodeFocus} ${isActivelyTyping ? styles.nodeTyping : ""}`}
          data-guide-highlight={isSelect ? "select" : "focus"}
          style={{
            left: activeBox.left,
            top: activeBox.top,
            width: activeBox.width,
            height: activeBox.height,
            transitionDuration: `${Math.min(glideMs, 1100)}ms`,
          }}
        >
          {!pillNearBottom && (
            <span className={`${styles.nodeBadge} ${activeBox.top < 28 ? styles.nodeBadgeHidden : ""}`}>
              <span className={styles.nodeBadgeDot} />
              {tagText}
            </span>
          )}
        </div>
      )}

      {/* Luminous trail echoes while cursor glides between DOM nodes */}
      {trails.map((dot, index) => (
        <span
          key={dot.id}
          className={styles.trailEcho}
          style={{
            left: dot.x,
            top: dot.y,
            animationDelay: `${index * 160}ms`,
          }}
        />
      ))}

      {/* Expanding neon ripple on click / select */}
      {rippleSeq !== null && !isBrainMode && !isMoveAction && (
        <span
          key={rippleSeq}
          className={`${styles.ripple} ${isSelect ? styles.rippleSelect : ""}`}
          style={{ left: targetX, top: targetY }}
        />
      )}

      {/* Fluorescent virtual pointer with perched mini-brain when thinking + single unified floating pill */}
      <div
        className={`${styles.pointerAnchor} ${moving ? styles.pointerMoving : ""} ${pressing ? styles.pointerPressing : ""} ${resting ? styles.pointerResting : ""}`}
        data-guide-cursor="true"
        data-guide-cursor-kind={isBrainMode ? "brain" : "pointer"}
        data-guide-pressing={pressing ? "true" : undefined}
        style={{
          transform: `translate3d(${targetX}px, ${targetY}px, 0)`,
          transitionDuration: `${glideMs}ms`,
        }}
      >
        <div className={styles.cursorCluster}>
          {isBrainMode && (
            <div className={styles.miniBrain} data-guide-mini-brain="true">
              <span className={styles.miniBrainHalo} />
              <svg className={styles.miniBrainSvg} width="20" height="20" viewBox="0 0 28 28" fill="none">
                <defs>
                  <linearGradient id="twGuideBrainGrad" x1="4" y1="4" x2="24" y2="24" gradientUnits="userSpaceOnUse">
                    <stop offset="0%" stopColor="#ff8af2" />
                    <stop offset="50%" stopColor="#c084fc" />
                    <stop offset="100%" stopColor="#38bdf8" />
                  </linearGradient>
                </defs>
                <path
                  d="M14 6.2C12.6 4.7 10.1 4.8 9 6.5C7.1 6.7 5.7 8.4 6 10.4C4.7 11.4 4.4 13.4 5.4 14.8C4.8 16.6 5.8 18.6 7.6 19.2C8.1 21.1 10.2 22.2 12.1 21.5C12.9 22.1 13.5 22.2 14 22.2M14 6.2C15.4 4.7 17.9 4.8 19 6.5C20.9 6.7 22.3 8.4 22 10.4C23.3 11.4 23.6 13.4 22.6 14.8C23.2 16.6 22.2 18.6 20.4 19.2C19.9 21.1 17.8 22.2 15.9 21.5C15.1 22.1 14.5 22.2 14 22.2M14 6.2V22.2"
                  fill="url(#twGuideBrainGrad)"
                  fillOpacity="0.92"
                  stroke="#ffffff"
                  strokeWidth="1.7"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                />
                <path
                  d="M9.6 10.6C10.8 10.6 11.4 11.4 11.4 12.4M18.4 10.6C17.2 10.6 16.6 11.4 16.6 12.4M8.8 15.6C10.2 15.6 11.2 14.9 11.6 14M19.2 15.6C17.8 15.6 16.8 14.9 16.4 14"
                  stroke="#ffffff"
                  strokeWidth="1.35"
                  strokeLinecap="round"
                  opacity="0.94"
                />
              </svg>
              <span className={styles.thoughtDotLg} />
              <span className={styles.thoughtDotSm} />
            </div>
          )}
          <svg className={styles.pointerSvg} width="26" height="26" viewBox="0 0 26 26" fill="none">
            <defs>
              <linearGradient id="twGuideCursorGrad" x1="3" y1="2" x2="21" y2="21" gradientUnits="userSpaceOnUse">
                <stop offset="0%" stopColor="#ff8af2" />
                <stop offset="52%" stopColor="#e84cf5" />
                <stop offset="100%" stopColor="#8b5cf6" />
              </linearGradient>
            </defs>
            <path
              d="M4.2 3.2L19.6 11.4C20.5 11.9 20.4 13.2 19.4 13.5L13.1 15.2L10.3 21.1C9.8 22.1 8.4 21.9 8.1 20.8L3.4 4.4C3.2 3.6 3.6 2.9 4.2 3.2Z"
              fill="url(#twGuideCursorGrad)"
              stroke="#ffffff"
              strokeWidth="1.6"
              strokeLinejoin="round"
            />
          </svg>
        </div>

        {/* Single unified floating pill (merges typewriter stream during `fill` so two bubbles never overlap) */}
        <div
          className={`${styles.floatingPill} ${resting || locked || isBrainMode ? styles.pillShimmer : ""} ${
            isActivelyTyping ? styles.pillTyping : ""
          } ${pillNearBottom ? styles.pillAbove : ""} ${
            pillNearRight ? styles.pillAlignRight : pillNearLeft ? styles.pillAlignLeft : ""
          }`}
          style={pillStyle}
          data-guide-pill="true"
          data-guide-typewriter={isActivelyTyping ? "true" : undefined}
        >
          <span className={styles.pillIcon} aria-hidden="true">
            {isActivelyTyping ? (
              <svg width="12" height="12" viewBox="0 0 16 16" fill="none">
                <rect x="1.8" y="3.5" width="12.4" height="9" rx="1.8" stroke="currentColor" strokeWidth="1.35" />
                <path
                  d="M4.4 6.6H5.6M7.4 6.6H8.6M10.4 6.6H11.6M5 9.6H11"
                  stroke="currentColor"
                  strokeWidth="1.3"
                  strokeLinecap="round"
                />
              </svg>
            ) : (
              <svg width="12" height="12" viewBox="0 0 16 16" fill="none">
                <rect x="2" y="2.5" width="12" height="8.5" rx="2" stroke="currentColor" strokeWidth="1.4" />
                <path d="M5.5 13.5H10.5M8 11V13.5" stroke="currentColor" strokeWidth="1.4" strokeLinecap="round" />
              </svg>
            )}
          </span>
          {isActivelyTyping ? (
            <span className={styles.pillTypewriter}>
              <span className={styles.typewriterPrefix}>{t.guideTyping}</span>
              <span className={styles.typewriterText}>
                {typedPreview}
                <span className={styles.typewriterCaret} />
              </span>
            </span>
          ) : (
            <span className={styles.pillText}>{caption}</span>
          )}
        </div>
      </div>
    </div>
  );
}
