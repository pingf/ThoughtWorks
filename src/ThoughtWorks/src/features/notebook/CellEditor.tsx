import { useLayoutEffect, useRef } from "react";
import { Annotation, Compartment, EditorSelection, EditorState, Prec, StateEffect } from "@codemirror/state";
import {
  EditorView,
  drawSelection,
  highlightActiveLine,
  highlightSpecialChars,
  keymap,
  lineNumbers,
  tooltips,
} from "@codemirror/view";
import { defaultKeymap, indentWithTab } from "@codemirror/commands";
import { bracketMatching, indentOnInput, syntaxHighlighting } from "@codemirror/language";
import type { NotebookCellDoc } from "@/bindings";
import {
  _setFocusedCellEditor,
  adjacentEditor,
  cellEditorExtensions,
  embeddedEditorExtensions,
  externalHistory,
  focusedCellEditor,
} from "@/editor/api";
import { thoughtworksTheme } from "@/editor/core/cm/theme";
import { thoughtworksHighlightStyle } from "@/editor/core/cm/highlight";
import { selectionMarks } from "@/editor/core/cm/selectionMarks";
import { seamlessSelection } from "@/editor/core/cm/selectionLayer";
import { multiCaretMouse } from "@/editor/core/cm/multiCaret";
import { findLanguageDescription, languageInfo, loadSupport } from "@/editor/core/cm/languages";
import { HostedEditor } from "@/editor/core/view/HostedEditor";
import { effectiveIndent, indentExtension, tooltipBounds } from "@/editor/core/cm/setup";
import { lineCommentStyle } from "@/editor/core/cm/comments";
import { codeSoftWraps } from "@/editor/core/cm/prefs";
import { editorPrefs, lineCommentStyleFor } from "@/platform/editorSettings";
import { useProject } from "@/platform/project";
import type { EditorSettings } from "@/platform/ipc";
import { tx } from "@/platform/i18n";
import { setContext } from "@/platform/context";
import type { CellReveal, NotebookSession } from "./session";
import styles from "./Notebook.module.css";

const external = Annotation.define<boolean>();

/** Completion, hover, diagnostics and navigation for a code cell its language servers know. */
function languageServices(type: string, doc: NotebookCellDoc | undefined) {
  if (type !== "code" || !doc) return [];
  return cellEditorExtensions({ doc: doc.doc, path: doc.uri, language: "python", uiMode: "Python", readOnly: false });
}

/** A cell's indentation: the Python (code) or Markdown Code Style, else the editor's tab size. */
function cellIndent(settings: EditorSettings | undefined, type: string) {
  return indentExtension(effectiveIndent(settings, languageInfo(type === "code" ? "python" : "markdown")));
}

/** Created once: every `EditorView.theme` call mounts new CSS rules into the document. */
const CELL_EDITOR_THEME = EditorView.theme({
  "&.cm-editor": { height: "auto" },
  // `auto`: past either end of a long cell the wheel scrolls the notebook.
  "&.cm-editor .cm-scroller": { maxHeight: "640px", overflow: "auto", overscrollBehavior: "auto" },
});

