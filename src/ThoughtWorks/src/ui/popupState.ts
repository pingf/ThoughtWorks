/**
 * The IDE side of DishUI's shared layer stack. IDE popups and dialogs, DishUI
 * `Menu` / `Popover` / `Modal` all push onto the same stack: only the top-most
 * layer reacts to Escape, and clicks inside a layer above don't dismiss the ones
 * below. Publishes the `popupOpen` context key (open layers + anonymous holders)
 * so global bindings (e.g. Escape → focus editor) stand down while a layer owns
 * the keyboard.
 */
import { layerCount, onLayersChange, openLayer as dishuiOpenLayer, type LayerHandle } from "dishui";
import { setContext } from "@/platform/context";
import "./layers.css";

export { type LayerHandle } from "dishui";
export { dismissPopups } from "dishui/host";

const backHandlers = new Map<number, { isTop: () => boolean; back: () => void }>();

let anonymous = 0;

function publish() {
  setContext("popupOpen", isPopupOpen());
}

onLayersChange(publish);

/** `dismiss` closes the layer when a modal dialog opens over it (see `dismissPopups`). */
export function openLayer(el: () => HTMLElement | null, dismiss?: () => void, back?: () => void): LayerHandle {
  const handle = dishuiOpenLayer(el, dismiss);
  if (!back) return handle;
  backHandlers.set(handle.id, { isTop: handle.isTop, back });
  return {
    ...handle,
    release() {
      backHandlers.delete(handle.id);
      handle.release();
    },
  };
}

/** Marks a keyboard-owning UI without a DOM layer (e.g. inline speed search). */
export function acquirePopup(): () => void {
  anonymous++;
  publish();
  let released = false;
  return () => {
    if (released) return;
    released = true;
    anonymous = Math.max(0, anonymous - 1);
    publish();
  };
}

/**
 * Calls `fn` when the app window is deactivated (IDEA cancels popups then).
 * Focus moving into one of our own frames also blurs the window: ignored.
 */
export function onWindowDeactivate(fn: () => void, target: Window = window): () => void {
  let timer: ReturnType<typeof setTimeout> | undefined;
  const onBlur = () => {
    clearTimeout(timer);
    timer = setTimeout(() => {
      if (!target.document.hasFocus()) fn();
    }, 0);
  };
  target.addEventListener("blur", onBlur);
  return () => {
    clearTimeout(timer);
    target.removeEventListener("blur", onBlur);
  };
}

export function isPopupOpen(): boolean {
  return layerCount() + anonymous > 0;
}

/** Android Back belongs to the top layer before the mobile workbench. */
export function backFromPopup(): boolean {
  if (!isPopupOpen()) return false;
  let back: (() => void) | undefined;
  for (const entry of backHandlers.values()) {
    if (entry.isTop()) {
      back = entry.back;
      break;
    }
  }
  if (back) back();
  else {
    (document.activeElement ?? document.body).dispatchEvent(
      new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }),
    );
  }
  return true;
}

export const FOCUSABLE =
  'button:not([disabled]), [href], input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])';

/** Keeps Tab focus cycling inside `root`. Returns true when it handled the key. */
export function trapTab(e: KeyboardEvent, root: HTMLElement): boolean {
  const items = [...root.querySelectorAll<HTMLElement>(FOCUSABLE)].filter((el) => el.tabIndex >= 0);
  if (!items.length) return false;
  const first = items[0]!,
    last = items[items.length - 1]!;
  const active = document.activeElement;
  if (e.shiftKey && (active === first || !root.contains(active))) {
    e.preventDefault();
    last.focus();
    return true;
  }
  if (!e.shiftKey && (active === last || !root.contains(active))) {
    e.preventDefault();
    first.focus();
    return true;
  }
  return false;
}
