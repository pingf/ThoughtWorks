/**
 * The review group at the editor's top-right (`ReviewInEditorUtil.showReviewToolbarWithActions`
 * with `CodeReviewInEditorToolbarActionGroup`): Previous / Next Comment, then "Review Mode"
 * (a warning icon when the branch is out of sync; only the eye while review mode is off)
 * opening its menu: "Update Branch to Enable Review Mode…" (out of sync), "Disable Review
 * Mode", "Show Unresolved Comments Only", "Show All Comments".
 */
import { useRef, useState } from "react";
import { useShallow } from "zustand/react/shallow";
import clsx from "clsx";
import { tx } from "@/platform/i18n";
import { BarButton, Icon, IconButton, Menu, type MenuItem } from "dishui/host";
import type { ReviewEditor } from "./editor";
import { setEditorThreadsOption, setReviewModeEnabled, useReviewModeSettings } from "./settings";
import { updateReviewBranch, useReviewBranch } from "./state";
import styles from "./ReviewMode.module.css";

export function ReviewModeToolbar({ editor }: { editor: ReviewEditor }) {
  const { enabled, threads } = useReviewModeSettings(
    useShallow((s) => ({ enabled: s.enabled, threads: s.threads })),
  );
  const updateRequired = useReviewBranch((s) => s.updateRequired);
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLButtonElement>(null);
  const shown = enabled && !updateRequired;
  const items: MenuItem[] = [
    ...(updateRequired
      ? [
          { label: "Update Branch to Enable Review Mode…", icon: "branch", run: () => void updateReviewBranch() },
          { kind: "separator" as const },
        ]
      : []),
    { label: "Disable Review Mode", checked: !enabled, run: () => setReviewModeEnabled(false) },
    {
      label: "Show Unresolved Comments Only",
      checked: enabled && threads === "unresolved",
      run: () => {
        setReviewModeEnabled(true);
        setEditorThreadsOption("unresolved");
      },
    },
    {
      label: "Show All Comments",
      checked: enabled && threads === "all",
      run: () => {
        setReviewModeEnabled(true);
        setEditorThreadsOption("all");
      },
    },
  ];
  return (
    <div className={styles.toolbar} role="toolbar" aria-label={tx("Review Mode")}>
      {shown && (
        <>
          <IconButton
            icon="arrow-up"
            size="small"
            iconSize={14}
            className={styles.button}
            title="Previous Comment"
            onMouseDown={(e) => e.preventDefault()}
            onClick={() => void editor.gotoComment(-1)}
          />
          <IconButton
            icon="arrow-down"
            size="small"
            iconSize={14}
            className={styles.button}
            title="Next Comment"
            onMouseDown={(e) => e.preventDefault()}
            onClick={() => void editor.gotoComment(1)}
          />
        </>
      )}
      <BarButton
        ref={ref}
        variant="status"
        className={clsx(styles.button, enabled && styles.text)}
        aria-label={tx("Configure review mode")}
        aria-haspopup="menu"
        aria-expanded={open}
        data-review-mode={enabled ? (updateRequired ? "outOfSync" : "on") : "off"}
        tooltip={tx("In Review Mode, you can see review comments and proposed changes right in the editor")}
        onMouseDown={(e) => e.preventDefault()}
        onClick={() => setOpen((o) => !o)}
      >
        {enabled ? (
          <>
            {updateRequired && <Icon name="warning" size={14} className={styles.warning} />}
            {tx("Review Mode")}
          </>
        ) : (
          <Icon name="eye" size={14} />
        )}
      </BarButton>
      <Menu open={open} onClose={() => setOpen(false)} anchor={ref} items={items} placement="bottom-end" />
    </div>
  );
}
