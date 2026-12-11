import { call, commands, isTauri, onIdeEvent } from "@/platform/ipc";
import { useProject } from "@/platform/project";
import { notifications } from "@/workbench/contributions";

export interface MigrationReportItem {
  scope: string;
  source: string;
  error: string | null;
  report: {
    database?: { path: string; readOnly: boolean; recoveredFrom: string | null };
    entries: { source: string; outcome: { status?: string; reason?: string; count?: number; hash?: string } }[];
  };
}
export type MigrationReport = MigrationReportItem[];

export function migrationRows(report: MigrationReport) {
  return report.flatMap((item) => {
    const rows = item.report.entries.map(({ source, outcome }) => ({
      source, status: outcome.status ?? "Recorded", reason: outcome.reason ?? (outcome.count === undefined ? "" : `${outcome.count} records`),
    }));
    if (item.error) rows.push({ source: item.source, status: "Needs attention", reason: item.error });
    const database = item.report.database;
    if (database?.readOnly) rows.push({ source: database.path, status: "Read-only", reason: "This database has a newer schema. Upgrade ThoughtWorks before changing settings." });
    if (database?.recoveredFrom) rows.push({ source: database.path, status: "Recovered", reason: `Recovered from ${database.recoveredFrom}. Review your recent settings changes.` });
    if (database?.path === ":memory:") rows.push({ source: item.source, status: "Temporary storage", reason: "The database could not be opened. Changes will not survive restart. Check the application log and database permissions." });
    return rows;
  });
}

export function trackMigrationReport(open: () => void) {
  if (!isTauri()) return () => {};
  let live = true;
  let generation = 0;
  let previous = "";
  const refresh = async () => {
    const mine = ++generation;
    try {
      const raw = await call(commands.settingsMigrationReport());
      if (!live || mine !== generation || raw === previous) return;
      previous = raw;
      const rows = migrationRows(JSON.parse(raw) as MigrationReport);
      if (!rows.length) return;
      const attention = rows.some((row) => ["Needs attention", "Read-only", "Temporary storage", "failed", "error"].includes(row.status));
      notifications().notify({
        key: "settings.migration", level: attention ? "warning" : "info", sticky: attention,
        title: attention ? "Settings storage needs attention" : "Migration report available",
        body: rows.map((row) => `${row.source}: ${row.status}${row.reason ? ` — ${row.reason}` : ""}`).join("\n"),
        actions: [{ label: "Review migration report", run: open }],
      });
    } catch (error) {
      if (live && mine === generation) notifications().notify({
        key: "settings.migration", level: "error", title: "Cannot read migration report", body: String(error),
        actions: [{ label: "Open storage settings", run: open }],
      });
    }
  };
  void refresh();
  const unsubscribe = useProject.subscribe((state, previousState) => {
    if (state.project?.root !== previousState.project?.root) void refresh();
  });
  const unlisten = onIdeEvent("settingsChanged", () => void refresh());
  return () => { live = false; unsubscribe(); unlisten(); };
}
