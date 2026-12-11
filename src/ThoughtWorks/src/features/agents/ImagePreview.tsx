import type { AgentImage } from "@/bindings";
import { useTx } from "@/platform/i18n";
import clsx from "clsx";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { executeAction } from "@/platform/actions";
import { Icon, IconButton, showContextMenu } from "dishui/host";
import { copyImageAction, imageSrc, type CopyImage } from "./imageActions";
import { chipStyles } from "./ReferenceChip";
import styles from "./ImagePreview.module.css";

const VIEWPORT_PADDING = 12;

/**
 * A clicked image thumbnail as a floating card next to it, in the style of the reference chips'
 * hover cards (head: icon, name and a copy button; body: the image). Copy Image also stays on
 * the image's context menu. A pointer down outside, `Esc` or a scroll closes the card.
 */
export function ImagePreview({
  image,
  anchor,
  onClose,
}: {
  image: AgentImage | null;
  anchor: HTMLElement | null;
  onClose: () => void;
}) {
  const tx = useTx();
  /** The image just copied, if any; comparing identities, a new image is never "copied". */
  const [copied, setCopied] = useState<AgentImage | null>(null);
  const card = useRef<HTMLDivElement>(null);
  const reposition = useRef<(() => void) | null>(null);
  // The latest `onClose`: a re-render of the session passes a new one, which must not re-run
  // the effect below (it would move focus back to the card).
  const close = useRef(onClose);
  useLayoutEffect(() => {
    close.current = onClose;
  });
  useEffect(() => {
    if (!copied) return;
    const timer = setTimeout(() => setCopied(null), 2000);
    return () => clearTimeout(timer);
  }, [copied]);
  useLayoutEffect(() => {
    const el = card.current;
    if (!image || !anchor || !el) return;
    let alive = true;
    // Hide until the first placement lands so the card never flashes at (0, 0).
    el.style.opacity = "0";
    const update = () => {
      if (!alive) return;
      const a = anchor.getBoundingClientRect();
      const box = el.getBoundingClientRect();
      const pad = VIEWPORT_PADDING;
      const gap = 6;
      const vw = window.innerWidth;
      const vh = window.innerHeight;
      const clampX = (v: number) => Math.max(pad, Math.min(v, Math.max(pad, vw - box.width - pad)));
      const clampY = (v: number) => Math.max(pad, Math.min(v, Math.max(pad, vh - box.height - pad)));

      let x = clampX(a.left);
      let y: number;
      if (a.top - gap - box.height >= pad) {
        y = a.top - gap - box.height;
      } else if (a.bottom + gap + box.height <= vh - pad) {
        y = a.bottom + gap;
      } else if (a.right + gap + box.width <= vw - pad) {
        x = a.right + gap;
        y = clampY(a.top + (a.height - box.height) / 2);
      } else if (a.left - gap - box.width >= pad) {
        x = a.left - gap - box.width;
        y = clampY(a.top + (a.height - box.height) / 2);
      } else {
        const spaceAbove = a.top - pad;
        const spaceBelow = vh - pad - a.bottom;
        y = spaceAbove >= spaceBelow ? clampY(a.top - gap - box.height) : clampY(a.bottom + gap);
      }
      el.style.transform = `translate(${Math.round(x)}px, ${Math.round(y)}px)`;
      el.style.opacity = "";
    };
    reposition.current = update;
    update();
    // Re-place when the image finishes decoding or the window resizes; scroll closes the card.
    const observer = typeof ResizeObserver === "function" ? new ResizeObserver(update) : null;
    observer?.observe(el);
    observer?.observe(anchor);
    window.addEventListener("resize", update);
    return () => {
      alive = false;
      reposition.current = null;
      observer?.disconnect();
      window.removeEventListener("resize", update);
    };
  }, [image, anchor]);
  useEffect(() => {
    const el = card.current;
    if (!image || !anchor || !el) return;
    const down = (event: PointerEvent) => {
      const target = event.target as Node | null;
      if (el.contains(target) || anchor.contains(target)) return;
      close.current();
    };
    const key = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      // Only the card closes, not the composer or session behind it.
      event.preventDefault();
      event.stopPropagation();
      close.current();
    };
    // Focus moves into the card, so its Copy button is next on Tab, and back to the
    // thumbnail when the card closes while it still had focus.
    el.focus({ preventScroll: true });
    document.addEventListener("pointerdown", down, true);
    document.addEventListener("keydown", key, true);
    const scroll = () => close.current();
    document.addEventListener("scroll", scroll, true);
    return () => {
      document.removeEventListener("pointerdown", down, true);
      document.removeEventListener("keydown", key, true);
      document.removeEventListener("scroll", scroll, true);
      const active = document.activeElement;
      if (!active || active === document.body || el.contains(active)) anchor.focus({ preventScroll: true });
    };
  }, [image, anchor]);
  if (!image || !anchor) return null;
  const target: CopyImage = { image, onCopied: () => setCopied(image) };
  const isCopied = copied === image;
  const name = image.name ?? tx("Image");
  // Portaled to the body like the chips' hover cards: fixed positioning and the card's
  // z-index must not be trapped in an ancestor's stacking context and covered by content.
  return createPortal(
    <div ref={card} className={clsx(chipStyles.card, styles.popup)} role="dialog" aria-label={name} tabIndex={-1}>
      <div className={clsx(chipStyles.cardHead, styles.head)}>
        <Icon name="image" size={14} />
        <span className={chipStyles.cardPath}>{name}</span>
        <IconButton
          type="button"
          size="small"
          icon={isCopied ? "check" : "copy"}
          title={tx(isCopied ? "Copied" : "Copy Image")}
          aria-label={tx(isCopied ? "Copied" : "Copy Image")}
          onClick={() => void executeAction(copyImageAction.id, target)}
        />
      </div>
      <img
        className={styles.image}
        src={imageSrc(image)}
        alt={name}
        onLoad={() => reposition.current?.()}
        onContextMenu={(event) => {
          event.preventDefault();
          event.stopPropagation();
          showContextMenu(event, [{ kind: "action", action: copyImageAction.id, arg: target }]);
        }}
      />
    </div>,
    document.body,
  );
}
