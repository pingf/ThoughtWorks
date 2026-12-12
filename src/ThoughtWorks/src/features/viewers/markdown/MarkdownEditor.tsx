/**
 * Text editor wrapper of Markdown files: the editor, a live preview, or both,
 * switched from the tab strip or a floating toolbar. In the split layout the
 * divider is draggable (the ratio is shared by all Markdown files and
 * persisted) and editor / preview scrolling stays in sync both ways. Preview
 * only, it follows navigation in the hidden editor and reports the line on
 * screen (Structure's Autoscroll from Source).
 */
import {
  Suspense,
  useCallback,
  useDeferredValue,
  useEffect,
  useMemo,
  useRef,
  useState,
  useLayoutEffect,
  type CSSProperties,
  type MouseEvent,
  type ReactNode,
  type RefObject,
} from "react";
import clsx from "clsx";
import { EditorSelection, Text } from "@codemirror/state";
import { editorController, useTabErrors, useTabs } from "@/editor/core/controller";
import { Direction, EditorView } from "@codemirror/view";
import { create } from "zustand";
import { executeAction } from "@/platform/actions";
import { setContext } from "@/platform/context";
import { call, commands, isTauri, onIdeEvent, type ProjectInfo } from "@/platform/ipc";
import { editorPrefs, useEditorPrefs } from "@/platform/editorSettings";
import {
  useMarkdownPreviewFontSize,
  useMarkdownPreviewLayout,
  useMdxExecutionPolicy,
} from "@/platform/languageSettings";
import { useProject } from "@/platform/project";
import { maybeEditorService, registerFontZoomSurface, usePaneShown } from "@/workbench/contributions";
import { useToolWindowLayout, viewModeOf } from "@/workbench/toolwindows/store";
import { lazyComponent, selectableText } from "@/ui";
import { POINTER_DRAG_SLOP } from "@/editor/core/cm/prefs";
import {
  Button,
  FloatingToolbar,
  Scrollbar,
  Spinner,
  SplitGroup,
  SplitHandle,
  SplitPanel,
  hideNativeScrollbar,
} from "dishui/host";
import { T } from "@/platform/i18n/T";
import { editorsFor, setShownLine } from "@/editor/api";
import { MarkdownLayoutActions } from "./MarkdownLayoutActions";
import {
  FIND_CURRENT_HIGHLIGHT,
  FIND_HIGHLIGHT,
  SELECTION_MATCH_HIGHLIGHT,
  findPreviewMatches,
  invalidatePreviewIndex,
  openDetailsContaining,
  previewSelectionOf,
  revealPreviewRange,
  selectionMatchesInNode,
  usePreviewHighlights,
} from "./highlight";
import {
  installMarkdownSourceScroll,
  previewClickNavigation,
  publishPreviewSelection,
  publishPreviewTop,
  stepMarkdownPreviewFontZoom,
  useLiveMarkdown,
} from "./live";
import { previewLineAtClick, pulsePreviewLine } from "./previewNavigation";
import { modeOf, pinMarkdownMode, useMarkdownModes } from "./modes";
import { MarkdownBody } from "./preview";
import {
  anchorIds,
  headingLine,
  resolveLink,
  topLevelBlocks,
  sourceLineOf,
  measurePreviewOffsets,
  previewLineAtOffset,
  previewOffsetForLine,
} from "./render";
import { syncMarkdownScroll } from "./scroll";
import { tx } from "@/platform/i18n";
import { isVirtualUri } from "@/platform/virtualDocs";
import { wheelZoomStep } from "@/platform/wheelZoom";
import { isMarkdownPath, isMdxPath } from "../fileKinds";
import { PreviewFind } from "./PreviewFind";
import { resolveDocsRootDocLink } from "../previewMedia";
import { usePreviewSourcePath } from "../usePreviewSourcePath";
import { analyzeAndPreprocessMdx } from "./mdxStatic";
import styles from "./Markdown.module.css";

const LazyMdxLivePreview = lazyComponent(() => import("./MdxLivePreview").then((m) => m.MdxLivePreview));

type MdxTabChoice = "run" | "safe";

export const useMdxTabExecution = create<{ byTab: Record<string, MdxTabChoice> }>(() => ({
  byTab: {},
}));

export function setMdxTabExecution(tabId: string, choice: MdxTabChoice): void {
  useMdxTabExecution.setState((s) => ({ byTab: { ...s.byTab, [tabId]: choice } }));
}

/**
 * Line of the heading `anchor` in the Markdown file `path`, from an open editor's text (unsaved
 * edits included) or else the file on disk; undefined when the file is not Markdown, cannot be
 * read or has no such heading.
 */
async function anchorLine(path: string, anchor: string): Promise<number | undefined> {
  if (!isMarkdownPath(path, "source")) return undefined;
  const open = editorsFor(path)[0];
  const text = open ? open.view.state.doc.toString() : await call(commands.fsReadText(path)).catch(() => null);
  return (text === null ? null : headingLine(text, anchor)) ?? undefined;
}

function openExternal(url: string) {
  if (isTauri()) void import("@tauri-apps/plugin-opener").then((m) => m.openUrl(url)).catch(() => {});
  else window.open(url, "_blank", "noopener");
}

