import { useEffect } from "react";
import clsx from "clsx";
import { Button, Icon, IconButton, Select } from "dishui/host";
import { useEditorRegistry } from "@/editor/api";
import { detailsKey, useDatabase } from "@/features/database/store";
import { tx } from "@/platform/i18n";
import {
  activeDbContextInfo,
  ensureActiveDbTablesLoaded,
  queryRelatedTable,
  setDbAgentContextEnabled,
  setDbAgentPreviewKey,
  unpinDbTable,
  useDbAgentContext,
} from "./dbConsoleContext";
import styles from "./DbConsoleContextBar.module.css";

/**
 * Compact bar above the Agent composer when the user has explicitly enabled Database context
 * (from the `+` menu): shows active DB/schema context, lets the user query & inspect related
 * tables (columns, foreign keys, sample rows) right inside Agent, and attaches them to the prompt.
 */
export function DbConsoleContextBar() {
  // Subscribe to editor registry + database store so the bar stays live as the user switches consoles or schemas.
  useEditorRegistry((s) => s.editors);
  useEditorRegistry((s) => s.active);
  useDatabase((s) => s.consoles);
  useDatabase((s) => s.consoleSchemas);
  useDatabase((s) => s.sources);
  useDatabase((s) => s.tables);

  const enabled = useDbAgentContext((s) => s.enabled);
  const selectedSourceId = useDbAgentContext((s) => s.selectedSourceId);
  const pinnedTables = useDbAgentContext((s) => s.pinnedTables);
  const previewKey = useDbAgentContext((s) => s.previewKey);

  const info = enabled ? activeDbContextInfo() : null;
  const sourceId = info?.sourceId;
  const schema = info?.schema;

  useEffect(() => {
    if (enabled) ensureActiveDbTablesLoaded(sourceId, schema);
  }, [enabled, sourceId, schema, selectedSourceId]);

  if (!enabled || !info) return null;

  const targetLabel = info.schema ? `${info.source.name} · ${info.schema}` : info.source.name;
  const pinnedForSource = Object.values(pinnedTables).filter((p) => p.sourceId === info.sourceId);
  const relatedNames = Array.from(
    new Set([
      ...info.referencedTables,
      ...pinnedForSource.map((p) => p.table),
      ...pinnedForSource.flatMap((p) => p.foreignKeys.map((fk) => fk.refTable)),
    ]),
  );
  const remainingTables = info.availableTables.filter(
    (t) => !relatedNames.some((r) => r.toLowerCase() === t.toLowerCase()),
  );
  const activePreview = previewKey ? pinnedTables[previewKey] : null;

  const inspectTable = (table: string) => {
    void queryRelatedTable(info.sourceId, info.schema, table, info.source.driver);
  };

  return (
    <div className={styles.bar} data-db-agent-context="">
      <div className={styles.row}>
        <button
          type="button"
          className={styles.contextToggle}
          aria-pressed={enabled}
          title={tx("Click to detach Database context")}
          onClick={() => setDbAgentContextEnabled(false)}
        >
          <Icon name="database" size={12} />
          <span>{targetLabel}</span>
          <span className={styles.meta}>({info.source.driver})</span>
          <span className={styles.meta} aria-hidden="true">
            ×
          </span>
        </button>

        {relatedNames.slice(0, 6).map((table) => {
          const key = detailsKey(info.sourceId, info.schema, table);
          const snap = pinnedTables[key];
          return (
            <button
              key={table}
              type="button"
              className={clsx(styles.tableChip, snap && styles.tableChipPinned)}
              title={tx`Query related table ${table}`}
              onClick={() => {
                if (snap && previewKey === key) setDbAgentPreviewKey(null);
                else inspectTable(table);
              }}
            >
              <Icon name="table" size={11} />
              <span>{table}</span>
              {snap?.loading && <span className={styles.meta}>…</span>}
            </button>
          );
        })}

        {remainingTables.length > 0 && (
          <Select
            variant="ghost"
            searchable={remainingTables.length > 8}
            className={styles.tableSelect}
            aria-label={tx("Query table")}
            placeholder={tx("+ Query table…")}
            value={null}
            options={remainingTables.slice(0, 80).map((t) => ({ value: t, label: t, icon: "table" }))}
            onChange={(t) => {
              if (t) inspectTable(t);
            }}
          />
        )}
      </div>

      {activePreview && (
        <div className={styles.preview} data-db-table-preview={activePreview.table}>
          <div className={styles.previewHeader}>
            <span>
              {activePreview.schema ? `${activePreview.schema}.` : ""}
              {activePreview.table}
            </span>
            <div className={styles.previewActions}>
              <Button
                variant="ghost"
                size="small"
                className={styles.previewBtn}
                onClick={() => inspectTable(activePreview.table)}
              >
                {tx("Refresh")}
              </Button>
              <Button
                variant="ghost"
                size="small"
                className={styles.previewBtn}
                onClick={() => unpinDbTable(activePreview.key)}
              >
                {tx("Remove")}
              </Button>
              <IconButton
                icon="close"
                size="small"
                iconSize={12}
                className={styles.previewBtn}
                title={tx("Close preview")}
                onClick={() => setDbAgentPreviewKey(null)}
              />
            </div>
          </div>

          {activePreview.loading && <div className={styles.meta}>{tx("Querying table…")}</div>}
          {activePreview.error && <div className={styles.error}>{activePreview.error}</div>}

          {activePreview.columns.length > 0 && (
            <div className={styles.columns}>
              {activePreview.columns.map((c) => (
                <span key={c.name} className={styles.colBadge}>
                  {c.name}: {c.type}
                  {c.primaryKey ? " PK" : ""}
                </span>
              ))}
            </div>
          )}

          {activePreview.foreignKeys.length > 0 && (
            <div className={styles.fkRow}>
              <span>{tx("Related tables:")}</span>
              {activePreview.foreignKeys.map((fk, idx) => (
                <button
                  // oxlint-disable-next-line react/no-array-index-key -- items may repeat or are positional; index is the stable identity
                  key={`${fk.refTable}-${idx}`}
                  type="button"
                  className={styles.fkBtn}
                  onClick={() => inspectTable(fk.refTable)}
                >
                  {fk.column} → {fk.refTable}({fk.refColumn})
                </button>
              ))}
            </div>
          )}

          {activePreview.sampleColumns.length > 0 && (
            <table className={styles.sampleTable}>
              <thead>
                <tr>
                  {activePreview.sampleColumns.map((col) => (
                    <th key={col}>{col}</th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {activePreview.sampleRows.length > 0 ? (
                  activePreview.sampleRows.map((row, ri) => (
                    // oxlint-disable-next-line react/no-array-index-key -- items may repeat or are positional; index is the stable identity
                    <tr key={ri}>
                      {row.map((cell, ci) => (
                        // oxlint-disable-next-line react/no-array-index-key -- items may repeat or are positional; index is the stable identity
                        <td key={ci} title={cell}>
                          {cell}
                        </td>
                      ))}
                    </tr>
                  ))
                ) : (
                  <tr>
                    <td colSpan={activePreview.sampleColumns.length}>{tx("No rows")}</td>
                  </tr>
                )}
              </tbody>
            </table>
          )}
        </div>
      )}
    </div>
  );
}
