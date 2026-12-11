/**
 * CodeMirror 6 SQL editor for the Built-in DuckDB Inspector, reusing ThoughtWorks'
 * Database panel SQL syntax highlighting (`thoughtworksHighlightStyle` + SQL mode)
 * and DataGrip-style schema-aware completion (`analyze` + `sqlCandidates`).
 */
import { useEffect, useMemo, useRef } from "react";
import {
  autocompletion,
  closeBrackets,
  closeBracketsKeymap,
  startCompletion,
  type Completion,
  type CompletionContext,
  type CompletionResult,
} from "@codemirror/autocomplete";
import { defaultKeymap, history, historyKeymap } from "@codemirror/commands";
import { bracketMatching, syntaxHighlighting, type LanguageSupport } from "@codemirror/language";
import { Compartment, EditorState, Prec } from "@codemirror/state";
import { EditorView, highlightActiveLine, keymap, lineNumbers, placeholder } from "@codemirror/view";
import type { BuiltinTableSchema } from "@/bindings";
import type { DbCompletion } from "@/platform/ipc";
import { thoughtworksHighlightStyle } from "@/editor/core/cm/highlight";
import { findLanguageDescription, loadSupport, loadedSupport } from "@/editor/core/cm/languages";
import { analyze } from "../sql/analyze";
import { shouldAutoCompleteSql, sqlCandidates, type SqlCandidate } from "../sql/complete";
import styles from "./StoreInspectorDialog.module.css";

const sqlLangDesc = findLanguageDescription("SQL", "console.sql");

/** Extra DuckDB diagnostic functions & keywords offered alongside standard SQL completions. */
const DUCKDB_EXTRA_COMPLETIONS: readonly Completion[] = [
  { label: "pragma_database_size()", type: "function", detail: "DuckDB storage & block stats", boost: 25 },
  { label: "duckdb_tables()", type: "function", detail: "DuckDB catalog tables", boost: 25 },
  { label: "duckdb_indexes()", type: "function", detail: "DuckDB catalog indexes", boost: 25 },
  { label: "duckdb_columns()", type: "function", detail: "DuckDB catalog columns", boost: 20 },
  { label: "SUMMARIZE", type: "keyword", detail: "DuckDB column summary stats", boost: 20 },
  { label: "CHECKPOINT", type: "keyword", detail: "Flush WAL to database file", boost: 15 },
  { label: "DESCRIBE", type: "keyword", detail: "Show table structure", boost: 15 },
  { label: "SHOW TABLES", type: "keyword", detail: "List tables in database", boost: 15 },
];

function toDbCompletion(schemas: readonly BuiltinTableSchema[]): DbCompletion {
  return {
    defaultSchema: "main",
    foreignKeys: [],
    tables: schemas.map((s) => ({
      schema: "main",
      name: s.table,
      kind: "table",
      columns: s.columns.map((c) => ({
        name: c.name,
        dataType: c.dataType,
        nullable: c.nullable,
        primaryKey: c.primaryKey,
        hasDefault: c.defaultValue != null,
      })),
    })),
  };
}

function mapCandidate(c: SqlCandidate): Completion {
  const detailParts = [c.tail, c.type].filter(Boolean);
  return {
    label: c.label,
    detail: detailParts.length ? detailParts.join(" · ") : undefined,
    type: c.kind === "keyword" ? "keyword" : c.kind === "function" ? "function" : c.kind === "column" ? "property" : "class",
    boost: Math.max(-99, Math.min(99, c.boost)),
    apply: c.insert ?? c.label,
  };
}

const editorTheme = EditorView.theme({
  "&": {
    backgroundColor: "var(--bg-input)",
    color: "var(--fg-strong)",
    fontFamily: "var(--font-mono, monospace)",
    fontSize: "12.5px",
    height: "100%",
  },
  ".cm-scroller": {
    overflow: "auto",
    lineHeight: "1.5",
  },
  ".cm-content": {
    caretColor: "var(--accent)",
    padding: "6px 0",
  },
  ".cm-gutters": {
    backgroundColor: "var(--bg-elev)",
    color: "var(--fg-subtle)",
    borderRight: "1px solid var(--border-popup)",
    fontSize: "11px",
  },
  ".cm-activeLine": {
    backgroundColor: "color-mix(in srgb, var(--accent) 7%, transparent)",
  },
  ".cm-activeLineGutter": {
    backgroundColor: "color-mix(in srgb, var(--accent) 10%, transparent)",
    color: "var(--fg-strong)",
  },
  "&.cm-focused .cm-selectionBackground, .cm-selectionBackground": {
    backgroundColor: "var(--bg-selected)",
  },
  ".cm-tooltip": {
    backgroundColor: "var(--bg-popup)",
    border: "1px solid var(--border-strong)",
    borderRadius: "6px",
    color: "var(--fg-strong)",
    boxShadow: "0 6px 20px color-mix(in srgb, var(--fg) 16%, transparent)",
  },
  ".cm-tooltip-autocomplete ul li": {
    padding: "3px 8px",
    fontSize: "12px",
  },
  ".cm-tooltip-autocomplete ul li[aria-selected]": {
    backgroundColor: "var(--bg-selected)",
    color: "var(--fg-strong)",
  },
  ".cm-completionDetail": {
    color: "var(--fg-muted)",
    marginLeft: "8px",
    fontStyle: "normal",
    fontSize: "11px",
  },
});