const SPLIT_STORAGE_KEY = "thoughtworks.markdown.split";
const DEFAULT_SPLIT_LAYOUT = { editor: 50, preview: 50 };

function sideDockChanged(next: ReturnType<typeof useToolWindowLayout.getState>, prev: typeof next) {
  const docked = (state: typeof next, side: "left" | "right") =>
    [state.visible[side], state.visible[`${side}-split`]].some(
      (id) => id && viewModeOf(id, state.viewModes) !== "undock",
    );
  return (["left", "right"] as const).some((side) => docked(next, side) !== docked(prev, side));
}

export function MarkdownEditor({
  path,
  tabId,
  children,
  actionsInTabs = false,
}: {
  path: string;
  tabId: string;
  children: ReactNode;
  actionsInTabs?: boolean;
}) {
  const mode = useMarkdownModes((s) => modeOf(s, tabId));
  const tabError = useTabErrors((s) => s[tabId]);
  const shown = usePaneShown();
  const stacked = useMarkdownPreviewLayout() === "stacked";
  const sourcePath = usePreviewSourcePath(path, tabId, shown && mode !== "editor");
  useEffect(() => pinMarkdownMode(tabId), [tabId]);
  const rootRef = useRef<HTMLDivElement>(null);
  const editorRef = useRef<HTMLDivElement>(null);

  const active = useTabs((s) => s.panes[s.activePane]?.active === tabId);
  const previewOnly = mode === "preview" && !tabError;

  useLayoutEffect(() => {
    if (!shown || !active || !previewOnly) return;
    setContext("markdownPreviewOnly", true);
    return () => setContext("markdownPreviewOnly", false);
  }, [shown, active, previewOnly]);

  useEffect(() => {
    if (mode === "split" && editorRef.current) return installMarkdownSourceScroll(editorRef.current);
  }, [mode]);

  useEffect(() => {
    const el = editorRef.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    const viewOf = () => editorsFor(sourcePath).find((ed) => ed.tabId === tabId || el.contains(ed.view.dom))?.view;
    let width = el.clientWidth;
    let anchor: ReturnType<typeof sourceResizeAnchor>;
    let pending = false;
    const unsubscribe = useToolWindowLayout.subscribe((next, prev) => {
      if (!sideDockChanged(next, prev)) return;
      const view = viewOf();
      if (!width || !view?.lineWrapping || !view.inView) return;
      if (anchor?.view !== view || anchor.doc !== view.state.doc || anchor.top !== view.scrollDOM.scrollTop) {
        anchor = sourceResizeAnchor(view);
      }
      pending = true;
    });
    const ro = new ResizeObserver(() => {
      const next = el.clientWidth;
      if (next === width) return;
      width = next;
      const restore = pending ? anchor : undefined;
      pending = false;
      anchor = undefined;
      if (next <= 0) return;
      const view = viewOf();
      if (!view) return;
      if (restore?.view === view && restore.doc === view.state.doc) {
        const topMargin = Math.max(
          0,
          ...view.state.facet(EditorView.scrollMargins).map((margin) => margin(view)?.top ?? 0),
        );
        view.dispatch({
          effects: EditorView.scrollIntoView(restore.pos, { y: "start", yMargin: restore.inset - topMargin }),
        });
        // Read the position after CodeMirror has applied the anchor in this resize frame.
        view.lineBlockAtHeight(0);
        anchor = { ...restore, top: view.scrollDOM.scrollTop };
      } else {
        view.requestMeasure();
      }
    });
    ro.observe(el);
    return () => {
      unsubscribe();
      ro.disconnect();
    };
  }, [sourcePath, tabId]);

  const splitBounds = mode === "split" ? { minSize: "10%", maxSize: "90%" } : {};
  const storageKey = stacked ? `${SPLIT_STORAGE_KEY}.stacked` : SPLIT_STORAGE_KEY;
  if (tabError) {
    return (
      <div ref={rootRef} className={styles.split}>
        <div ref={editorRef} className={styles.editor}>
          {children}
        </div>
      </div>
    );
  }
  return (
    <div ref={rootRef} className={clsx(styles.split, styles[`mode-${mode}`])}>
      <SplitGroup
        orientation={stacked ? "vertical" : "horizontal"}
        className={styles.group}
        storageKey={mode === "split" ? storageKey : undefined}
        defaultLayout={mode === "split" ? DEFAULT_SPLIT_LAYOUT : undefined}
      >
        {/* Hidden but mounted in Preview only (its caret drives the preview). Disabled, it leaves the group a
            single resizable panel: two enabled panels without a separator get an implicit resize region between
            them, which for a hidden panel spans everything left of the preview. */}
        <SplitPanel
          id="editor"
          className={styles.editorPane}
          style={{ overflow: "hidden" }}
          disabled={mode === "preview"}
          {...splitBounds}
        >
          <div ref={editorRef} className={styles.editor}>
            {children}
          </div>
        </SplitPanel>
        {mode === "split" && <SplitHandle aria-label={tx("Resize Markdown preview")} />}
        {mode !== "editor" && (
          <SplitPanel id="preview" className={styles.previewPane} style={{ overflow: "hidden" }} {...splitBounds}>
            <Suspense
              fallback={
                <div className={styles.preview}>
                  <Spinner label={tx("Loading")} />
                </div>
              }
            >
              {isMdxPath(path) ? (
                <MdxPreviewPane
                  path={sourcePath}
                  filePath={path}
                  tabId={tabId}
                  editorRef={editorRef}
                  sync={mode === "split"}
                />
              ) : (
                <MarkdownPreview
                  path={sourcePath}
                  filePath={path}
                  tabId={tabId}
                  editorRef={editorRef}
                  sync={mode === "split"}
                />
              )}
            </Suspense>
          </SplitPanel>
        )}
      </SplitGroup>
      {!actionsInTabs && (
        <FloatingToolbar targetRef={rootRef}>
          <MarkdownLayoutActions path={path} tabId={tabId} />
        </FloatingToolbar>
      )}
    </div>
  );
}

