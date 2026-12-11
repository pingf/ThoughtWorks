import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { EditorView } from "@codemirror/view";
import { CodeEditor, type CodeEditorHost } from "dishui/code-editor";
import { EmptyState, IconButton } from "dishui/host";
import { T } from "@/platform/i18n/T";
import { executeAction } from "@/platform/actions";
import { tx } from "@/platform/i18n";
import { observeEditorFontZoom } from "../cm/prefs";
import { editorController, useTabErrors } from "../controller";
import type { EditorSlot } from "../model/slot";
import styles from "./EditorArea.module.css";

interface FontZoom {
  view: EditorView;
  size: number;
  offset: number;
}

function FontZoomIndicator({ zoom, dismiss }: { zoom: FontZoom; dismiss: () => void }) {
  const [hovered, setHovered] = useState(false);
  const [focused, setFocused] = useState(false);

  useEffect(() => {
    if (hovered || focused) return;
    const timer = setTimeout(dismiss, 5000);
    return () => clearTimeout(timer);
  }, [zoom, hovered, focused, dismiss]);

  return (
    <div
      className={styles.fontZoomIndicator}
      role="group"
      aria-label={tx("Editor font size")}
      onPointerEnter={() => setHovered(true)}
      onPointerLeave={() => setHovered(false)}
      onFocus={() => setFocused(true)}
      onBlur={(e) => {
        if (!e.currentTarget.contains(e.relatedTarget)) setFocused(false);
      }}
      onKeyDown={(e) => {
        if (e.key !== "Escape") return;
        e.stopPropagation();
        zoom.view.focus();
        dismiss();
      }}
    >
      <span className={styles.fontZoomSize} role="status">
        {tx`Font size: ${zoom.size} px`}
      </span>
      <div className={styles.fontZoomActions}>
        <button
          type="button"
          className={styles.fontZoomReset}
          disabled={zoom.offset === 0}
          onClick={() => {
            zoom.view.focus();
            void executeAction("editor.resetFontSize");
          }}
        >
          <T>Reset Font Size</T>
        </button>
        <IconButton
          icon="settings"
          size="small"
          title="Open Editor Settings"
          action="file.settings"
          actionArg="editor.general"
          onClick={dismiss}
        />
      </div>
    </div>
  );
}

/**
 * Shows one text tab while it is visible. The view is a DishUI CodeEditor in host mode: the
 * slot keeps owning the document state, extensions (language, LSP, IDEA editing behaviour) and
 * transactions, and the view itself: CodeEditor provides the surface and asks the slot to
 * mount the view into it and to unmount it, which keeps the most recent views for reuse.
 */
export function TextEditorHost({ tabId }: { tabId: string }) {
  const ctrl = editorController();
  const [slot, setSlot] = useState<EditorSlot | null>(() => ctrl.slotFor(tabId));
  const error = useTabErrors((s) => s[tabId]);

  useEffect(() => {
    if (slot && !slot.disposed) return;
    let live = true;
    void ctrl.ensureSlot(tabId).then((s) => {
      if (live && s) setSlot(s);
    });
    return () => {
      live = false;
    };
  }, [ctrl, tabId, slot]);

  if (error)
    return (
      <div className={styles.host}>
        <EmptyState icon="warning" title="Cannot open file">
          {error}
        </EmptyState>
      </div>
    );
  if (!slot || slot.disposed) return <div className={styles.host} data-editor-host="" aria-busy />;
  return <SlotEditor key={tabId} slot={slot} />;
}

function SlotEditor({ slot }: { slot: EditorSlot }) {
  const ctrl = editorController();
  const [zoom, setZoom] = useState<FontZoom | null>(null);
  const dismiss = useCallback(() => setZoom(null), []);
  const unsubscribeZoomRef = useRef<(() => void) | null>(null);
  // Read once per mount: CodeEditor only consumes `host` when it creates the view.
  const host = useMemo<CodeEditorHost>(() => {
    const { state, mount, unmount } = slot.viewHost();
    return {
      state,
      mount: (parent) => {
        const view = mount(parent);
        unsubscribeZoomRef.current?.();
        unsubscribeZoomRef.current = observeEditorFontZoom(view, (offset) => {
          if (offset === null) return dismiss();
          const size = parseFloat(getComputedStyle(view.contentDOM).fontSize);
          if (Number.isFinite(size)) setZoom({ view, size, offset });
        });
        return view;
      },
      unmount: () => {
        unsubscribeZoomRef.current?.();
        unsubscribeZoomRef.current = null;
        unmount();
      },
      onViewCreated: () => ctrl.onMounted(slot),
    };
  }, [ctrl, slot, dismiss]);
  return (
    <div className={styles.host} data-editor-host="">
      <CodeEditor host={host} height="100%" bordered={false} className={styles.codeEditor} />
      {zoom && zoom.view === slot.view && <FontZoomIndicator zoom={zoom} dismiss={dismiss} />}
    </div>
  );
}
