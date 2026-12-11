/**
 * The Services tool window hosts the service views features contribute
 * (Docker here, HTTP requests, database consoles…), one header tab each.
 */
import { useMemo } from "react";
import { Tabs } from "dishui/host";
import { useActiveServiceView, useContributions, type ServiceViewContribution } from "@/workbench/contributions";
import { DB_ADMIN_LAYOUT_ID, useActiveLayout } from "@/workbench/layouts";
import styles from "./Services.module.css";

function useServiceViews(): ServiceViewContribution[] {
  // Select the map, not a freshly sorted array: the sort then runs only when the views change,
  // not on every store update (snapshot polling, events).
  const views = useContributions((s) => s.serviceViews);
  return useMemo(() => [...views.values()].sort((a, b) => (a.order ?? 0) - (b.order ?? 0)), [views]);
}

function useVisibleViews(): ServiceViewContribution[] {
  const views = useServiceViews();
  const used = useActiveServiceView((s) => s.used);
  const isDbAdmin = useActiveLayout((s) => s.id === DB_ADMIN_LAYOUT_ID);
  return views.filter((v) => !v.onUse || used.has(v.id) || (isDbAdmin && v.id === "dbResults"));
}

function useCurrentView(): ServiceViewContribution | null {
  const views = useVisibleViews();
  const active = useActiveServiceView((s) => s.active);
  const isDbAdmin = useActiveLayout((s) => s.id === DB_ADMIN_LAYOUT_ID);
  const found = views.find((v) => v.id === active);
  if (found) return found;
  if (isDbAdmin) {
    const dbView = views.find((v) => v.id === "dbResults");
    if (dbView) return dbView;
  }
  return views[0] ?? null;
}

export function ServicesTabs() {
  const views = useVisibleViews();
  const current = useCurrentView();
  if (views.length < 2 || !current) return null;
  return (
    <Tabs
      variant="compact"
      className={styles.hostTabs}
      aria-label="Services"
      activeId={current.id}
      onSelect={(active) => useActiveServiceView.setState({ active })}
      items={views.map((v) => ({ id: v.id, label: v.title, text: v.title, icon: v.icon }))}
    />
  );
}

export function ServicesHeaderActions() {
  const Actions = useCurrentView()?.headerActions;
  return Actions ? <Actions /> : null;
}

export function ServicesHost() {
  const current = useCurrentView();
  if (!current) return null;
  const View = current.component;
  return <View key={current.id} />;
}