function sourceResizeAnchor(view: EditorView) {
  const scroller = view.scrollDOM;
  const top = scroller.scrollTop;
  if (top <= 0 || scroller.scrollHeight - scroller.clientHeight - top <= 1) return;
  const viewport = scroller.getBoundingClientRect();
  const content = view.contentDOM.getBoundingClientRect();
  const pos = view.posAtCoords({
    x: view.textDirection === Direction.LTR ? content.left + 1 : content.right - 1,
    y: viewport.top + 2,
  });
  const coords = pos !== null ? view.coordsAtPos(pos) : null;
  if (pos !== null && coords) return { view, doc: view.state.doc, pos, inset: coords.top - viewport.top, top };
}

function blocksOf(root: HTMLElement) {
  const origin = root.getBoundingClientRect().top + root.clientTop - root.scrollTop;
  return topLevelBlocks(root).map((element) => ({
    line: sourceLineOf(element) ?? 0,
    top: element.getBoundingClientRect().top - origin,
  }));
}

function shownLineOf(root: HTMLElement): number {
  return previewLineAtOffset(blocksOf(root), root.scrollTop);
}

function normalizeRootPath(p: string): string {
  const norm = p.replace(/\\/g, "/").replace(/\/+$/, "");
  return norm || "/";
}

function isPathInsideRoot(path: string, root: string): boolean {
  const normPath = normalizeRootPath(path);
  const normRoot = normalizeRootPath(root);
  if (normRoot === "/") return normPath.startsWith("/");
  return normPath === normRoot || normPath.startsWith(`${normRoot}/`);
}

function owningProjectRoot(project: ProjectInfo | null, path: string): string | null {
  if (!project || isVirtualUri(path)) return null;
  if (project.workspace) {
    const member = project.workspace.projects
      .filter((r) => isPathInsideRoot(path, r))
      .sort((a, b) => b.length - a.length)[0];
    if (member) return member;
  }
  return isPathInsideRoot(path, project.root) ? project.root : null;
}

