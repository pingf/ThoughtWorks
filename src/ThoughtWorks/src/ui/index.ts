export {
  type SymbolKind, type IconName, type FileIconTheme, type FolderKind,
  isSymbolIcon, ICON_NAMES, registerExternalIcons, useFileIconRevision,
  setFileIconTheme, themedFolderIconName, resolveHostIcon, iconMarkup,
  gutterIconMarkup, iconMarkupOrFallback, hasIcon, symbolLetter,
  setFileIconOverride, bumpFileIconRevision, addPathIconProvider, addFileIconProvider,
  fileIconName, folderIconName, isIconName,
} from "./icons";
export {
  CHANGES_DRAG,
  FILES_DRAG,
  REMOTE_FILES_DRAG,
  dragRequiresAlt,
  beginDrag,
  dragSession,
  dropZoneAt,
  isOutsideWindow,
  registerDropTarget,
  setDragRequiresAlt,
  startPointerDrag,
  type DragSession,
  type DropEdge,
} from "./pointerDrag";

export { fuzzyMatch, wordMatch } from "./match";
export { badgeKind } from "./symbolKind";
export { acquirePopup, isPopupOpen } from "./popupState";

export { lazyComponent, lazyWhen, prefetchLazyComponents, type LazyComponent } from "./lazy";
export { T } from "../platform/i18n/T";
export { Given } from "dishui/host";
export { selectableText, copyMenuFor, copyText, copySelectionOnKeyDown, textFieldMenuFor } from "./selectableText";
export { lockScrollbarCursor } from "./Scrollbar";
export { selectReadingPane, useSelectionBoundary, useSelectionVisibility } from "./useSelectionBoundary";
export { lockDragCursor, revealHorizontally, type DragCursor } from "dishui/host";
export { useSanitizedField } from "./useSanitizedField";
export { useFrozenWhileWindowResizes } from "./useFrozenWhileWindowResizes";
export * from "./rowSelection";