export function CellEditor({
  session,
  id,
  source,
  type,
  frozen,
  doc,
  reveal,
}: {
  session: NotebookSession;
  id: string;
  source: string;
  type: string;
  frozen: boolean;
  doc?: NotebookCellDoc;
  /** A location to show in this cell. */
  reveal?: CellReveal | null;
}) {
  const view = useRef<EditorView | null>(null);
  const editorSettings = useProject((s) => s.settings?.editor);
  const comments = useRef(new Compartment());
  const indent = useRef(new Compartment());
  const readonly = useRef(new Compartment());
  const services = useRef(new Compartment());
  const initialSource = useRef(source);
  const initialDoc = useRef(doc);
  const language = useRef(new Compartment());
  // The view is rebuilt for another cell, session or cell type (a new `generation`).
  const generation = useGeneration(session, id, type);
  const initialState = () => {
    const configuration = [
      tooltips({ parent: document.body, tooltipSpace: tooltipBounds }),
      thoughtworksTheme,
      syntaxHighlighting(thoughtworksHighlightStyle),
      lineNumbers(),
      drawSelection(),
      selectionMarks,
      seamlessSelection(),
      multiCaretMouse,
      highlightActiveLine(),
      highlightSpecialChars(),
      bracketMatching(),
      indentOnInput(),
      indent.current.of(cellIndent(useProject.getState().settings?.editor, type)),
      Prec.highest(
        keymap.of([
          {
            key: "Mod-z",
            run: () => {
              void session.undo().catch((e) => session.report(e));
              return true;
            },
          },
          {
            key: "Mod-Shift-z",
            run: () => {
              void session.redo().catch((e) => session.report(e));
              return true;
            },
          },
          {
            key: "Mod-y",
            run: () => {
              void session.redo().catch((e) => session.report(e));
              return true;
            },
          },
        ]),
      ),
      keymap.of([indentWithTab, ...defaultKeymap]),
      externalHistory.of({
        undo: () => void session.undo().catch((e) => session.report(e)),
        redo: () => void session.redo().catch((e) => session.report(e)),
      }),
      embeddedEditorExtensions(session.path),
      comments.current.of(
        lineCommentStyle.of(
          lineCommentStyleFor(
            editorPrefs({ editor: useProject.getState().settings?.editor }),
            type === "code" ? "python" : undefined,
          ),
        ),
      ),
      language.current.of([]),
      services.current.of(languageServices(type, initialDoc.current)),
      readonly.current.of(EditorState.readOnly.of(session.getState().frozen)),
      // Cells always wrap, hanging wrapped parts at the line's indent as the editor does.
      codeSoftWraps(true, editorPrefs({ editor: useProject.getState().settings?.editor }).general.softWrapIndent),
      CELL_EDITOR_THEME,
      adjacentEditor.of((direction, col) => session.revealAdjacent(id, direction, col)),
      EditorView.contentAttributes.of({
        "aria-label": tx(type === "code" ? "Python cell source" : "Markdown cell source"),
      }),
      EditorState.transactionFilter.of((transaction) =>
        transaction.docChanged && session.getState().frozen && !transaction.annotation(external) ? [] : transaction,
      ),
      EditorView.updateListener.of((update) => {
        session.editors.set(id, update.state);
        if (update.focusChanged) {
          // The session puts the caret back here after a backend undo/redo (session.ts history).
          session.focusedCell = update.view.hasFocus ? id : null;
          // While the cell editor has focus the notebook publishes the editor context keys a
          // text tab does, and the cell's view is what editor actions resolve (@/editor/api,
          // re-read by editor/core's publishContext and the action resolvers).
          _setFocusedCellEditor(update.view.hasFocus ? update.view : null);
          setContext("textEditorActive", update.view.hasFocus);
          setContext("editorTextFocus", update.view.hasFocus);
        }
        if (update.docChanged && update.transactions.some((tr) => !tr.annotation(external))) {
          session.edit({ type: "setSource", cell: id, source: update.state.doc.toString() });
        }
      }),
    ];
    // Reconfigure saved state to replace stale view closures; retain selection.
    const saved = session.editors.get(id);
    return saved
      ? saved.update({ effects: StateEffect.reconfigure.of(configuration) }).state
      : EditorState.create({ doc: initialSource.current, extensions: configuration });
  };
  const onView = (editor: EditorView) => {
    let alive = true;
    const description = findLanguageDescription(
      type === "code" ? "Python" : "Markdown",
      type === "code" ? "cell.py" : "cell.md",
    );
    if (description)
      void loadSupport(description).then((support) => {
        if (alive && support) editor.dispatch({ effects: language.current.reconfigure(support) });
      });
    return () => {
      alive = false;
      session.editors.set(id, editor.state);
      if (session.focusedCell === id) session.focusedCell = null;
      if (focusedCellEditor() === editor) _setFocusedCellEditor(null);
      view.current = null;
      editor.destroy();
    };
  };
  useLayoutEffect(() => {
    view.current?.dispatch({ effects: indent.current.reconfigure(cellIndent(editorSettings, type)) });
  }, [editorSettings, type]);
  useLayoutEffect(() => {
    const editor = view.current;
    if (!editor) return;
    if (editor.state.doc.toString() !== source)
      editor.dispatch({
        changes: { from: 0, to: editor.state.doc.length, insert: source },
        annotations: external.of(true),
      });
    editor.dispatch({ effects: readonly.current.reconfigure(EditorState.readOnly.of(frozen)) });
  }, [source, frozen]);
  const docId = doc?.doc;
  const docUri = doc?.uri;
  useLayoutEffect(() => {
    const editor = view.current;
    if (!editor) return;
    initialDoc.current = doc;
    editor.dispatch({ effects: services.current.reconfigure(languageServices(type, doc)) });
    // eslint-disable-next-line react-hooks/exhaustive-deps -- a refetch gives the same document a new object
  }, [docId, docUri, type]);
  useLayoutEffect(() => {
    const editor = view.current;
    if (!editor || !reveal || reveal.cell !== id || !session.takeReveal(reveal)) return;
    if (reveal.selection) {
      const text = editor.state.doc;
      const line = text.line(Math.min(reveal.selection.line + 1, text.lines));
      const at = line.from + Math.min(reveal.selection.col, line.length);
      editor.dispatch({ selection: EditorSelection.cursor(at), scrollIntoView: true });
    }
    editor.focus();
  }, [reveal, id, session]);
  useLayoutEffect(() => {
    view.current?.dispatch({
      effects: comments.current.reconfigure(
        lineCommentStyle.of(
          lineCommentStyleFor(editorPrefs({ editor: editorSettings }), type === "code" ? "python" : undefined),
        ),
      ),
    });
  }, [editorSettings, type]);
  return (
    <HostedEditor
      generation={generation}
      state={initialState}
      viewRef={view}
      onView={onView}
      height="auto"
      className={styles.cellEditor}
    />
  );
}

const sessionIds = new WeakMap<object, number>();
let nextSessionId = 0;

/** A key that changes when any of the values changes (objects by identity). */
function useGeneration(session: NotebookSession, id: string, type: string): string {
  let sessionId = sessionIds.get(session);
  if (sessionId === undefined) sessionIds.set(session, (sessionId = nextSessionId++));
  return `${sessionId}\u0000${id}\u0000${type}`;
}

// No CodeMirror history extension: source and structural undo share backend history.