function MdxPreviewPane({
  path,
  filePath,
  tabId,
  editorRef,
  sync,
}: {
  path: string;
  filePath: string;
  tabId: string;
  editorRef: RefObject<HTMLDivElement | null>;
  sync: boolean;
}) {
  const rawText = useLiveMarkdown((s) => s[path]?.text) ?? Text.empty;
  const fontZoom = useLiveMarkdown((s) => s[path]?.fontZoom ?? 0);
  const fontSize = useMarkdownPreviewFontSize();
  const policy = useMdxExecutionPolicy();
  const project = useProject((s) => s.project);
  const tabChoice = useMdxTabExecution((s) => s.byTab[tabId]);

  const rawString = useMemo(() => rawText.toString(), [rawText]);
  const analysis = useMemo(() => analyzeAndPreprocessMdx(rawString), [rawString]);
  const staticText = useMemo(() => Text.of(analysis.markdownText.split("\n")), [analysis.markdownText]);

  const virtualDoc = isVirtualUri(filePath);
  const ownerRoot = useMemo(() => owningProjectRoot(project, filePath), [filePath, project]);
  const needsOwnerTrustCheck =
    project?.trusted === true && ownerRoot !== null && (Boolean(project.workspace) || ownerRoot !== project.root);
  const [ownerTrust, setOwnerTrust] = useState<{ root: string; trusted: boolean | null } | null>(null);
  const trustCheckRef = useRef<{ seq: number; ownerRoot: string | null; mounted: boolean }>({
    seq: 0,
    ownerRoot: null,
    mounted: true,
  });

  useEffect(() => {
    const tracker = trustCheckRef.current;
    tracker.mounted = true;
    return () => {
      tracker.mounted = false;
      tracker.seq++;
    };
  }, []);

  const fetchOwnerTrust = useMemo(
    () => (targetRoot: string) => {
      const tracker = trustCheckRef.current;
      const mySeq = ++tracker.seq;
      void call(commands.projectTrustStatus(targetRoot)).then(
        (status) => {
          if (tracker.mounted && mySeq === tracker.seq && tracker.ownerRoot === targetRoot) {
            setOwnerTrust({ root: targetRoot, trusted: status.trusted });
          }
        },
        () => {
          if (tracker.mounted && mySeq === tracker.seq && tracker.ownerRoot === targetRoot) {
            setOwnerTrust({ root: targetRoot, trusted: false });
          }
        },
      );
    },
    [],
  );

  useEffect(() => {
    const tracker = trustCheckRef.current;
    tracker.ownerRoot = ownerRoot;
    if (!needsOwnerTrustCheck || !ownerRoot) return;
    fetchOwnerTrust(ownerRoot);
    const off = onIdeEvent("projectTrustChanged", () => {
      setOwnerTrust({ root: ownerRoot, trusted: null });
      fetchOwnerTrust(ownerRoot);
    });
    return () => {
      tracker.seq++;
      off();
    };
  }, [needsOwnerTrustCheck, ownerRoot, fetchOwnerTrust]);

  const resolvedOwnerTrust = ownerTrust && ownerTrust.root === ownerRoot ? ownerTrust.trusted : null;
  const ownerTrustChecking = needsOwnerTrustCheck && resolvedOwnerTrust === null;
  // Require a current, affirmative trust result for the file's owning project on BOTH auto and manual Run JSX.
  const ownerTrusted =
    project?.trusted === true && ownerRoot !== null && (needsOwnerTrustCheck ? resolvedOwnerTrust === true : true);
  const restricted = !ownerTrusted && !ownerTrustChecking;
  const canTrustProject = project !== null && (project.trusted === false || ownerRoot !== null);
  const liveActive =
    !virtualDoc &&
    ownerTrusted &&
    policy !== "off" &&
    (tabChoice === "run" || (tabChoice === undefined && policy === "trusted" && analysis.hasExecutableCode));

  if (liveActive) {
    return (
      <LazyMdxLivePreview
        key={filePath}
        path={filePath}
        text={rawString}
        fontSize={Math.max(4, fontSize + fontZoom)}
        onExitLive={() => setMdxTabExecution(tabId, "safe")}
      />
    );
  }

  const trustOwner = () => {
    if (project?.trusted !== false && ownerRoot && ownerRoot !== project?.root) {
      const tracker = trustCheckRef.current;
      const mySeq = ++tracker.seq;
      setOwnerTrust({ root: ownerRoot, trusted: null });
      void call(commands.projectTrustSet(ownerRoot, true, false)).then(
        () => {
          if (tracker.mounted && mySeq === tracker.seq && tracker.ownerRoot === ownerRoot) {
            fetchOwnerTrust(ownerRoot);
          }
        },
        () => {
          if (tracker.mounted && mySeq === tracker.seq && tracker.ownerRoot === ownerRoot) {
            setOwnerTrust({ root: ownerRoot, trusted: false });
          }
        },
      );
      return;
    }
    void executeAction("project.trust");
  };

  const showBanner = !virtualDoc && policy !== "off" && (ownerTrusted || analysis.hasExecutableCode);

  return (
    <div className={styles.mdxPreviewStack}>
      {showBanner && (
        <div className={styles.mdxBanner} role="status">
          <span className={styles.mdxBannerText}>
            {restricted ? (
              <T>Restricted Mode: trust the project to run JSX components in MDX preview.</T>
            ) : analysis.hasExecutableCode ? (
              <T>This MDX file contains JSX components or imports.</T>
            ) : (
              <T>Safe Mode</T>
            )}
          </span>
          <div className={styles.mdxBannerActions}>
            {restricted ? (
              canTrustProject ? (
                <Button size="small" onClick={trustOwner}>
                  <T>Trust Project</T>
                </Button>
              ) : null
            ) : ownerTrusted ? (
              <Button
                variant={analysis.hasExecutableCode ? "primary" : "secondary"}
                size="small"
                onClick={() => setMdxTabExecution(tabId, "run")}
              >
                <T>Run JSX</T>
              </Button>
            ) : null}
          </div>
        </div>
      )}
      <MarkdownPreview
        path={path}
        filePath={filePath}
        tabId={tabId}
        editorRef={editorRef}
        sync={sync}
        overrideSource={staticText}
      />
    </div>
  );
}

