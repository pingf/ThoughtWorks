import { useCallback, useEffect, useMemo, useRef, useState, type MouseEvent } from "react";
import { RichTextEditor, type AIConfig, type RichTextEditorProps } from "dishui";
import { NoteAiClient, type IdeAgentInfo } from "./aiBridge";
import {
  computeNoteStats,
  createEmptyNote,
  exportFileName,
  exportNoteAsHtml,
  exportNoteAsMarkdown,
  parseNoteText,
  resolveNoteAiSettings,
  serializeNoteDocument,
  type NoteAiSettings,
  type NoteCommentThread,
  type NoteDocument,
} from "./document";

const SAVE_DEBOUNCE_MS = 250;

function getBridge(): ThoughtWorksBridge | null {
  return window.thoughtworks ?? window.openidea ?? null;
}

function applyTheme(theme: ThoughtWorksTheme | null) {
  if (!theme) return;
  const root = document.documentElement;
  const colorTheme = theme.colorTheme ?? null;
  if (colorTheme) root.dataset.colorTheme = colorTheme;
  else delete root.dataset.colorTheme;
  if (theme.contrast) root.dataset.contrast = theme.contrast;
  else delete root.dataset.contrast;
  const dishuiName = colorTheme?.startsWith("dishui-") ? colorTheme.slice("dishui-".length) : null;
  root.dataset.theme = dishuiName || (theme.dark ? "dark" : "light");
  root.style.colorScheme = theme.dark ? "dark" : "light";
}

