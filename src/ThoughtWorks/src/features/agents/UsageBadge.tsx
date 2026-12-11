import clsx from "clsx";
import { Badge } from "dishui/host";
import { usageLevel, type UsageLevel } from "./composerModel";
import styles from "./UsageBadge.module.css";

const LEVEL_TONE: Record<UsageLevel, "success" | "warning" | "danger"> = {
  low: "success",
  medium: "warning",
  high: "danger",
  critical: "danger",
};

const LEVEL_CLASS: Record<UsageLevel, string | undefined> = {
  low: styles.low,
  medium: styles.medium,
  high: styles.high,
  critical: styles.critical,
};

/** Compact color-coded usage/quota pill: <70% green, 70-80% yellow, 80-90% red, >90% deep crimson. */
export function UsageBadge({
  percent,
  label,
  title,
  ariaLabel,
  className,
}: {
  percent: number;
  label: string;
  title?: string;
  ariaLabel?: string;
  className?: string;
}) {
  const level = usageLevel(percent);
  return (
    <span
      className={clsx(styles.wrap, className)}
      title={title}
      aria-label={ariaLabel ?? title}
      data-usage-level={level}
    >
      <Badge tone={LEVEL_TONE[level]} className={clsx(styles.badge, LEVEL_CLASS[level])}>
        {label}
      </Badge>
    </span>
  );
}