function MarkdownPreview({
  path,
  filePath,
  tabId,
  editorRef,
  sync,
  overrideSource,
}: {
  path: string;
  filePath: string;
  tabId: string;
  editorRef: RefObject<HTMLDivElement | null>;
  sync: boolean;
  overrideSource?: Text;
}) {
  const shown = usePaneShown();
  const setPreviewHighlight = usePreviewHighlights();
  const project = useProject((s) => s.project);
  const allowedRoots = useMemo(() => {
    if (!project) return [filePath.slice(0, Math.max(0, filePath.lastIndexOf("/"))) || "/"];
    const roots = [project.root];
    if (project.workspace?.projects) {
      for (const member of project.workspace.projects) {
        if (!roots.includes(member)) roots.push(member);
      }
    }
    return roots;
  }, [filePath, project]);
  const liveText = useLiveMarkdown((s) => s[path]?.text);
  const text = overrideSource ?? liveText;
  const nextSource = text ?? Text.empty;
  const fontZoom = useLiveMarkdown((s) => s[path]?.fontZoom ?? 0);
  const fontSize = useMarkdownPreviewFontSize();
  const zoomScale = Number((Math.max(4, fontSize + fontZoom) / fontSize).toFixed(4));
  const caretLine = useLiveMarkdown((s) => s[path]?.caretLine ?? 0);
  const caretSeq = useLiveMarkdown((s) => s[path]?.caretSeq ?? 0);
  const navSeq = useLiveMarkdown((s) => s[path]?.navSeq ?? 0);
  const find = useLiveMarkdown((s) => (sync ? (s[path]?.find ?? null) : null));
  const editorSelection = useLiveMarkdown((s) => s[path]?.editorSelection ?? "");
  const highlightSelection = useEditorPrefs().codeEditing.highlightSelection;
  const slot = editorController().slotFor(tabId);
  const [contentHeight, setContentHeight] = useState(0);
  const shortcutFocus = useRef(false);
  const setShortcutFocus = useCallback((focused: boolean) => {
    if (shortcutFocus.current === focused) return;
    shortcutFocus.current = focused;
    setContext("markdownPreviewShortcutFocus", focused);
  }, []);
  useLayoutEffect(() => () => setShortcutFocus(false), [shown, setShortcutFocus]);
  const linkRequest = useRef(0);
  /** Where the pointer went down, the selection before the browser started a new one, and whether it dragged since. */
  const pointerDown = useRef<{ x: number; y: number; selection: SelectionEnds | null; dragged: boolean } | null>(null);
  const [diagramsDrawn, setDiagramsDrawn] = useState(0);
  const seenCaret = useRef(caretSeq);
  const seenNav = useRef(navSeq);
  const cancelPulse = useRef<(() => void) | null>(null);
  const seenFindMatch = useRef<number | null>(null);
  const scrolledTo = useRef<number | null>(null);
  /** The offset a mount restore clamped short of (content not drawn yet), retried on the next settle. */
  const restoreRetry = useRef<number | null>(null);
  const scrollFrame = useRef(0);
  /** `<details>` the reader opened or closed, by position: each edit re-renders them as written. */
  const toggled = useRef(new Map<number, boolean>());

  const deferred = useDeferredValue(nextSource);
  const deferredText = useMemo(() => (typeof deferred === "string" ? deferred : deferred.toString()), [deferred]);
  const ref = useRef<HTMLDivElement>(null);

  useLayoutEffect(() => {
    toggled.current.clear();
  }, [path]);
  useLayoutEffect(
    () => () => {
      linkRequest.current++;
    },
    [path, shown],
  );
  useLayoutEffect(() => {
    const root = ref.current;
    if (!root) return;
    const restore = () => {
      root.querySelectorAll("details").forEach((details, index) => {
        const open = toggled.current.get(index);
        if (open !== undefined) details.open = open;
      });
      setContentHeight(root.scrollHeight);
    };
    // DishUI may finish parsing/highlighting/diagramming after the parent's commit.
    const observer = new MutationObserver(() => {
      restore();
      if (restoreRetry.current !== null) setDiagramsDrawn((n) => n + 1);
    });
    const onLoad = () => {
      setContentHeight(root.scrollHeight);
      if (restoreRetry.current !== null) setDiagramsDrawn((n) => n + 1);
    };
    observer.observe(root, { childList: true, subtree: true });
    root.addEventListener("load", onLoad, true);
    root.addEventListener("toggle", onLoad, true);
    restore();
    return () => {
      observer.disconnect();
      root.removeEventListener("load", onLoad, true);
      root.removeEventListener("toggle", onLoad, true);
    };
  }, [path, deferred]);
  useEffect(() => {
    if (!sync || !ref.current || !editorRef.current) return;
    return syncMarkdownScroll(editorRef.current, ref.current, path);
  }, [sync, path, tabId, editorRef]);

  // Restore Preview Only scroll position on mount; in split mode the sync effect positions the preview.
  useLayoutEffect(() => {
    const root = ref.current;
    if (!root || sync) return;
    const saved = useLiveMarkdown.getState()[path]?.previewTop ?? 0;
    if (saved <= 0) return;
    root.scrollTop = saved;
    scrolledTo.current = root.scrollTop;
    // Images and diagrams draw after this first paint; a clamped offset is
    // applied again by the settle effect below.
    restoreRetry.current = root.scrollTop < saved ? saved : null;
  }, [path, sync]);

  // A restore that clamped to the not-yet-drawn document is applied again on
  // each settle, until it fits or a scroll hands the position back to the reader.
  useLayoutEffect(() => {
    const root = ref.current;
    const saved = restoreRetry.current;
    if (!root || sync || saved === null) return;
    if (scrolledTo.current === null) {
      restoreRetry.current = null;
      return;
    }
    root.scrollTop = saved;
    scrolledTo.current = root.scrollTop;
    if (root.scrollTop >= saved) restoreRetry.current = null;
  }, [deferred, diagramsDrawn, fontZoom, fontSize, path, sync]);

  // Preview only: go where the hidden editor's caret was sent (Structure, Go to Symbol, Back/Forward…).
  useLayoutEffect(() => {
    const root = ref.current;
    if (!root || !shown || caretSeq === seenCaret.current) return;
    // First-open navigation can arrive before the destination’s Markdown is rendered.
    if (!sync && deferred !== nextSource) return;
    seenCaret.current = caretSeq;
    const navigated = navSeq !== seenNav.current;
    seenNav.current = navSeq;
    if (sync) return;
    if (find && find.currentMatchIndex >= 0) {
      const { current } = findPreviewMatches(root, find);
      if (current) {
        openDetailsContaining(current, root, toggled.current);
        if (revealPreviewRange(current, root)) {
          scrolledTo.current = root.scrollTop;
          restoreRetry.current = null;
          publishPreviewTop(path, root.scrollTop);
          setShownLine(path, caretLine);
          return;
        }
      }
    }
    // Back / Forward return to the line on screen: keep the restored offset within it.
    if (shownLineOf(root) !== caretLine) {
      root.scrollTop = previewOffsetForLine(
        measurePreviewOffsets(root, topLevelBlocks(root)),
        caretLine,
        root.scrollHeight,
      );
      scrolledTo.current = root.scrollTop;
      restoreRetry.current = null;
      publishPreviewTop(path, root.scrollTop);
    }
    setShownLine(path, caretLine);
    if (navigated) cancelPulse.current = pulsePreviewLine(root, caretLine, styles.navPulse ?? "");
  }, [caretSeq, caretLine, navSeq, shown, sync, path, find, deferred, nextSource]);

  // Search (⌘F) and selection occurrence highlights in the preview. DishUI renders the
  // document after this commit too, so the DOM observer re-indexes and re-applies them.
  useLayoutEffect(() => {
    const root = ref.current;
    if (!root || !shown) return;
    invalidatePreviewIndex(root);
    const applyFind = () => {
      if (!find) {
        seenFindMatch.current = null;
        setPreviewHighlight(FIND_HIGHLIGHT, root, []);
        setPreviewHighlight(FIND_CURRENT_HIGHLIGHT, root, []);
        return;
      }
      const { ranges, current } = findPreviewMatches(root, find);
      if (current) {
        openDetailsContaining(current, root, toggled.current);
        if (seenFindMatch.current !== find.currentMatchIndex) {
          seenFindMatch.current = find.currentMatchIndex;
          if (revealPreviewRange(current, root) && !sync) {
            scrolledTo.current = root.scrollTop;
            restoreRetry.current = null;
          }
        }
      } else {
        seenFindMatch.current = find.currentMatchIndex;
      }
      setPreviewHighlight(FIND_HIGHLIGHT, root, current ? ranges.filter((r) => r !== current) : ranges);
      setPreviewHighlight(FIND_CURRENT_HIGHLIGHT, root, current ? [current] : []);
    };
    const applySelection = () => {
      if (!highlightSelection) {
        publishPreviewSelection(path, "");
        setPreviewHighlight(SELECTION_MATCH_HIGHLIGHT, root, []);
        return;
      }
      const domSel = previewSelectionOf(root);
      if (domSel) {
        publishPreviewSelection(path, domSel.text);
        setPreviewHighlight(SELECTION_MATCH_HIGHLIGHT, root, selectionMatchesInNode(root, domSel.text, domSel.range));
        return;
      }
      publishPreviewSelection(path, "");
      setPreviewHighlight(
        SELECTION_MATCH_HIGHLIGHT,
        root,
        editorSelection ? selectionMatchesInNode(root, editorSelection, null) : [],
      );
    };
    const applyAll = () => {
      applySelection();
      applyFind();
    };
    applyAll();
    let timer: ReturnType<typeof setTimeout> | undefined;
    const observer = new MutationObserver(() => {
      invalidatePreviewIndex(root);
      clearTimeout(timer);
      timer = setTimeout(applyAll, 120);
    });
    observer.observe(root, { subtree: true, childList: true, characterData: true });
    document.addEventListener("selectionchange", applySelection);
    root.addEventListener("toggle", applyAll, true);
    return () => {
      if (observer.takeRecords().length) invalidatePreviewIndex(root);
      observer.disconnect();
      clearTimeout(timer);
      document.removeEventListener("selectionchange", applySelection);
      root.removeEventListener("toggle", applyAll, true);
    };
  }, [deferred, path, shown, sync, find, editorSelection, highlightSelection, setPreviewHighlight]);

  useEffect(() => {
    const root = ref.current;
    return () => {
      cancelPulse.current?.();
      cancelPulse.current = null;
      if (root) invalidatePreviewIndex(root);
      publishPreviewSelection(path, "");
    };
  }, [path]);

  useEffect(() => {
    const root = ref.current;
    if (!root) return;
    const onWheel = (e: WheelEvent) => {
      if (!editorPrefs().general.wheelZoom) return;
      const zoom = wheelZoomStep(e);
      if (zoom === null) return;
      // a zoomed-in diagram or image keeps the wheel for its own zoom
      if ((e.target as Element | null)?.closest?.('[data-zoomed="true"], [data-mermaid-zoomed="true"]')) return;
      e.preventDefault();
      e.stopPropagation();
      if (zoom) stepMarkdownPreviewFontZoom(path, root, zoom);
    };
    const onPreviewWheel = (e: WheelEvent) => {
      if (
        e.defaultPrevented ||
        !e.cancelable ||
        e.ctrlKey ||
        e.metaKey ||
        e.altKey ||
        e.shiftKey ||
        e.deltaMode !== WheelEvent.DOM_DELTA_PIXEL ||
        !e.deltaY ||
        Math.abs(e.deltaY) < Math.abs(e.deltaX)
      )
        return;
      const max = root.scrollHeight - root.clientHeight;
      if (max <= root.clientHeight || (e.deltaY > 0 ? root.scrollTop >= max : root.scrollTop <= 0)) return;
      for (let el = e.target instanceof Element ? e.target : null; el && el !== root; el = el.parentElement) {
        // A code block's last line can overflow it by a pixel; that doesn't make it a vertical scroller.
        const vertical =
          el.scrollHeight - el.clientHeight > 1 &&
          (e.deltaY > 0 ? el.scrollTop + el.clientHeight < el.scrollHeight - 1 : el.scrollTop > 0);
        if (!vertical && (!e.deltaX || el.scrollWidth <= el.clientWidth)) continue;
        const style = getComputedStyle(el);
        if (
          (vertical && /^(auto|scroll)$/.test(style.overflowY)) ||
          (e.deltaX && el.scrollWidth > el.clientWidth && /^(auto|scroll)$/.test(style.overflowX))
        )
          return;
      }
      // WebKit decides on the first wheel event whether it can scroll ahead of paint for the entire gesture.
      e.preventDefault();
      // Set the offsets rather than scrollBy: WebKit's compositor can fall behind a run of
      // scrollBy calls and show a stale offset whose content was never painted.
      root.scrollLeft += e.deltaX;
      root.scrollTop += e.deltaY;
    };
    root.addEventListener("wheel", onPreviewWheel, { passive: false });
    root.addEventListener("wheel", onWheel, { capture: true, passive: false });
    const release = registerFontZoomSurface(root, (delta) => stepMarkdownPreviewFontZoom(path, root, delta));
    return () => {
      root.removeEventListener("wheel", onWheel, { capture: true });
      root.removeEventListener("wheel", onPreviewWheel);
      release();
      const focused = document.activeElement;
      if (!focused || focused === document.body || root.contains(focused)) setContext("markdownPreviewFocus", false);
    };
  }, [path]);

  // Preview only: the line on screen when shown, then as the user scrolls;
  // cleared when the editor is back or the preview goes away.
  useEffect(() => {
    const root = ref.current;
    if (!root || sync || !shown) return;
    setShownLine(path, shownLineOf(root));
    return () => setShownLine(path, null);
  }, [sync, path, shown]);

  useEffect(
    () => () => {
      cancelAnimationFrame(scrollFrame.current);
      scrollFrame.current = 0;
    },
    [sync, path],
  );

  // The preview's own scroll offset: tab switches and mode toggles unmount the
  // preview, so Preview Only would otherwise start over at the top. Writes made
  // by the split sync are captured too — the last visible position wins.
  useEffect(() => {
    const root = ref.current;
    if (!root) return;
    const onScroll = () => {
      // A clamped restore keeps the saved offset until it is applied in full.
      if (restoreRetry.current !== null && Math.abs(root.scrollTop - (scrolledTo.current ?? -1)) < 1) return;
      restoreRetry.current = null;
      publishPreviewTop(path, root.scrollTop);
      if (sync || scrollFrame.current) return;
      scrollFrame.current = requestAnimationFrame(() => {
        scrollFrame.current = 0;
        if (scrolledTo.current !== null && Math.abs(root.scrollTop - scrolledTo.current) < 1) return;
        scrolledTo.current = null;
        restoreRetry.current = null;
        setShownLine(path, shownLineOf(root));
      });
    };
    root.addEventListener("scroll", onScroll, { passive: true });
    return () => root.removeEventListener("scroll", onScroll);
  }, [path, sync]);

  const recordPreviewLine = (line: number, userEvent: "select.pointer" | "select.reveal", revealEditor: boolean) => {
    const view =
      slot?.live ?? editorsFor(path).find((ed) => ed.tabId === tabId)?.view ?? editorsFor(path)[0]?.view ?? null;
    if (!view) return false;
    const targetLine = Math.max(0, Math.min(view.state.doc.lines - 1, Math.floor(line)));
    const pos = view.state.doc.line(targetLine + 1).from;
    if (!sync) setShownLine(path, targetLine);
    view.dispatch({
      selection: EditorSelection.cursor(pos),
      ...(sync && revealEditor ? { effects: EditorView.scrollIntoView(pos, { y: "center" }) } : {}),
      userEvent,
      annotations: previewClickNavigation.of(true),
    });
    return true;
  };

  const onClick = (e: MouseEvent) => {
    if (e.defaultPrevented || e.button !== 0) return;
    const root = ref.current;
    const el = e.target instanceof Element ? e.target : e.target instanceof Node ? e.target.parentElement : null;
    const a = el?.closest<HTMLAnchorElement>("a[href]") ?? null;
    if (!a) {
      const details = el?.closest("summary")?.parentElement;
      if (details instanceof HTMLDetailsElement && root) {
        toggled.current.set([...root.querySelectorAll("details")].indexOf(details), !details.open);
        return;
      }
      if (!root || e.metaKey || e.ctrlKey || e.altKey || e.shiftKey) return;
      // In Split mode the source editor keeps its own caret: a click in the preview is reading, not navigating.
      if (sync) return;
      // The click ending a drag or double-click selection is reading too, and recording it would let
      // CodeMirror move the DOM selection into the hidden editor, dropping the selected text. A plain
      // click on an older selection still records: the browser collapses that one only after the click.
      const selection = document.getSelection();
      const down = pointerDown.current;
      if (
        selection &&
        !selection.isCollapsed &&
        root.contains(selection.anchorNode) &&
        (e.detail > 1 || down?.dragged || !sameSelectionEnds(selectionEnds(selection), down?.selection ?? null))
      )
        return;
      const clickedLine = previewLineAtClick(root, blocksOf(root), el, e.clientY, deferred.lines);
      if (clickedLine !== null) recordPreviewLine(clickedLine, "select.pointer", true);
      return;
    }
    e.preventDefault();
    const rawHref = a.getAttribute("href") ?? "";
    const target = resolveLink(filePath, rawHref);
    if (!target) return;
    const request = ++linkRequest.current;
    const originLine = root ? previewLineAtClick(root, blocksOf(root), a, e.clientY, deferred.lines) : null;
    const scrollTo = (id: string) => {
      if (!root) return;
      const anchor =
        anchorIds(id)
          .map((candidate) => root.querySelector<HTMLElement>(`[id="${CSS.escape(candidate)}"]`))
          .find(Boolean) ?? root.querySelector<HTMLElement>(`[id="${CSS.escape(id)}"]`);
      if (originLine !== null) recordPreviewLine(originLine, "select.pointer", false);
      anchor?.scrollIntoView();
      if (!sync) {
        scrolledTo.current = root.scrollTop;
        restoreRetry.current = null;
      }
      const destLine =
        (anchor
          ? previewLineAtClick(root, blocksOf(root), anchor, anchor.getBoundingClientRect().top, deferred.lines)
          : null) ?? headingLine(deferredText, id);
      if (destLine !== null) {
        recordPreviewLine(destLine, "select.reveal", true);
        if (!sync) cancelPulse.current = pulsePreviewLine(root, destLine, styles.navPulse ?? "");
      }
    };
    if (target.kind === "external") openExternal(target.url);
    else if (target.kind === "anchor") scrollTo(target.id);
    else if (target.path === filePath && target.anchor) scrollTo(target.anchor);
    else
      void (async () => {
        if (originLine !== null) {
          if (sync && slot) editorController().recordClickedLine(slot, originLine);
          else recordPreviewLine(originLine, "select.pointer", false);
        }
        const docsTarget =
          isMdxPath(filePath) && rawHref.trim().startsWith("/")
            ? await resolveDocsRootDocLink(filePath, rawHref, allowedRoots)
            : null;
        const dest = docsTarget ?? target;
        const line = dest.line ?? (dest.anchor ? await anchorLine(dest.path, dest.anchor) : undefined);
        if (request !== linkRequest.current) return;
        await maybeEditorService()?.openFile(dest.path, {
          focus: true,
          ...(line !== undefined ? { selection: { line, col: 0 } } : {}),
        });
      })();
  };

  return (
    <div
      className={styles.previewStack}
      onFocus={() => setShortcutFocus(true)}
      onBlur={(e) => {
        if (!e.currentTarget.contains(e.relatedTarget as Node | null)) setShortcutFocus(false);
      }}
    >
      <PreviewFind root={ref} shown={shown} previewOnly={!sync} />
      <div className={styles.previewPane}>
        <div
          ref={ref}
          className={clsx(styles.preview, hideNativeScrollbar, selectableText)}
          style={
            {
              "--markdown-preview-font-size": `${fontSize}px`,
              "--markdown-font-zoom": `${fontZoom}px`,
              "--markdown-zoom-scale": String(zoomScale),
            } as CSSProperties
          }
          tabIndex={-1}
          role="document"
          aria-label={tx("Markdown preview")}
          onFocus={() => setContext("markdownPreviewFocus", true)}
          onBlur={(e) => {
            if (!e.currentTarget.contains(e.relatedTarget as Node | null)) setContext("markdownPreviewFocus", false);
          }}
          onMouseDown={(e) => {
            pointerDown.current = {
              x: e.clientX,
              y: e.clientY,
              selection: selectionEnds(document.getSelection()),
              dragged: false,
            };
          }}
          onMouseMove={(e) => {
            // Same threshold as the editor's own drag detection (caretGlide in prefs.ts).
            const down = pointerDown.current;
            if (down && e.buttons & 1 && Math.hypot(e.clientX - down.x, e.clientY - down.y) > POINTER_DRAG_SLOP)
              down.dragged = true;
          }}
          onClick={onClick}
        >
          <MarkdownBody path={filePath} text={deferredText} />
        </div>
        <Scrollbar target={ref} contentHeight={contentHeight} />
      </div>
    </div>
  );
}
type SelectionEnds = Pick<Selection, "anchorNode" | "anchorOffset" | "focusNode" | "focusOffset">;

const selectionEnds = (s: Selection | null): SelectionEnds | null =>
  s && { anchorNode: s.anchorNode, anchorOffset: s.anchorOffset, focusNode: s.focusNode, focusOffset: s.focusOffset };

const sameSelectionEnds = (a: SelectionEnds | null, b: SelectionEnds | null) =>
  a?.anchorNode === b?.anchorNode &&
  a?.anchorOffset === b?.anchorOffset &&
  a?.focusNode === b?.focusNode &&
  a?.focusOffset === b?.focusOffset;
