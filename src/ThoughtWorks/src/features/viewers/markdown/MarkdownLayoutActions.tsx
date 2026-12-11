import { useRef, useState } from "react";
import { IconButton, Menu, type MenuItem } from "dishui/host";
import { tx } from "@/platform/i18n";
import {
  DEFAULT_SPLIT,
  PREVIEW_MAX_WIDTHS,
  modeOf,
  setMarkdownSplit,
  setPreviewMaxWidth,
  useMarkdownLayout,
  useMarkdownModes,
} from "./modes";
import styles from "./Markdown.module.css";

function widthLabel(width: number | null): string {
  return width === null ? tx("Fill Pane") : tx`${width} px`;
}

export function MarkdownLayoutActions({ tabId }: { path: string; tabId: string }) {
  const mode = useMarkdownModes((s) => modeOf(s, tabId));
  const maxWidth = useMarkdownLayout((s) => s.maxWidth);
  const [menu, setMenu] = useState(false);
  const widthButton = useRef<HTMLButtonElement>(null);
  const items: MenuItem[] = [
    { kind: "header", label: "Preview Text Width" },
    ...PREVIEW_MAX_WIDTHS.map((w): MenuItem => ({
      label: widthLabel(w),
      verbatim: w !== null,
      checked: w === maxWidth,
      run: () => setPreviewMaxWidth(w),
    })),
    { kind: "separator" },
    { label: "Reset Editor and Preview Split", run: () => setMarkdownSplit(DEFAULT_SPLIT) },
  ];
  return (
    <div className={styles.layoutActions} role="toolbar" aria-label={tx("Markdown editor layout")}>
      <IconButton
        icon="editor-only"
        size="small"
        action="markdown.editorOnly"
        actionArg={tabId}
        pressed={mode === "editor"}
      />
      <IconButton
        icon="editor-preview"
        size="small"
        action="markdown.editorAndPreview"
        actionArg={tabId}
        pressed={mode === "split"}
      />
      <IconButton
        icon="preview-only"
        size="small"
        action="markdown.previewOnly"
        actionArg={tabId}
        pressed={mode === "preview"}
      />
      {mode !== "editor" && (
        <IconButton
          ref={widthButton}
          icon="more"
          size="small"
          title="Preview Options"
          aria-haspopup="menu"
          aria-expanded={menu}
          onClick={() => setMenu((v) => !v)}
        />
      )}
      <Menu
        open={menu}
        onClose={() => setMenu(false)}
        anchor={widthButton}
        items={items}
        placement="bottom-end"
        aria-label="Preview Options"
      />
    </div>
  );
}
