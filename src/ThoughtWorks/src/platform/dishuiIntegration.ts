/** Application services consumed by DishUI's host contracts. No UI wrappers live here. */
import { configureHostAdapter } from "dishui/host";
import { persistentState } from "@/platform/persistentState";
import {
  actionToggled,
  executeAction,
  executeActionFrom,
  getAction,
  isActionEnabled,
  isActionVisible,
  useActions,
  useRunningActions,
} from "./actions";
import { getContext, setContext, useContextKeys, type ContextKeys } from "./context";
import { tx, useI18n, VerbatimTextContext } from "./i18n";
import {
  formatBinding,
  primaryKeyBinding,
  registerKeyClaim,
  shortcutLabel,
  suspendKeyboardDispatch,
  useKeymap,
} from "./keymap";
import { usePlatform } from "./platformInfo";
import { resolveHostIcon, symbolLetter, useFileIconRevision } from "../ui/icons";
import { compactRowHeight, useCompactMode } from "../ui/density";
import { useIconRowHeight } from "../ui/iconAppearance";
import { acquirePopup } from "../ui/popupState";
import { dragRequiresAlt, dragSession, registerDropTarget, startPointerDrag } from "../ui/pointerDrag";
import { isVirtualUri } from "./virtualDocs";
import appIcon from "../../src-tauri/icons/128x128.png";
import { selectableText, copySelectionOnKeyDown } from "../ui/selectableText";

const dispose = configureHostAdapter({
  appIcon,
  storage: persistentState,
  verbatimTextContext: VerbatimTextContext,
  isVirtualUri,
  registerDropTarget,
  startPointerDrag,
  translate: tx,
  platform: () => usePlatform.getState().os,
  getAction: (id, arg, context) => {
    const action = getAction(id);
    if (!action) return undefined;
    const ctx = context ? ({ ...getContext(), ...context } as ContextKeys) : undefined;
    if (!isActionVisible(action, ctx, arg)) return undefined;
    return {
      title: action.title,
      icon: action.icon,
      enabled: isActionEnabled(action, ctx, arg),
      checked: actionToggled(action),
    };
  },
  executeAction,
  executeActionFrom,
  isActionRunning: (id) => useRunningActions.getState().running.has(id),
  shortcutLabel,
  primaryKeyBinding,
  formatBinding,
  setContext,
  acquirePopup,
  suspendKeyboardDispatch,
  registerKeyClaim,
  dragRequiresAlt,
  dragSession,
  resolveIcon: resolveHostIcon,
  symbolLetter,
  selectableText,
  copySelectionOnKeyDown,
  rowHeight: (base = 24) => useIconRowHeight.getState() ?? compactRowHeight(base, useCompactMode.getState()),
  dialogZIndex: "var(--z-dialog)",
  // macOS draws its window buttons over the page; dialogs stay out of that band.
  dialogTopInset: () => (usePlatform.getState().overlayTitleBar ? "var(--h-titlebar)" : undefined),
  subscribe: (listener) => {
    const subscriptions = [
      useI18n.subscribe(listener),
      useActions.subscribe(listener),
      useRunningActions.subscribe(listener),
      useContextKeys.subscribe(listener),
      useKeymap.subscribe(listener),
      usePlatform.subscribe(listener),
      useCompactMode.subscribe(listener),
      useIconRowHeight.subscribe(listener),
      // Plugin icon themes change what `resolveIcon` returns.
      useFileIconRevision.subscribe(listener),
    ];
    return () => subscriptions.forEach((dispose) => dispose());
  },
});

if (import.meta.hot) import.meta.hot.dispose(dispose);