export function App() {
  const [ready, setReady] = useState(false);
  const [readOnly, setReadOnly] = useState(false);
  const [fileName, setFileName] = useState("untitled.note");
  const [note, setNote] = useState<NoteDocument>(() => createEmptyNote());
  const [externalRev, setExternalRev] = useState(0);
  const [focusMode, setFocusMode] = useState(false);
  const [syncState, setSyncState] = useState<"saved" | "syncing">("saved");
  const [banner, setBanner] = useState<string | null>(null);

  const [aiPanelOpen, setAiPanelOpen] = useState(false);
  const [ideAgents, setIdeAgents] = useState<IdeAgentInfo[]>([]);
  const [defaultAgentId, setDefaultAgentId] = useState<string | null>(null);
  const [loadingAgents, setLoadingAgents] = useState(false);

  const editorRef: NonNullable<RichTextEditorProps["editorRef"]> = useRef(null);
  const aiClientRef = useRef<NoteAiClient | null>(null);
  const noteRef = useRef<NoteDocument>(note);
  const fileNameRef = useRef<string>(fileName);
  const versionRef = useRef<number>(0);
  const readOnlyRef = useRef<boolean>(false);
  const lastWrittenTextRef = useRef<string | null>(null);
  const pendingTextRef = useRef<string | null>(null);
  const saveTimerRef = useRef<number | null>(null);
  const savingRef = useRef<boolean>(false);

  const refreshAgents = useCallback(async () => {
    const client = aiClientRef.current;
    if (!client) return;
    setLoadingAgents(true);
    try {
      const result = await client.listAgents();
      setIdeAgents(result.agents);
      setDefaultAgentId(result.defaultProviderId);
    } finally {
      setLoadingAgents(false);
    }
  }, []);

  const flushPendingSave = useCallback(async () => {
    const bridge = getBridge();
    if (!bridge || readOnlyRef.current) {
      setSyncState("saved");
      return;
    }
    if (saveTimerRef.current !== null) {
      window.clearTimeout(saveTimerRef.current);
      saveTimerRef.current = null;
    }
    if (savingRef.current) return;

    while (pendingTextRef.current !== null) {
      const nextText = pendingTextRef.current;
      pendingTextRef.current = null;
      if (nextText === lastWrittenTextRef.current) {
        setSyncState("saved");
        continue;
      }

      savingRef.current = true;
      setSyncState("syncing");
      try {
        lastWrittenTextRef.current = nextText;
        const result = await bridge.document.replace(versionRef.current, nextText);
        versionRef.current = result.version;
        setSyncState("saved");
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        if (msg.includes("stale")) {
          try {
            const latest = await bridge.document.get();
            versionRef.current = latest.version;
            const retry = await bridge.document.replace(versionRef.current, nextText);
            versionRef.current = retry.version;
            setSyncState("saved");
          } catch (retryErr) {
            setBanner(
              `Failed to sync note: ${retryErr instanceof Error ? retryErr.message : String(retryErr)}`,
            );
          }
        } else {
          setBanner(`Failed to sync note: ${msg}`);
        }
      } finally {
        savingRef.current = false;
      }
    }
  }, []);

  const scheduleSave = useCallback(
    (nextDoc: NoteDocument) => {
      noteRef.current = nextDoc;
      if (readOnlyRef.current) return;
      const nextText = serializeNoteDocument(nextDoc);
      if (nextText === lastWrittenTextRef.current) return;
      pendingTextRef.current = nextText;
      setSyncState("syncing");
      setBanner(null);
      if (saveTimerRef.current !== null) {
        window.clearTimeout(saveTimerRef.current);
      }
      saveTimerRef.current = window.setTimeout(() => {
        saveTimerRef.current = null;
        void flushPendingSave();
      }, SAVE_DEBOUNCE_MS);
    },
    [flushPendingSave],
  );

  useEffect(() => {
    const bridge = getBridge();
    if (!bridge) {
      setReady(true);
      return;
    }

    applyTheme(bridge.theme);
    bridge.onThemeChange(applyTheme);

    if (!aiClientRef.current) {
      aiClientRef.current = new NoteAiClient(bridge);
    }
    void refreshAgents();

    let disposed = false;

    bridge.document
      .get()
      .then((state) => {
        if (disposed) return;
        versionRef.current = state.version;
        readOnlyRef.current = state.readOnly;
        setReadOnly(state.readOnly);
        const name = state.name || "untitled.note";
        fileNameRef.current = name;
        setFileName(name);
        lastWrittenTextRef.current = state.text;

        const parsed = parseNoteText(state.text, name);
        if (parsed.ok) {
          noteRef.current = parsed.document;
          setNote(parsed.document);
          setBanner(null);
        } else {
          const fallback = createEmptyNote(name);
          noteRef.current = fallback;
          setNote(fallback);
          setBanner(`Cannot parse .note JSON: ${parsed.error}`);
        }
        setExternalRev((r) => r + 1);
        setReady(true);
      })
      .catch((err) => {
        if (disposed) return;
        setBanner(`Failed to load note: ${err instanceof Error ? err.message : String(err)}`);
        setReady(true);
      });

    bridge.document.onChange((state) => {
      if (disposed) return;
      versionRef.current = state.version;
      if (state.text === lastWrittenTextRef.current) {
        setBanner(null);
        return;
      }
      lastWrittenTextRef.current = state.text;
      const parsed = parseNoteText(state.text, fileNameRef.current);
      if (parsed.ok) {
        noteRef.current = parsed.document;
        setNote(parsed.document);
        setExternalRev((r) => r + 1);
        setBanner(null);
      } else {
        setBanner(`Invalid .note JSON: ${parsed.error}`);
      }
    });

    const onBlur = () => {
      void flushPendingSave();
    };
    const onVisibilityChange = () => {
      if (document.visibilityState === "hidden") {
        void flushPendingSave();
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "s") {
        e.preventDefault();
        void flushPendingSave();
      } else if (e.key === "Escape") {
        setAiPanelOpen(false);
      }
    };
    window.addEventListener("blur", onBlur);
    document.addEventListener("visibilitychange", onVisibilityChange);
    window.addEventListener("keydown", onKeyDown);

    return () => {
      disposed = true;
      window.removeEventListener("blur", onBlur);
      document.removeEventListener("visibilitychange", onVisibilityChange);
      window.removeEventListener("keydown", onKeyDown);
      if (saveTimerRef.current !== null) {
        window.clearTimeout(saveTimerRef.current);
        saveTimerRef.current = null;
      }
    };
  }, [flushPendingSave, refreshAgents]);

  const aiSettings = useMemo(() => resolveNoteAiSettings(note), [note]);

  const updateAiSettings = useCallback(
    (patch: Partial<NoteAiSettings>) => {
      const current = resolveNoteAiSettings(noteRef.current);
      const nextAi: NoteAiSettings = { ...current, ...patch };
      const nextDoc: NoteDocument = { ...noteRef.current, ai: nextAi };
      setNote(nextDoc);
      scheduleSave(nextDoc);
    },
    [scheduleSave],
  );

  const handleTitleChange = useCallback(
    (nextTitle: string) => {
      const nextDoc: NoteDocument = { ...noteRef.current, title: nextTitle };
      setNote(nextDoc);
      scheduleSave(nextDoc);
    },
    [scheduleSave],
  );

  const handleContentChange = useCallback(
    (html: string) => {
      const nextDoc: NoteDocument = { ...noteRef.current, content: html };
      setNote(nextDoc);
      scheduleSave(nextDoc);
    },
    [scheduleSave],
  );

  const handleCommentsChange = useCallback(
    (threads: NoteCommentThread[]) => {
      const nextDoc: NoteDocument = { ...noteRef.current, comments: threads };
      setNote(nextDoc);
      scheduleSave(nextDoc);
    },
    [scheduleSave],
  );

  const handleExport = useCallback(
    async (format: "md" | "html") => {
      const bridge = getBridge();
      const doc = noteRef.current;
      const data = format === "md" ? exportNoteAsMarkdown(doc) : exportNoteAsHtml(doc);
      const outName = exportFileName(fileName, format);
      const filter =
        format === "md"
          ? { name: "Markdown", extensions: ["md"] }
          : { name: "HTML Document", extensions: ["html"] };

      try {
        if (bridge) {
          await bridge.saveFile({ name: outName, data, filters: [filter] });
        } else {
          const blob = new Blob([data], { type: "text/plain;charset=utf-8" });
          const url = URL.createObjectURL(blob);
          const a = document.createElement("a");
          a.href = url;
          a.download = outName;
          a.click();
          URL.revokeObjectURL(url);
        }
      } catch (err) {
        setBanner(`Export failed: ${err instanceof Error ? err.message : String(err)}`);
      }
    },
    [fileName],
  );

  const activeAgent = useMemo(() => {
    const id = aiSettings.providerId || defaultAgentId;
    if (!id) return null;
    return ideAgents.find((a) => a.id === id) ?? null;
  }, [aiSettings.providerId, defaultAgentId, ideAgents]);

  const aiConfig = useMemo<AIConfig | undefined>(() => {
    if (!aiSettings.enabled || readOnly) return undefined;
    return {
      protocol: "custom",
      systemPrompt: aiSettings.systemPrompt || undefined,
      customHandler: (params) => {
        const client = aiClientRef.current;
        if (!client) {
          async function* unavailable() {
            throw new Error("IDE agent bridge is unavailable outside ThoughtWorks IDE.");
            yield "";
          }
          return unavailable();
        }
        return client.generate(params, resolveNoteAiSettings(noteRef.current), noteRef.current.title);
      },
    };
  }, [aiSettings.enabled, aiSettings.systemPrompt, readOnly]);

  const stats = useMemo(() => computeNoteStats(note.content), [note.content]);

  const handleStageClick = useCallback((e: MouseEvent<HTMLElement>) => {
    if (aiPanelOpen) setAiPanelOpen(false);
    if (readOnlyRef.current) return;
    const target = e.target as HTMLElement | null;
    if (!target) return;
    if (
      target.closest(
        ".tiptap, .dishui-rte-toolbar, .dishui-rte-comment-panel, .dishui-rte-ai-panel, button, input, textarea, select, a, [role='menu'], [role='dialog']",
      )
    ) {
      return;
    }
    editorRef.current?.commands.focus("end");
  }, [aiPanelOpen]);

  const aiButtonLabel = !aiSettings.enabled
    ? "AI Off"
    : activeAgent
      ? `AI · ${activeAgent.name}`
      : "AI · Auto";

  return (
    <div className={`note-plugin-shell${focusMode ? " note-plugin-shell--focus" : ""}`}>
      {banner && (
        <div className="note-plugin-banner" role="status">
          <span className="note-plugin-banner-text" title={banner}>
            {banner}
          </span>
          <button
            type="button"
            className="note-plugin-banner-close"
            aria-label="Dismiss"
            onClick={() => setBanner(null)}
          >
            ✕
          </button>
        </div>
      )}

      <header className="note-plugin-header">
        <input
          type="text"
          className="note-plugin-title"
          value={note.title}
          readOnly={readOnly}
          placeholder="Untitled Note"
          aria-label="Note title"
          onChange={(e) => handleTitleChange(e.target.value)}
        />
        <div className="note-plugin-actions">
          <button
            type="button"
            className={`note-plugin-btn${aiSettings.enabled ? " note-plugin-btn--ai" : ""}${aiPanelOpen ? " note-plugin-btn--active" : ""}`}
            onClick={() => {
              const next = !aiPanelOpen;
              setAiPanelOpen(next);
              if (next) void refreshAgents();
            }}
            title="Configure built-in IDE agent for Note AI writing"
          >
            ✦ {aiButtonLabel}
          </button>
          <button
            type="button"
            className={`note-plugin-btn${focusMode ? " note-plugin-btn--active" : ""}`}
            onClick={() => setFocusMode((v) => !v)}
            title="Toggle distraction-free Focus mode"
          >
            {focusMode ? "Exit Focus" : "Focus"}
          </button>
          <button
            type="button"
            className="note-plugin-btn"
            onClick={() => void handleExport("md")}
            title="Export note as Markdown (.md)"
          >
            Export .md
          </button>
          <button
            type="button"
            className="note-plugin-btn"
            onClick={() => void handleExport("html")}
            title="Export note as HTML (.html)"
          >
            Export .html
          </button>
        </div>
      </header>

      {aiPanelOpen && (
        <section className="note-plugin-ai-popover" aria-label="Note AI Settings">
          <div className="note-plugin-ai-row note-plugin-ai-row--header">
            <label className="note-plugin-ai-toggle">
              <input
                type="checkbox"
                checked={aiSettings.enabled}
                disabled={readOnly}
                onChange={(e) => updateAiSettings({ enabled: e.target.checked })}
              />
              <span>Enable AI Writing Mode (Built-in IDE Agent)</span>
            </label>
            <div className="note-plugin-ai-header-actions">
              <button
                type="button"
                className="note-plugin-btn"
                disabled={loadingAgents}
                onClick={() => void refreshAgents()}
              >
                {loadingAgents ? "Refreshing…" : "Refresh"}
              </button>
              <button
                type="button"
                className="note-plugin-banner-close"
                aria-label="Close AI settings"
                onClick={() => setAiPanelOpen(false)}
              >
                ✕
              </button>
            </div>
          </div>

          {aiSettings.enabled && (
            <div className="note-plugin-ai-grid">
              <label className="note-plugin-ai-field">
                <span>Agent</span>
                <select
                  value={aiSettings.providerId}
                  disabled={readOnly}
                  onChange={(e) => updateAiSettings({ providerId: e.target.value, model: "" })}
                >
                  <option value="">
                    {defaultAgentId
                      ? `Auto (${ideAgents.find((a) => a.id === defaultAgentId)?.name ?? defaultAgentId})`
                      : "Auto (first installed agent)"}
                  </option>
                  {ideAgents.map((agent) => (
                    <option key={agent.id} value={agent.id}>
                      {agent.name}
                    </option>
                  ))}
                </select>
              </label>

              <label className="note-plugin-ai-field">
                <span>Model</span>
                <select
                  value={aiSettings.model}
                  disabled={readOnly || !activeAgent || activeAgent.models.length === 0}
                  onChange={(e) => updateAiSettings({ model: e.target.value })}
                >
                  <option value="">Agent default</option>
                  {(activeAgent?.models ?? []).map((m) => (
                    <option key={m.value} value={m.value}>
                      {m.name}
                    </option>
                  ))}
                </select>
              </label>

              <label className="note-plugin-ai-field note-plugin-ai-field--wide">
                <span>Custom instructions (optional)</span>
                <textarea
                  rows={2}
                  value={aiSettings.systemPrompt}
                  disabled={readOnly}
                  placeholder="e.g. Write in concise Chinese with clear bullet points"
                  onChange={(e) => updateAiSettings({ systemPrompt: e.target.value })}
                />
              </label>
            </div>
          )}

          {aiSettings.enabled && ideAgents.length === 0 && !loadingAgents && (
            <p className="note-plugin-ai-empty">
              No installed IDE agent detected yet. Install or configure an agent in Settings › Agents.
            </p>
          )}
        </section>
      )}

      <main className="note-plugin-stage" onClick={handleStageClick}>
        {ready ? (
          <RichTextEditor
            key={externalRev}
            editorRef={editorRef}
            content={note.content}
            onChange={handleContentChange}
            editable={!readOnly}
            autofocus={!readOnly}
            aiConfig={aiConfig}
            aiSelectionFollowsEditor
            onRequestAIConfig={() => setAiPanelOpen(true)}
            placeholder="Start writing… Type / for commands"
            minHeight="100%"
            className="note-plugin-rte"
            commentThreads={note.comments}
            onCommentThreadsChange={handleCommentsChange}
            toolbarConfig={{
              ai: aiSettings.enabled,
              buttons: {
                ai: aiSettings.enabled,
                floatingDialog: false,
              },
            }}
          />
        ) : (
          <div className="note-plugin-loading">Loading Note…</div>
        )}
      </main>

      <footer className="note-plugin-footer">
        <span className="note-plugin-stats">
          {stats.words} words · {stats.chars} chars
          {stats.minutes > 0 ? ` · ~${stats.minutes} min read` : ""}
        </span>
        <span className="note-plugin-hint">
          {readOnly ? "Read-only" : syncState === "syncing" ? "Syncing…" : "Saved · Type / for commands"}
        </span>
      </footer>
    </div>
  );
}
