import { Button } from "dishui/core";
import { useEffect, useRef, useState, type KeyboardEvent, type PointerEvent } from "react";
import { bridge, postControl } from "./bridge";
import { GuideLayer, type GuideState } from "./GuideLayer";
import { t } from "./messages";
import styles from "./panel.module.css";

export type { GuideState as Cursor } from "./GuideLayer";

const buttonNames = ["left", "middle", "right", "back", "forward"] as const;
const modifiers = (event: { altKey: boolean; ctrlKey: boolean; metaKey: boolean; shiftKey: boolean }) =>
  Number(event.altKey) | (Number(event.ctrlKey) * 2) | (Number(event.metaKey) * 4) | (Number(event.shiftKey) * 8);

export function LiveView({
  canControl,
  showGuide,
  agentLocked,
  guide,
  onReady,
  onError,
}: {
  canControl: boolean;
  showGuide: boolean;
  agentLocked: boolean;
  guide?: GuideState;
  onReady: () => void;
  onError: (error: string) => void;
}) {
  const stage = useRef<HTMLDivElement>(null);
  const canvas = useRef<HTMLCanvasElement>(null);
  const [frame, setFrame] = useState({ width: 0, height: 0 });
  const [space, setSpace] = useState({ width: 0, height: 0 });
  const [reopen, setReopen] = useState(0);
  const [failed, setFailed] = useState(false);
  const enabled = canControl && frame.width > 0 && !failed;

  useEffect(() => {
    const node = stage.current!;
    const observer = new ResizeObserver(([entry]) => {
      if (entry) setSpace({ width: entry.contentRect.width, height: entry.contentRect.height });
    });
    observer.observe(node);
    return () => observer.disconnect();
  }, []);

  useEffect(() => {
    let active = true;
    let unsubscribe: (() => void) | void;
    const fail = () => {
      if (active) {
        setFailed(true);
        setFrame({ width: 0, height: 0 });
      }
    };
    const media = bridge?.media;
    if (!media) {
      fail();
      return;
    }
    const draw = (bitmap: ImageBitmap) => {
      try {
        if (!active || !canvas.current) return;
        const { width, height } = bitmap;
        if (!width || !height) return;
        const node = canvas.current;
        const context = node.getContext("2d", { alpha: false });
        if (!context) {
          fail();
          return;
        }
        if (node.width !== width || node.height !== height) {
          node.width = width;
          node.height = height;
        }
        context.drawImage(bitmap, 0, 0);
        setFrame((previous) => (previous.width === width && previous.height === height ? previous : { width, height }));
        setFailed(false);
      } finally {
        bitmap.close();
      }
    };
    Promise.resolve()
      .then(() => media.subscribe("live", draw))
      .then((release) => {
        if (!active) release?.();
        else {
          unsubscribe = release;
          onReady();
        }
      }, fail);
    return () => {
      active = false;
      unsubscribe?.();
    };
  }, [onReady, reopen]);

  const input = (event: object) => {
    Promise.resolve()
      .then(() => postControl({ type: "input", event }))
      .catch(() => onError(t.disconnected));
  };

  function coordinates(clientX: number, clientY: number) {
    const node = canvas.current!;
    const box = node.getBoundingClientRect();
    return {
      x: Math.max(0, Math.min(node.width - 1, ((clientX - box.left) * node.width) / box.width)),
      y: Math.max(0, Math.min(node.height - 1, ((clientY - box.top) * node.height) / box.height)),
    };
  }

  function pointer(event: PointerEvent<HTMLCanvasElement>, type: string) {
    if (!enabled) return;
    event.preventDefault();
    if (type === "mousePressed") {
      event.currentTarget.focus();
      event.currentTarget.setPointerCapture(event.pointerId);
    }
    input({
      type,
      ...coordinates(event.clientX, event.clientY),
      modifiers: modifiers(event),
      button: type === "mouseMoved" ? "none" : (buttonNames[event.button] ?? "left"),
      buttons: event.buttons,
      clickCount: type === "mouseMoved" ? 0 : 1,
    });
  }

  function key(event: KeyboardEvent<HTMLCanvasElement>, type: string) {
    if (!enabled || event.key === "Tab" || event.key === "Escape") return;
    event.preventDefault();
    event.stopPropagation();
    input({
      type,
      key: event.key,
      code: event.code,
      windowsVirtualKeyCode: event.keyCode,
      modifiers: modifiers(event),
      autoRepeat: event.repeat,
      ...(type === "keyDown" && !event.ctrlKey && !event.metaKey && !event.altKey && [...event.key].length === 1
        ? { text: event.key }
        : {}),
    });
  }

  const scale = frame.width ? Math.min(space.width / frame.width, space.height / frame.height) : 0;
  const width = frame.width * scale;
  const height = frame.height * scale;
  return (
    <div className={styles.stage} ref={stage}>
      <div className={styles.viewport} style={{ width, height }}>
        <canvas
          ref={canvas}
          aria-label={t.stream}
          aria-disabled={!enabled}
          className={styles.canvas}
          tabIndex={enabled ? 0 : -1}
          onPointerDown={(event) => pointer(event, "mousePressed")}
          onPointerUp={(event) => pointer(event, "mouseReleased")}
          onPointerCancel={(event) => pointer(event, "mouseReleased")}
          onPointerMove={(event) => pointer(event, "mouseMoved")}
          onContextMenu={(event) => event.preventDefault()}
          onWheel={(event) => {
            if (!enabled) return;
            const factor = event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? frame.height : 1;
            input({
              type: "mouseWheel",
              ...coordinates(event.clientX, event.clientY),
              modifiers: modifiers(event),
              deltaX: event.deltaX * factor,
              deltaY: event.deltaY * factor,
            });
          }}
          onKeyDown={(event) => key(event, "keyDown")}
          onKeyUp={(event) => key(event, "keyUp")}
        />
        <GuideLayer
          visible={showGuide && !failed}
          locked={agentLocked}
          guide={guide}
          scale={scale}
          width={width}
          height={height}
        />
      </div>
      {(!width || failed) && (
        <div className={styles.stageStatus} role="status">
          <span>{failed ? t.disconnected : t.waiting}</span>
          {failed && (
            <Button
              type="button"
              size="xs"
              onClick={() => {
                setFailed(false);
                setReopen((value) => value + 1);
              }}
            >
              {t.retry}
            </Button>
          )}
        </div>
      )}
    </div>
  );
}
