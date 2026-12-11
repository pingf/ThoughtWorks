import { useEffect, useMemo, useState } from "react";
import { useShallow } from "zustand/react/shallow";
import clsx from "clsx";
import { Button, EmptyState, Icon, Input, SearchField, Select } from "dishui/host";
import type { WikiConnections, WikiLintReport, WikiLogEntry, WikiRevision } from "@/bindings";
import { call, commands, onIdeEvent } from "@/platform/ipc";
import { useProject } from "@/platform/project";
import { tx } from "@/platform/i18n";
import { lazyComponent } from "@/ui";
import { WikiPreview } from "./WikiPreview";
import {
  chooseKnowledgeSpace,
  deleteKnowledgePage,
  editKnowledge,
  knowledgeChanged,
  knowledgeError,
  loadKnowledge,
  newKnowledgePage,
  openKnowledgePage,
  refreshKnowledge,
  saveKnowledge,
  showKnowledgeGraph,
  useKnowledge,
} from "./store";
import styles from "./Knowledge.module.css";
import { OperationsPanel, SourcesPanel } from "./WorkflowPanels";
import { startWikiWorkflow } from "./agentWorkflows";
import { HighlightedSnippet } from "./snippets";

const KnowledgeGraph = lazyComponent(() => import("./KnowledgeGraph").then((m) => m.KnowledgeGraph));
const KnowledgeConnections = lazyComponent(() => import("./KnowledgeConnections").then((m) => m.KnowledgeConnections));

const kinds = ["summary", "entity", "concept", "comparison", "overview", "answer", "schema"];
const csv = (text: string) =>
  text
    .split(",")
    .map((s) => s.trim())
    .filter(Boolean);

const TABS = [
  { id: "pages", label: "Pages", icon: "toolwindow-wiki" },
  { id: "graph", label: "Knowledge graph", icon: "layers" },
  { id: "sources", label: "Wiki sources", icon: "file" },
  { id: "operations", label: "Operations", icon: "diff" },
  { id: "lint", label: "Lint", icon: "check" },
  { id: "log", label: "Log", icon: "history" },
] as const;

function CommaField({
  label,
  values,
  onChange,
}: {
  label: string;
  values: string[];
  onChange: (values: string[]) => void;
}) {
  const [text, setText] = useState(() => values.join(", "));
  return (
    <label>
      {label}
      <Input
        value={text}
        onChange={(event) => {
          setText(event.target.value);
          onChange(csv(event.target.value));
        }}
      />
    </label>
  );
}

