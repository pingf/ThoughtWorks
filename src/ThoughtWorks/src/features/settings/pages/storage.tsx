import { useCallback, useEffect, useState } from "react";
import { Button } from "dishui/host";
import { call, commands, onIdeEvent } from "@/platform/ipc";
import { loadSettings } from "@/platform/project";
import { usePageContext } from "../components/context";
import { Section, Toggle } from "../components/Form";
import { rebaseSettings, useSettingsDialog } from "../model/staging";
import type { PageSpec } from "./spec";
import { migrationRows, type MigrationReport } from "../migrationReport";
import styles from "./Workflow.module.css";

type History = { rev: number; key: string; at: string; by: string; oldValue: unknown; newValue: unknown }[];

function StorageSettings() {
  const { scope } = usePageContext();
  const staged = useSettingsDialog(
    (s) => Object.keys(s.staged).length + Object.keys(s.stagedSecrets).length + Object.keys(s.stagedExternal).length,
  );
  const [result, setResult] = useState<{
    scope: typeof scope;
    refresh: number;
    history: History;
    snapshots: boolean;
    report: MigrationReport;
    error: string | null;
  } | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [refresh, setRefresh] = useState(0);
  const current = result?.scope === scope ? result : null;
  const loading = current?.refresh !== refresh;
  const history = current?.history ?? [];
  const snapshots = current?.snapshots ?? false;
  const report = current?.report ?? [];
  const visibleError = error ?? (loading ? null : current?.error);
  const reload = useCallback(() => {
    setError(null);
    setRefresh((n) => n + 1);
  }, []);
  useEffect(() => onIdeEvent("settingsChanged", reload), [reload]);
  useEffect(() => {
    let active = true;
    Promise.all([
      call(commands.settingsRevisions(scope)),
      call(commands.settingsCompatibilitySnapshots(scope)),
      call(commands.settingsMigrationReport()),
    ])
      .then(([revisions, enabled, raw]) => {
        if (active)
          setResult({
            scope,
            refresh,
            history: revisions,
            snapshots: enabled,
            report: JSON.parse(raw) as MigrationReport,
            error: null,
          });
      })
      .catch((e: unknown) => {
        if (active) setResult({ scope, refresh, history: [], snapshots: false, report: [], error: String(e) });
      });
    return () => {
      active = false;
    };
  }, [scope, refresh]);
  const run = async (operation: () => Promise<unknown>) => {
    setBusy(true);
    setError(null);
    try {
      await operation();
      reload();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };
  const rows = migrationRows(report);
  return (
    <div className={styles.toolsLayout} aria-busy={loading || busy}>
      <Section title="Compatibility snapshots">
        <Toggle
          label="Write read-only TOML snapshots"
          checked={snapshots}
          disabled={loading || busy || !!visibleError}
          onChange={(enabled) => void run(() => call(commands.settingsCompatibilitySnapshotsSet(scope, enabled)))}
          hint="Off by default. Writes settings.toml after saved changes. Snapshots exclude credentials and are never read as configuration. This switch takes effect immediately."
        />
      </Section>
      <Section title="Settings history">
        <p className={styles.note}>
          Undo applies immediately and preserves unrelated settings. If the same value changed later, undo the newer
          revision first.
        </p>
        {staged > 0 && <p role="status">Apply or reset pending settings before undoing a revision.</p>}
        {loading && <p role="status">Loading settings history and migration results…</p>}
        {!loading && !visibleError && !history.length && (
          <p className={styles.empty}>
            No saved changes in this scope. Change a setting and choose Apply to create a revision.
          </p>
        )}
        {history.length > 0 && (
          <div className={styles.tableBox}>
            <table className={styles.table}>
              <thead>
                <tr>
                  <th>Setting</th>
                  <th>Changed</th>
                  <th>Source</th>
                  <th>Action</th>
                </tr>
              </thead>
              <tbody>
                {history.map((revision) => (
                  <tr key={revision.rev}>
                    <td>{revision.key === "*" ? "Settings import or undo" : revision.key}</td>
                    <td>{revision.at}</td>
                    <td>{revision.by}</td>
                    <td>
                      <Button
                        disabled={loading || busy || staged > 0}
                        onClick={() =>
                          void run(async () => {
                            await call(commands.settingsUndo(scope, revision.rev));
                            await loadSettings();
                            rebaseSettings();
                          })
                        }
                      >
                        Undo revision {revision.rev}
                      </Button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </Section>
      <Section title="Migration report">
        <p className={styles.note}>
          Original files stay in legacy/ after migration. Resolve file permissions or invalid source data, then reopen
          the project or restart to retry. A newer database requires a newer application to enable writes.
        </p>
        {!loading && !visibleError && rows.length === 0 && (
          <p>No migration records or database warnings. No imported sources are assumed.</p>
        )}
        {rows.length > 0 && (
          <div className={styles.tableBox}>
            <table className={styles.table}>
              <thead>
                <tr>
                  <th>Source</th>
                  <th>Result</th>
                  <th>Details</th>
                </tr>
              </thead>
              <tbody>
                {rows.map((row, index) => (
                  // oxlint-disable-next-line react/no-array-index-key -- items may repeat or are positional; index is the stable identity
                  <tr key={`${row.source}:${index}`}>
                    <td>{row.source}</td>
                    <td>{row.status}</td>
                    <td>{row.reason}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
        <Button disabled={loading || busy} onClick={reload}>
          Refresh report
        </Button>
      </Section>
      {visibleError && (
        <p role="alert" className={styles.error}>
          {visibleError} Refresh the report after resolving the error.
        </p>
      )}
    </div>
  );
}

export const STORAGE_PAGE: PageSpec = {
  id: "settings.storage",
  title: "Settings Storage & History",
  group: "Appearance & Behavior",
  order: 90,
  projectScope: true,
  keywords: ["undo", "revision", "migration", "database", "TOML", "snapshot", "read-only"],
  component: StorageSettings,
};
