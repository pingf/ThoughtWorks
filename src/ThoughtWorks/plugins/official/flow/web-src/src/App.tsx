import { useCallback, useEffect, useRef, useState } from "react";
import { createEmptyDocument, Flow, type FlowDocument, type FlowHandle } from "dishui/flow";
import { dataUrlToBytes, exportFileName, parseFlowText, serializeFlowDocument } from "./document";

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
  // When the IDE runs a DishUI palette theme (e.g. `dishui-retro`, `dishui-ghibli`, `dishui-scale`),
  // activate the matching DishUI `[data-theme="..."]` ruleset inside this iframe too.
  const dishuiName = colorTheme?.startsWith("dishui-") ? colorTheme.slice("dishui-".length) : null;
  root.dataset.theme = dishuiName || (theme.dark ? "dark" : "light");
  root.style.colorScheme = theme.dark ? "dark" : "light";
}

export function App() {
  const flowRef = useRef<FlowHandle>(null);
  const [ready, setReady] = useState(false);
  const [readOnly, setReadOnly] = useState(false);
  const [fileName, setFileName] = useState("diagram.flow");
  const [initialDoc, setInitialDoc] = useState<FlowDocument>(() => createEmptyDocument());
  const [externalRev, setExternalRev] = useState(0);
  const [banner, setBanner] = useState<string | null>(null);

  const versionRef = useRef<number>(0);
  const readOnlyRef = useRef<boolean>(false);
  const lastWrittenTextRef = useRef<string | null>(null);
  const pendingTextRef = useRef<string | null>(null);
  const saveTimerRef = useRef<number | null>(null);
  const savingRef = useRef<boolean>(false);

  const flushPendingSave = useCallback(async () => {
    const bridge = getBridge();
    if (!bridge || readOnlyRef.current) return;
    if (saveTimerRef.current !== null) {
      window.clearTimeout(saveTimerRef.current);
      saveTimerRef.current = null;
    }
    if (savingRef.current) return;

    while (pendingTextRef.current !== null) {
      const nextText = pendingTextRef.current;
      pendingTextRef.current = null;
      if (nextText === lastWrittenTextRef.current) continue;

      savingRef.current = true;
      try {
        lastWrittenTextRef.current = nextText;
        const result = await bridge.document.replace(versionRef.current, nextText);
        versionRef.current = result.version;
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        if (msg.includes("stale")) {
          // Document version advanced concurrently; refresh version and retry once.
          try {
            const latest = await bridge.document.get();
            versionRef.current = latest.version;
            const retry = await bridge.document.replace(versionRef.current, nextText);
            versionRef.current = retry.version;
          } catch (retryErr) {
            setBanner(
              `Failed to sync flowchart to document: ${retryErr instanceof Error ? retryErr.message : String(retryErr)}`,
            );
          }
        } else {
          setBanner(`Failed to sync flowchart to document: ${msg}`);
        }
      } finally {
        savingRef.current = false;
      }
    }
  }, []);

  useEffect(() => {
    const bridge = getBridge();
    if (!bridge) {
      setReady(true);
      return;
    }

    applyTheme(bridge.theme);
    bridge.onThemeChange(applyTheme);

    let disposed = false;

    bridge.document
      .get()
      .then((state) => {
        if (disposed) return;
        versionRef.current = state.version;
        readOnlyRef.current = state.readOnly;
        setReadOnly(state.readOnly);
        setFileName(state.name || "diagram.flow");
        lastWrittenTextRef.current = state.text;

        const parsed = parseFlowText(state.text);
        if (parsed.ok) {
          setInitialDoc(parsed.document);
          setBanner(null);
        } else {
          setInitialDoc(createEmptyDocument());
          setBanner(`Cannot parse .flow JSON: ${parsed.error}`);
        }
        setExternalRev((r) => r + 1);
        setReady(true);
      })
      .catch((err) => {
        if (disposed) return;
        setBanner(`Failed to load document: ${err instanceof Error ? err.message : String(err)}`);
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
      const parsed = parseFlowText(state.text);
      if (parsed.ok) {
        setInitialDoc(parsed.document);
        setExternalRev((r) => r + 1);
        setBanner(null);
      } else {
        // Keep the last valid canvas rendered while the user finishes editing JSON in Split mode.
        setBanner(`Invalid .flow JSON: ${parsed.error}`);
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
    window.addEventListener("blur", onBlur);
    document.addEventListener("visibilitychange", onVisibilityChange);

    return () => {
      disposed = true;
      window.removeEventListener("blur", onBlur);
      document.removeEventListener("visibilitychange", onVisibilityChange);
      if (saveTimerRef.current !== null) {
        window.clearTimeout(saveTimerRef.current);
        saveTimerRef.current = null;
      }
    };
  }, [flushPendingSave]);

  const handleFlowChange = useCallback(
    (doc: FlowDocument) => {
      if (readOnlyRef.current) return;
      const nextText = serializeFlowDocument(doc);
      if (nextText === lastWrittenTextRef.current) return;
      pendingTextRef.current = nextText;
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

  const handleExportPNG = useCallback(async () => {
    const bridge = getBridge();
    const handle = flowRef.current;
    if (!handle) return;
    try {
      const dataUrl = await handle.exportPNG();
      if (!dataUrl) {
        setBanner("PNG export unavailable: canvas is empty or not ready.");
        return;
      }
      if (bridge) {
        await bridge.saveFile({
          name: exportFileName(fileName, "png"),
          data: dataUrlToBytes(dataUrl),
          filters: [{ name: "PNG Image", extensions: ["png"] }],
        });
      }
    } catch (err) {
      setBanner(`PNG export failed: ${err instanceof Error ? err.message : String(err)}`);
    }
  }, [fileName]);

  return (
    <div className="flow-plugin-shell">
      {banner && (
        <div className="flow-plugin-banner" role="status">
          <span className="flow-plugin-banner-text" title={banner}>
            {banner}
          </span>
          <button
            type="button"
            className="flow-plugin-banner-close"
            aria-label="Dismiss"
            onClick={() => setBanner(null)}
          >
            ✕
          </button>
        </div>
      )}
      <div className="flow-plugin-stage">
        {ready ? (
          <Flow
            ref={flowRef}
            key={externalRev}
            initialDocument={initialDoc}
            onChange={handleFlowChange}
            onExportPNG={handleExportPNG}
            readOnly={readOnly}
            width="100%"
            height="100%"
            showMiniMap
            showGrid
          />
        ) : (
          <div className="flow-plugin-loading">Loading Flowchart…</div>
        )}
      </div>
    </div>
  );
}