export function KnowledgeView() {
  const state = useKnowledge(
    useShallow((s) => ({
      spaces: s.spaces,
      space: s.space,
      pages: s.pages,
      hits: s.hits,
      query: s.query,
      page: s.page,
      draft: s.draft,
      dirty: s.dirty,
      stale: s.stale,
      loading: s.loading,
      saving: s.saving,
      error: s.error,
      tab: s.tab,
      graphFocus: s.graphFocus,
    })),
  );
  const projectRoot = useProject((s) => s.project?.root);
  const trusted = useProject((s) => s.project?.trusted ?? false);
  const writable = state.space === "global" || trusted;
  const [preview, setPreview] = useState(true);
  const [inspectorOpen, setInspectorOpen] = useState(true);
  const [kindFilter, setKindFilter] = useState<string>("all");
  const [wikiAnchor, setWikiAnchor] = useState<string>();
  const [detailsRetry, setDetailsRetry] = useState(0);
  const [pageDetails, setPageDetails] = useState<{
    page: typeof state.page;
    pages: typeof state.pages;
    attempt: number;
    connections: WikiConnections | null;
    error: string | null;
    revisions: WikiRevision[];
  } | null>(null);
  const [report, setReport] = useState<{
    space: string;
    tab: typeof state.tab;
    pages: typeof state.pages;
    lint: WikiLintReport | null;
    log: WikiLogEntry[];
  } | null>(null);
  const pageCurrent =
    pageDetails?.page === state.page && pageDetails?.pages === state.pages && pageDetails?.attempt === detailsRetry;
  const reportCurrent = report?.space === state.space && report.tab === state.tab && report.pages === state.pages;
  const samePage = !!state.page && pageDetails?.page?.id === state.page.id;
  const connections = samePage ? pageDetails.connections : null;
  const revisions = samePage ? pageDetails.revisions : [];
  const lint = reportCurrent ? report.lint : null;
  const log = reportCurrent ? report.log : [];
  const detailsLoading =
    state.tab === "pages"
      ? !!state.page && !pageCurrent
      : (state.tab === "lint" || state.tab === "log") && !reportCurrent;
  const [workflowBusy, setWorkflowBusy] = useState(false);

  async function startWorkflow(operation: "query" | "lint") {
    setWorkflowBusy(true);
    try {
      await startWikiWorkflow(operation, state.space, undefined, state.query);
    } catch (error) {
      knowledgeError(error);
    } finally {
      setWorkflowBusy(false);
    }
  }

  async function openExistingPage(id: string) {
    if (!(await openKnowledgePage(id))) return;
    const loaded = useKnowledge.getState().page;
    setPreview(!!loaded);
  }

  async function createNewPage() {
    await newKnowledgePage();
    if (!useKnowledge.getState().page && useKnowledge.getState().draft) {
      setPreview(false);
    }
  }

  async function openLinkedPage(id: string, anchor?: string) {
    if (id && !(await openKnowledgePage(id.startsWith("ghost:") ? id.slice(6) : id))) return;
    setWikiAnchor(anchor);
    setPreview(!!useKnowledge.getState().page);
  }

  useEffect(() => {
    void loadKnowledge();
  }, [projectRoot]);
  useEffect(() => onIdeEvent("wikiChanged", ({ space }) => knowledgeChanged(space)), []);
  useEffect(() => {
    const timer = setTimeout(() => void refreshKnowledge(), 200);
    return () => clearTimeout(timer);
  }, [state.query]);
  useEffect(() => {
    const page = state.page;
    const pages = state.pages;
    if (!page) return;
    let active = true;
    void Promise.all([call(commands.wikiConnections(page.id)), call(commands.wikiRevisions(page.id))])
      .then(([loadedConnections, loadedRevisions]) => {
        if (active) {
          setPageDetails({
            page,
            pages,
            attempt: detailsRetry,
            connections: loadedConnections,
            error: null,
            revisions: loadedRevisions,
          });
        }
      })
      .catch((error: unknown) => {
        if (active) {
          setPageDetails({
            page,
            pages,
            attempt: detailsRetry,
            connections: null,
            error: error instanceof Error ? error.message : String(error),
            revisions: [],
          });
        }
      });
    return () => {
      active = false;
    };
  }, [state.page, state.pages, detailsRetry]);
  useEffect(() => {
    const space = state.space;
    const tab = state.tab;
    const pages = state.pages;
    if (tab !== "lint" && tab !== "log") return;
    let active = true;
    const request =
      tab === "lint"
        ? call(commands.wikiLint(space)).then((loadedLint) => {
            if (active) setReport({ space, tab, pages, lint: loadedLint, log: [] });
          })
        : call(commands.wikiLog(space, 100)).then((loadedLog) => {
            if (active) setReport({ space, tab, pages, lint: null, log: loadedLog });
          });
    void request.catch((error: unknown) => {
      if (active) {
        setReport({ space, tab, pages, lint: null, log: [] });
        knowledgeError(error);
      }
    });
    return () => {
      active = false;
    };
  }, [state.space, state.tab, state.pages]);

  const kindCounts = useMemo(() => {
    const counts = new Map<string, number>();
    for (const p of state.pages) counts.set(p.kind, (counts.get(p.kind) ?? 0) + 1);
    return counts;
  }, [state.pages]);

  const activeKindFilter = kindFilter === "all" || kindCounts.has(kindFilter) ? kindFilter : "all";

  const allRows = useMemo(
    () =>
      state.hits?.map((hit) => ({
        id: hit.pageId,
        title: hit.title,
        summary: hit.snippet,
        kind: hit.kind,
        heading: hit.heading,
        line: hit.startLine,
        highlights: hit.highlights,
      })) ?? state.pages.map((page) => ({ ...page, heading: "", line: null, highlights: undefined })),
    [state.hits, state.pages],
  );

  const rows = useMemo(
    () => (activeKindFilter === "all" ? allRows : allRows.filter((row) => row.kind === activeKindFilter)),
    [allRows, activeKindFilter],
  );

  const lintIssueCount = lint
    ? lint.unresolved.length + lint.orphans.length + lint.unsourced.length + lint.stale.length
    : null;

  const showInspector = !!state.page && inspectorOpen;

  return (
    <section
      className={styles.view}
      aria-label={tx("Knowledge")}
      onKeyDown={(event) => {
        if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "s" && state.draft && writable) {
          event.preventDefault();
          void saveKnowledge();
        }
      }}
    >
      <header className={styles.header}>
        <div className={styles.headerLeft}>
          <span className={styles.brand}>
            <Icon name="toolwindow-wiki" size={16} className={styles.brandIcon} />
            <span>{tx("LLM Wiki")}</span>
          </span>
          <Select
            aria-label={tx("Knowledge space")}
            value={state.space}
            options={state.spaces.map((space) => ({ value: space.id, label: space.title }))}
            onChange={(space) => {
              setKindFilter("all");
              void chooseKnowledgeSpace(space);
            }}
            disabled={state.saving}
          />
          <span className={styles.countPill}>
            {state.pages.length} {tx("pages")}
          </span>
        </div>
        <div className={styles.headerActions}>
          <Button
            variant="primary"
            size="small"
            onClick={() => void createNewPage()}
            disabled={!writable || state.saving}
          >
            <span className={styles.btnContent}>
              <Icon name="plus" size={13} />
              {tx("New Wiki Page")}
            </span>
          </Button>
          <Button
            variant="secondary"
            size="small"
            disabled={!projectRoot || !trusted || workflowBusy}
            onClick={() => void startWorkflow("query")}
          >
            <span className={styles.btnContent}>
              <Icon name="search" size={13} />
              {tx("Wiki: Query")}
            </span>
          </Button>
          <Button
            variant="secondary"
            size="small"
            disabled={!projectRoot || !trusted || workflowBusy || !writable}
            onClick={() => void startWorkflow("lint")}
          >
            <span className={styles.btnContent}>
              <Icon name="check" size={13} />
              {tx("Wiki: Lint")}
            </span>
          </Button>
          <Button
            variant="ghost"
            size="small"
            aria-label={tx("Refresh")}
            title={tx("Refresh")}
            onClick={() => void loadKnowledge()}
            disabled={state.loading}
          >
            <Icon name="refresh" size={14} />
          </Button>
        </div>
      </header>

      <nav className={styles.tabBar} aria-label={tx("Knowledge views")}>
        {TABS.map((tab) => {
          const badge =
            tab.id === "pages"
              ? state.pages.length
              : tab.id === "lint" && lintIssueCount !== null
                ? lintIssueCount
                : null;
          return (
            <button
              key={tab.id}
              type="button"
              className={styles.tabButton}
              aria-pressed={state.tab === tab.id}
              onClick={() => useKnowledge.setState({ tab: tab.id })}
            >
              <Icon name={tab.icon} size={14} />
              <span>{tx(tab.label)}</span>
              {badge !== null && badge > 0 && <span className={styles.tabBadge}>{badge}</span>}
            </button>
          );
        })}
      </nav>

      {!writable && (
        <div className={styles.notice}>
          <span className={styles.noticeText}>
            <Icon name="warning" size={14} className={styles.noticeIcon} />
            {tx("Trust this project to edit its knowledge base.")}
          </span>
        </div>
      )}
      {(!projectRoot || !trusted) && (
        <div className={styles.notice}>
          <span className={styles.noticeText}>
            <Icon name="warning" size={14} className={styles.noticeIcon} />
            {tx("Open and trust a project to run Wiki Agent workflows.")}
          </span>
        </div>
      )}
      {state.error && (
        <div role="alert" className={styles.error}>
          {state.error}
        </div>
      )}

      {state.tab === "graph" && (
        <KnowledgeGraph
          key={`${projectRoot}:${state.space}`}
          space={state.space}
          focus={state.graphFocus}
          revision={state.pages}
          onOpen={(id) => void openLinkedPage(id)}
          onCreate={writable ? () => void createNewPage() : undefined}
        />
      )}
      {state.tab === "sources" && (
        <SourcesPanel
          key={`${projectRoot}:${state.space}`}
          space={state.space}
          writable={writable}
          canRun={!!projectRoot && trusted}
        />
      )}
      {state.tab === "operations" && (
        <OperationsPanel key={`${projectRoot}:${state.space}`} space={state.space} writable={writable} />
      )}
      {state.tab === "pages" && (
        <div className={clsx(styles.pages, showInspector && styles.pagesWithInspector)}>
          <aside className={styles.navigation}>
            <div className={styles.navHeader}>
              <SearchField
                aria-label={tx("Search knowledge")}
                placeholder={tx("Search knowledge")}
                value={state.query}
                clearable
                onChange={(query) => useKnowledge.setState({ query })}
              />
              {kindCounts.size > 1 && (
                <div className={styles.filterRow} role="group" aria-label={tx("Filter by page type")}>
                  <button
                    type="button"
                    className={styles.filterChip}
                    aria-pressed={activeKindFilter === "all"}
                    onClick={() => setKindFilter("all")}
                  >
                    <span>{tx("All")}</span>
                    <span>{state.pages.length}</span>
                  </button>
                  {[...kindCounts.entries()].map(([kind, count]) => (
                    <button
                      key={kind}
                      type="button"
                      className={styles.filterChip}
                      aria-pressed={activeKindFilter === kind}
                      onClick={() => setKindFilter(kind)}
                    >
                      <span>{kind}</span>
                      <span>{count}</span>
                    </button>
                  ))}
                </div>
              )}
            </div>
            <div className={styles.navListWrap}>
              {state.loading && (
                <p role="status" className={styles.navStatus}>
                  {tx("Loading knowledge…")}
                </p>
              )}
              {!state.loading && rows.length === 0 && (
                <EmptyState
                  title={
                    state.query
                      ? tx("No matching pages")
                      : activeKindFilter !== "all"
                        ? tx("No pages match this filter")
                        : tx("No Wiki pages yet")
                  }
                >
                  {state.query
                    ? tx("Try another title or phrase.")
                    : tx("Create a page or add source material to begin.")}
                </EmptyState>
              )}
              <ul className={styles.list} aria-label={tx("Wiki pages")}>
                {rows.map((page) => (
                  <li key={page.id}>
                    <button
                      type="button"
                      className={styles.pageLink}
                      aria-current={state.page?.id === page.id ? "page" : undefined}
                      onClick={() => void openExistingPage(page.id)}
                      disabled={state.saving}
                    >
                      <span className={styles.pageLinkHead}>
                        <strong title={page.title}>{page.title}</strong>
                        <span className={styles.kindBadge}>{page.kind}</span>
                      </span>
                      {page.summary && (
                        <small className={styles.pageSummary}>
                          <HighlightedSnippet text={page.summary} query={state.query} ranges={page.highlights} />
                        </small>
                      )}
                      {page.line !== null && (
                        <small className={styles.pageMetaLine}>
                          {page.heading} · {tx`Line ${page.line}`}
                        </small>
                      )}
                    </button>
                  </li>
                ))}
              </ul>
            </div>
          </aside>

          <main className={styles.editor}>
            {!state.draft ? (
              <div className={styles.emptyPane}>
                <EmptyState title={tx("Open a Wiki page")}>
                  {tx("Select a page to read, edit and explore its connections.")}
                </EmptyState>
                {writable && (
                  <Button variant="primary" size="small" onClick={() => void createNewPage()}>
                    <span className={styles.btnContent}>
                      <Icon name="plus" size={13} />
                      {tx("New Wiki Page")}
                    </span>
                  </Button>
                )}
              </div>
            ) : (
              <>
                <div className={styles.editorBar}>
                  <div className={styles.editorBarGroup}>
                    <div className={styles.modeSwitch} role="group" aria-label={tx("Preview")}>
                      <button
                        type="button"
                        className={styles.modeBtn}
                        aria-pressed={preview}
                        onClick={() => setPreview(true)}
                      >
                        <Icon name="eye" size={13} />
                        <span>{tx("Preview")}</span>
                      </button>
                      <button
                        type="button"
                        className={styles.modeBtn}
                        aria-pressed={!preview}
                        onClick={() => setPreview(false)}
                      >
                        <Icon name="edit" size={13} />
                        <span>{tx("Edit")}</span>
                      </button>
                    </div>
                    <Button
                      variant="primary"
                      size="small"
                      disabled={!writable || !state.draft.title.trim() || state.saving || (!state.dirty && !!state.page)}
                      onClick={() => void saveKnowledge()}
                    >
                      {state.saving ? tx("Saving…") : tx("Save")}
                    </Button>
                    {state.dirty && (
                      <span role="status" className={styles.dirtyBadge}>
                        {tx("Unsaved changes")}
                      </span>
                    )}
                  </div>
                  <div className={styles.editorBarGroup}>
                    {state.page && (
                      <Button
                        variant="secondary"
                        size="small"
                        onClick={() => void showKnowledgeGraph(state.page!.id)}
                      >
                        <span className={styles.btnContent}>
                          <Icon name="layers" size={13} />
                          {tx("Show in Graph")}
                        </span>
                      </Button>
                    )}
                    {state.page && (
                      <Button
                        variant="ghost"
                        size="small"
                        aria-pressed={inspectorOpen}
                        title={inspectorOpen ? tx("Hide inspector") : tx("Show inspector")}
                        onClick={() => setInspectorOpen((open) => !open)}
                      >
                        <span className={styles.btnContent}>
                          <Icon name="info" size={13} />
                          {tx("Inspector")}
                        </span>
                      </Button>
                    )}
                    {state.page && (
                      <Button
                        variant="destructive"
                        size="small"
                        disabled={!writable || state.saving}
                        onClick={() => void deleteKnowledgePage()}
                      >
                        <span className={styles.btnContent}>
                          <Icon name="trash" size={13} />
                          {tx("Delete")}
                        </span>
                      </Button>
                    )}
                  </div>
                </div>

                {state.stale && (
                  <div role="status" className={styles.notice}>
                    <span className={styles.noticeText}>
                      <Icon name="warning" size={14} className={styles.noticeIcon} />
                      {tx(
                        "The knowledge base changed. Reload this page to see the latest revision; your draft is preserved.",
                      )}
                    </span>
                    {state.page && (
                      <Button variant="secondary" size="small" onClick={() => void openExistingPage(state.page!.id)}>
                        {tx("Reload Page")}
                      </Button>
                    )}
                  </div>
                )}

                <div className={styles.editorBody}>
                  {preview ? (
                    <article className={styles.readerWrap}>
                      <div className={styles.readerHeader}>
                        <div className={styles.readerTitleRow}>
                          <h1 className={styles.readerTitle}>{state.draft.title.trim() || tx("Untitled page")}</h1>
                          <span className={styles.kindBadge}>{state.draft.kind ?? "concept"}</span>
                        </div>
                        {state.draft.summary && <p className={styles.readerSummary}>{state.draft.summary}</p>}
                        {state.page && (
                          <div className={styles.readerMeta}>
                            <span className={styles.revision}>r{state.page.rev}</span>
                            <span>{state.page.updatedAt}</span>
                            {state.page.updatedBy && <span>· {state.page.updatedBy}</span>}
                          </div>
                        )}
                        {((state.draft.tags?.length ?? 0) > 0 || (state.draft.aliases?.length ?? 0) > 0) && (
                          <div className={styles.tagRow}>
                            {(state.draft.tags ?? []).map((tag) => (
                              <span key={`tag:${tag}`} className={styles.tagChip}>
                                <Icon name="tag" size={11} />
                                {tag}
                              </span>
                            ))}
                            {(state.draft.aliases ?? []).map((alias) => (
                              <span key={`alias:${alias}`} className={styles.aliasChip} title={tx("Aliases")}>
                                {alias}
                              </span>
                            ))}
                          </div>
                        )}
                      </div>
                      <WikiPreview
                        key={`${state.space}:${state.page?.id ?? "draft"}:${state.page?.rev ?? 0}`}
                        space={state.space}
                        page={state.page}
                        pages={state.pages}
                        text={state.draft.body}
                        outgoing={connections?.outgoing}
                        anchor={wikiAnchor}
                        onOpen={(id, anchor) => void openLinkedPage(id, anchor)}
                      />
                    </article>
                  ) : (
                    <fieldset disabled={!writable || state.saving} className={styles.fields}>
                      <label>
                        {tx("Title")}
                        <Input value={state.draft.title} onChange={(e) => editKnowledge({ title: e.target.value })} />
                      </label>
                      <label>
                        {tx("Page type")}
                        <Select
                          value={state.draft.kind ?? "concept"}
                          options={kinds.map((kind) => ({ value: kind, label: kind }))}
                          onChange={(kind) => editKnowledge({ kind })}
                        />
                      </label>
                      <label className={styles.fullSpan}>
                        {tx("Summary")}
                        <Input
                          value={state.draft.summary ?? ""}
                          onChange={(e) => editKnowledge({ summary: e.target.value })}
                        />
                      </label>
                      <CommaField
                        key={`tags:${state.page?.id}:${state.page?.rev}`}
                        label={tx("Tags (comma separated)")}
                        values={state.draft.tags ?? []}
                        onChange={(tags) => editKnowledge({ tags })}
                      />
                      <CommaField
                        key={`aliases:${state.page?.id}:${state.page?.rev}`}
                        label={tx("Aliases (comma separated)")}
                        values={state.draft.aliases ?? []}
                        onChange={(aliases) => editKnowledge({ aliases })}
                      />
                      <label className={styles.body}>
                        {tx("Markdown")}
                        <textarea
                          value={state.draft.body}
                          spellCheck={false}
                          onChange={(e) => editKnowledge({ body: e.target.value })}
                        />
                      </label>
                    </fieldset>
                  )}
                </div>
              </>
            )}
          </main>

          {showInspector && state.page && (
            <aside className={styles.inspector} aria-label={tx("Inspector")}>
              <div className={styles.inspectorCard}>
                <KnowledgeConnections
                  connections={connections}
                  loading={detailsLoading}
                  stale={!!connections && !pageCurrent}
                  error={samePage ? pageDetails.error : null}
                  onRetry={() => setDetailsRetry((n) => n + 1)}
                  onOpen={(id, anchor) => void openLinkedPage(id, anchor)}
                />
              </div>
              <details open className={styles.inspectorCard}>
                <summary>{tx("Local graph")}</summary>
                <KnowledgeGraph
                  key={state.page.id}
                  space={state.space}
                  root={state.page.id}
                  compact
                  revision={state.pages}
                  onOpen={(id) => void openLinkedPage(id)}
                />
              </details>
              <details className={styles.inspectorCard}>
                <summary>
                  {tx("Revisions")} ({revisions.length})
                </summary>
                <ol className={styles.revisionList}>
                  {revisions.map((revision) => (
                    <li key={revision.rev} className={styles.revisionItem}>
                      <span className={styles.revision}>r{revision.rev}</span>
                      <span>
                        {revision.at} · {revision.by}
                      </span>
                    </li>
                  ))}
                </ol>
              </details>
            </aside>
          )}
        </div>
      )}

      {state.tab === "lint" && (
        <div className={styles.report}>
          <div className={styles.reportInner}>
            {detailsLoading && <p role="status">{tx("Checking knowledge…")}</p>}
            {lint && (
              <>
                <div className={styles.statGrid}>
                  <div className={clsx(styles.statCard, lint.unresolved.length > 0 ? styles.statWarn : styles.statOk)}>
                    <span className={styles.statLabel}>{tx("Unresolved links")}</span>
                    <span className={styles.statValue}>{lint.unresolved.length}</span>
                  </div>
                  <div className={clsx(styles.statCard, lint.orphans.length > 0 ? styles.statWarn : styles.statOk)}>
                    <span className={styles.statLabel}>{tx("Orphan pages")}</span>
                    <span className={styles.statValue}>{lint.orphans.length}</span>
                  </div>
                  <div className={clsx(styles.statCard, lint.unsourced.length > 0 ? styles.statWarn : styles.statOk)}>
                    <span className={styles.statLabel}>{tx("Pages without sources")}</span>
                    <span className={styles.statValue}>{lint.unsourced.length}</span>
                  </div>
                  <div className={clsx(styles.statCard, lint.stale.length > 0 ? styles.statWarn : styles.statOk)}>
                    <span className={styles.statLabel}>{tx("Pages not updated for 180 days")}</span>
                    <span className={styles.statValue}>{lint.stale.length}</span>
                  </div>
                </div>
                {lintIssueCount === 0 ? (
                  <div className={styles.sectionCard}>
                    <p className={styles.emptyInline}>{tx("No structural issues found.")}</p>
                  </div>
                ) : (
                  <div className={styles.cardGrid}>
                    <section className={styles.sectionCard}>
                      <div className={styles.sectionCardHeader}>
                        <h3>{tx("Unresolved links")}</h3>
                        <span className={styles.countPill}>{lint.unresolved.length}</span>
                      </div>
                      {lint.unresolved.length === 0 ? (
                        <p className={styles.emptyInline}>{tx("No items")}</p>
                      ) : (
                        <ul className={styles.list}>
                          {lint.unresolved.map(([name, count]) => (
                            <li key={name}>
                              <Button variant="ghost" size="small" onClick={() => void openExistingPage(name)}>
                                {name} · {count}
                              </Button>
                            </li>
                          ))}
                        </ul>
                      )}
                    </section>
                    <section className={styles.sectionCard}>
                      <div className={styles.sectionCardHeader}>
                        <h3>{tx("Orphan pages")}</h3>
                        <span className={styles.countPill}>{lint.orphans.length}</span>
                      </div>
                      {lint.orphans.length === 0 ? (
                        <p className={styles.emptyInline}>{tx("No items")}</p>
                      ) : (
                        <ul className={styles.list}>
                          {lint.orphans.map((page) => (
                            <li key={page.id}>
                              <Button variant="ghost" size="small" onClick={() => void openExistingPage(page.id)}>
                                {page.title}
                              </Button>
                            </li>
                          ))}
                        </ul>
                      )}
                    </section>
                    <section className={styles.sectionCard}>
                      <div className={styles.sectionCardHeader}>
                        <h3>{tx("Pages without sources")}</h3>
                        <span className={styles.countPill}>{lint.unsourced.length}</span>
                      </div>
                      {lint.unsourced.length === 0 ? (
                        <p className={styles.emptyInline}>{tx("No items")}</p>
                      ) : (
                        <ul className={styles.list}>
                          {lint.unsourced.map((page) => (
                            <li key={page.id}>
                              <Button variant="ghost" size="small" onClick={() => void openExistingPage(page.id)}>
                                {page.title}
                              </Button>
                            </li>
                          ))}
                        </ul>
                      )}
                    </section>
                    <section className={styles.sectionCard}>
                      <div className={styles.sectionCardHeader}>
                        <h3>{tx("Pages not updated for 180 days")}</h3>
                        <span className={styles.countPill}>{lint.stale.length}</span>
                      </div>
                      {lint.stale.length === 0 ? (
                        <p className={styles.emptyInline}>{tx("No items")}</p>
                      ) : (
                        <ul className={styles.list}>
                          {lint.stale.map((page) => (
                            <li key={page.id}>
                              <Button variant="ghost" size="small" onClick={() => void openExistingPage(page.id)}>
                                {page.title}
                              </Button>
                            </li>
                          ))}
                        </ul>
                      )}
                    </section>
                  </div>
                )}
              </>
            )}
          </div>
        </div>
      )}

      {state.tab === "log" && (
        <div className={styles.report}>
          <div className={styles.reportInner}>
            {detailsLoading && <p role="status">{tx("Loading log…")}</p>}
            {!detailsLoading && log.length === 0 && <EmptyState title={tx("No knowledge changes yet")} />}
            <ol className={styles.logList}>
              {log.map((entry) => (
                <li key={entry.id} className={styles.logCard}>
                  <div className={styles.logCardHead}>
                    <h3>{entry.title}</h3>
                    <span className={styles.logMeta}>
                      <span className={styles.opBadge}>{entry.op}</span>
                      <span>{entry.at}</span>
                    </span>
                  </div>
                  {entry.pages.length > 0 && (
                    <ul className={styles.logPages}>
                      {entry.pages.map((id) => (
                        <li key={id}>
                          <Button variant="secondary" size="small" onClick={() => void openExistingPage(id)}>
                            {state.pages.find((page) => page.id === id)?.title ?? id}
                          </Button>
                        </li>
                      ))}
                    </ul>
                  )}
                </li>
              ))}
            </ol>
          </div>
        </div>
      )}
    </section>
  );
}
