/**
 * Title bar buttons for a merge, rebase, cherry-pick or revert that stopped, and for conflicts
 * left by anything else (IntelliJ's GitMergeRebaseWidget): Resolve and Continue green, Abort red.
 */
import { executeAction } from "@/platform/actions";
import { tx } from "@/platform/i18n";
import { IconButton } from "dishui/host";
import type { IconName } from "@/ui/icons";
import { controlLabel, controlOperation, inProgress } from "./operations";
import { useVcs } from "./store";
import styles from "./MergeRebaseWidget.module.css";

function MergeRebaseActionButton(props: {
  label: string;
  icon: IconName;
  tone: "go" | "abort";
  disabled: boolean;
  run: () => void;
}) {
  return (
    <IconButton
      icon={props.icon}
      size="large"
      iconSize={16}
      className={styles[props.tone]}
      title={props.label}
      aria-label={props.label}
      disabled={props.disabled}
      onClick={props.run}
    />
  );
}

export function MergeRebaseWidget() {
  const op = useVcs((s) => inProgress(s.branch?.operation));
  const conflicts = useVcs((s) => s.status.some((f) => f.unstaged === "conflicted"));
  const resolved = useVcs((s) => s.resolvedConflicts.size > 0);
  const busy = useVcs((s) => !!s.remoteBusy);
  if (!op && !conflicts && !resolved) return null;
  return (
    <div className={styles.widget} role="group" aria-label={tx("Merge conflicts")}>
      {(conflicts || resolved) && (
        <MergeRebaseActionButton
          label={conflicts ? tx("Resolve Conflicts…") : tx("Review Resolved Conflicts…")}
          icon={conflicts ? "resolve-continue" : "check"}
          tone="go"
          disabled={busy}
          run={() => void executeAction("vcs.resolveConflicts")}
        />
      )}
      {op && op !== "merge" && !conflicts && (
        <MergeRebaseActionButton
          label={tx(controlLabel(op, "continue"))}
          icon="resolve-continue"
          tone="go"
          disabled={busy}
          run={() => void controlOperation("continue", op)}
        />
      )}
      {op && (
        <MergeRebaseActionButton
          label={tx(controlLabel(op, "abort"))}
          icon="vcs-abort"
          tone="abort"
          disabled={busy}
          run={() => void controlOperation("abort", op)}
        />
      )}
    </div>
  );
}
