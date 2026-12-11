import { Button } from "dishui/host";
import { takeOverWebSession, useWebConnection } from "@/platform/webBridge";
import { T } from "@/ui";
import { Icon } from "@/ui/icons";
import styles from "./WebConnectionBanner.module.css";

/** Non-intrusive banner shown in browser mode while reconnecting or superseded by another tab. */
export function WebConnectionBanner() {
  const active = useWebConnection((s) => s.active);
  const status = useWebConnection((s) => s.status);
  if (!active || (status !== "reconnecting" && status !== "superseded")) return null;
  if (status === "superseded") {
    return (
      <div className={styles.banner} role="status" aria-live="polite" data-web-superseded="">
        <Icon name="warning" size={14} className={styles.icon} />
        <span>
          <T>This ThoughtWorks session is open in another browser tab.</T>
        </span>
        <Button variant="ghost" size="small" className={styles.action} onClick={() => takeOverWebSession()}>
          <T>Take Over</T>
        </Button>
      </div>
    );
  }
  return (
    <div className={styles.banner} role="status" aria-live="polite" data-web-reconnecting="">
      <Icon name="warning" size={14} className={styles.icon} />
      <span>
        <T>Connection to ThoughtWorks server lost. Reconnecting…</T>
      </span>
    </div>
  );
}