export interface StoreInspectorSqlEditorProps {
  value: string;
  onChange: (value: string) => void;
  onExecute: () => void;
  schemas: readonly BuiltinTableSchema[];
  sourceName?: string;
  placeholderText?: string;
  "aria-label"?: string;
}

export function StoreInspectorSqlEditor({
  value,
  onChange,
  onExecute,
  schemas,
  sourceName,
  placeholderText,
  "aria-label": ariaLabel,
}: StoreInspectorSqlEditorProps) {
  const hostRef = useRef<HTMLDivElement>(null);
  const viewRef = useRef<EditorView | null>(null);
  const langSlotRef = useRef<Compartment | null>(null);

  const onChangeRef = useRef(onChange);
  const onExecuteRef = useRef(onExecute);
  const model = useMemo(() => toDbCompletion(schemas), [schemas]);
  const modelRef = useRef(model);
  const sourceNameRef = useRef(sourceName);

  useEffect(() => {
    onChangeRef.current = onChange;
  }, [onChange]);
  useEffect(() => {
    onExecuteRef.current = onExecute;
  }, [onExecute]);
  useEffect(() => {
    modelRef.current = model;
  }, [model]);
  useEffect(() => {
    sourceNameRef.current = sourceName;
  }, [sourceName]);

  useEffect(() => {
    const container = hostRef.current;
    if (!container) return;

    const langSlot = new Compartment();
    langSlotRef.current = langSlot;
    const initialLang: LanguageSupport | null = loadedSupport(sqlLangDesc);

    const completionSource = (ctx: CompletionContext): CompletionResult | null => {
      const doc = ctx.state.doc.toString();
      const analysis = analyze(doc, ctx.pos, "postgres");
      if (!ctx.explicit && !shouldAutoCompleteSql(analysis)) return null;
      const candidates = sqlCandidates({
        model: modelRef.current,
        analysis,
        driver: "postgres",
        sourceName: sourceNameRef.current,
      });
      const options = candidates.map(mapCandidate);
      const typed = analysis.prefix.text.toLowerCase();
      for (const extra of DUCKDB_EXTRA_COMPLETIONS) {
        if ((!typed || extra.label.toLowerCase().startsWith(typed)) && !options.some((o) => o.label === extra.label)) {
          options.push(extra);
        }
      }
      if (!options.length) return null;
      return {
        from: analysis.prefix.from,
        options,
        validFor: /^[\p{L}\p{N}_$]*$/u,
      };
    };

    const state = EditorState.create({
      doc: value,
      extensions: [
        lineNumbers(),
        highlightActiveLine(),
        history(),
        bracketMatching(),
        closeBrackets(),
        EditorView.lineWrapping,
        editorTheme,
        syntaxHighlighting(thoughtworksHighlightStyle),
        langSlot.of(initialLang ?? []),
        autocompletion({
          override: [completionSource],
          activateOnTyping: true,
        }),
        placeholderText ? placeholder(placeholderText) : [],
        ariaLabel ? EditorView.contentAttributes.of({ "aria-label": ariaLabel }) : [],
        Prec.highest(
          keymap.of([
            {
              key: "Mod-Enter",
              run: () => {
                onExecuteRef.current();
                return true;
              },
            },
            {
              key: "Ctrl-Space",
              run: (v) => startCompletion(v),
            },
          ]),
        ),
        keymap.of([...closeBracketsKeymap, ...defaultKeymap, ...historyKeymap]),
        EditorView.updateListener.of((u) => {
          if (u.docChanged) {
            onChangeRef.current(u.state.doc.toString());
          }
        }),
      ],
    });

    const view = new EditorView({ state, parent: container });
    viewRef.current = view;

    let alive = true;
    if (sqlLangDesc && !initialLang) {
      void loadSupport(sqlLangDesc).then((support) => {
        if (alive && support && viewRef.current === view) {
          view.dispatch({ effects: langSlot.reconfigure(support) });
        }
      });
    }

    return () => {
      alive = false;
      view.destroy();
      viewRef.current = null;
    };
    // Editor is mounted once per console tab session; external value sync is handled below.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // Sync external updates (e.g. clicking a SQL snippet chip or Clear button) into CodeMirror.
  useEffect(() => {
    const view = viewRef.current;
    if (!view) return;
    const current = view.state.doc.toString();
    if (current !== value) {
      view.dispatch({
        changes: { from: 0, to: current.length, insert: value },
      });
    }
  }, [value]);

  return <div ref={hostRef} className={styles.sqlEditorHost} />;
}
