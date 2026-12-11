import { useEffect, useState } from "react";
import clsx from "clsx";
import { Button, EmptyState, Icon, Input, Select } from "dishui/host";
import type { WikiOperationPreview, WikiPage, WikiSource } from "@/bindings";
import { call, commands, onIdeEvent } from "@/platform/ipc";
import { executeAction } from "@/platform/actions";
import { tx } from "@/platform/i18n";
import { confirm } from "@/workbench/messages";
import { startWikiWorkflow } from "./agentWorkflows";
import styles from "./Knowledge.module.css";

export function SourcesPanel({ space, writable, canRun }: { space: string; writable: boolean; canRun: boolean }) {
  const [sourceList, setSourceList] = useState<{ space: string; revision: number; rows: WikiSource[] } | null>(null);
  const [kind, setKind] = useState("clip");
  const [uri, setUri] = useState("");
  const [title, setTitle] = useState("");
  const [text, setText] = useState("");
  const [selected, setSelected] = useState<string | null>(null);
  const [sourcePreview, setSourcePreview] = useState<{ space: string; id: string; text: string } | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [revision, setRevision] = useState(0);
  const loading = sourceList?.space !== space || sourceList.revision !== revision;
  const sources = sourceList?.space === space ? sourceList.rows : [];
  const sourceText = sourcePreview?.space === space && sourcePreview.id === selected ? sourcePreview.text : null;

  useEffect(
    () =>
      onIdeEvent("wikiChanged", (event) => {
        if (event.space === space) setRevision((n) => n + 1);
      }),
    [space],
  );
  useEffect(() => {
    let active = true;
    void call(commands.wikiSources(space))
      .then((rows) => {
        if (active) setSourceList({ space, revision, rows });
      })
      .catch((e: unknown) => {
        if (active) {
          setSourceList({ space, revision, rows: [] });
          setError(String(e));
        }
      });
    return () => {
      active = false;
    };
  }, [space, revision]);
  useEffect(() => {
    let active = true;
    if (selected)
      void call(commands.wikiSourceText(space, selected))
        .then((loaded) => {
          if (active) setSourcePreview({ space, id: selected, text: loaded });
        })
        .catch((e: unknown) => {
          if (active) {
            setSourcePreview({ space, id: selected, text: "" });
            setError(String(e));
          }
        });
    return () => {
      active = false;
    };
  }, [space, selected]);

  async function add() {
    setBusy(true);
    setError(null);
    try {
      const input = {
        kind,
        uri: uri || null,
        title: title || null,
        text: kind === "clip" || kind === "file" ? text : null,
      };
      const source = await call(
        kind === "url" ? commands.wikiAddUrl(space, input) : commands.wikiAddSource(space, input),
      );
      setSelected(source.id);
      setText("");
      setRevision((n) => n + 1);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }

  async function ingest(id: string) {
    setBusy(true);
    setError(null);
    try {
      await startWikiWorkflow("ingest", space, id);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }

  async function selectFile(file: File | undefined) {
    if (!file) return;
    setBusy(true);
    setError(null);
    try {
      if (file.size > 8 * 1024 * 1024) throw new Error(tx("Wiki sources are limited to 8 MiB"));
      const content = new TextDecoder("utf-8", { fatal: true }).decode(await file.arrayBuffer());
      setUri(file.name);
      setTitle(file.name);
      setText(content);
    } catch (e) {
      setText("");
      setUri("");
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className={styles.report}>
      <div className={styles.reportInner}>
        {error && (
          <p role="alert" className={styles.error}>
            {error}
          </p>
        )}
        {!canRun && (
          <div className={styles.notice}>
            <span className={styles.noticeText}>
              <Icon name="warning" size={14} className={styles.noticeIcon} />
              {tx("Open and trust a project to run Wiki Agent workflows or import project documents and URLs.")}
            </span>
          </div>
        )}
        <div className={styles.splitPanel}>
          <div className={styles.panelColumn}>
            <section className={styles.card}>
              <h3>{tx("Add a source")}</h3>
              <fieldset disabled={!writable || busy} className={styles.fields}>
                <label>
                  {tx("Source type")}
                  <Select
                    value={kind}
                    onChange={(value) => {
                      setKind(value);
                      setText("");
                      setUri("");
                    }}
                    options={[
                      { value: "clip", label: tx("Clipping") },
                      { value: "file", label: tx("File") },
                      { value: "url", label: "URL" },
                      { value: "project_doc", label: tx("Project document") },
                      { value: "agent_task", label: tx("Agent conversation") },
                    ]}
                  />
                </label>
                <label>
                  {tx("Title")}
                  <Input value={title} onChange={(e) => setTitle(e.target.value)} />
                </label>
                {kind === "file" && (
                  <label className={styles.body}>
                    {tx("Choose document")}
                    <input
                      type="file"
                      accept=".md,.mdx,.txt,.html,.htm"
                      onChange={(e) => void selectFile(e.target.files?.[0])}
                    />
                  </label>
                )}
                {kind !== "clip" && kind !== "file" && (
                  <label className={styles.body}>
                    {kind === "agent_task"
                      ? tx("Agent task ID")
                      : kind === "url"
                        ? "URL"
                        : tx("Project file path (.md, .mdx, .txt, .html)")}
                    <Input value={uri} onChange={(e) => setUri(e.target.value)} />
                  </label>
                )}
                {kind === "clip" && (
                  <label className={styles.body}>
                    {tx("Source text")}
                    <textarea value={text} onChange={(e) => setText(e.target.value)} />
                  </label>
                )}
                <div className={styles.fullSpan}>
                  <Button
                    variant="primary"
                    size="small"
                    disabled={
                      !(kind === "clip" || kind === "file" ? text : uri).trim() ||
                      (!canRun && kind !== "clip" && kind !== "file")
                    }
                    onClick={() => void add()}
                  >
                    {busy ? tx("Working…") : tx("Add Source")}
                  </Button>
                </div>
              </fieldset>
              <p className={styles.cardHint}>
                {tx(
                  "Sources are immutable. Selected files are uploaded to the current host; project paths are read from the open project. Supported text is UTF-8, up to 8 MiB.",
                )}
              </p>
            </section>

            <section className={styles.card}>
              <div className={styles.sectionCardHeader}>
                <h3>{tx("Wiki sources")}</h3>
                <span className={styles.countPill}>{sources.length}</span>
              </div>
              {loading && <p role="status">{tx("Loading sources…")}</p>}
              {!loading && sources.length === 0 && (
                <EmptyState title={tx("No sources yet")}>
                  {tx("Add a clipping, document or URL, then start Ingest.")}
                </EmptyState>
              )}
              <ul className={styles.list}>
                {sources.map((source) => (
                  <li
                    key={source.id}
                    className={clsx(styles.sourceRow, selected === source.id && styles.sourceRowActive)}
                  >
                    <Button variant="ghost" size="small" onClick={() => setSelected(source.id)}>
                      {source.title ?? source.uri ?? source.id}
                    </Button>
                    <span>
                      {source.kind} · {source.bytes.toLocaleString()} B
                    </span>
                    <Button
                      variant="secondary"
                      size="small"
                      disabled={!writable || !canRun || busy}
                      onClick={() => void ingest(source.id)}
                    >
                      {tx("Wiki: Ingest")}
                    </Button>
                  </li>
                ))}
              </ul>
            </section>
          </div>

          <section className={styles.card}>
            {selected ? (
              <details open>
                <summary>{tx("Extracted source text")}</summary>
                <pre className={styles.sourceText}>{sourceText ?? tx("Loading source…")}</pre>
              </details>
            ) : (
              <EmptyState title={tx("Extracted source text")}>
                {tx("Select a source to inspect its extracted text.")}
              </EmptyState>
            )}
          </section>
        </div>
      </div>
    </div>
  );
}

function revisionText(page: WikiPage | null): string {
  if (!page) return "";
  return `---\ntitle: ${JSON.stringify(page.title)}\ntype: ${page.kind}\ntags: ${JSON.stringify(page.tags)}\naliases: ${JSON.stringify(page.aliases)}\nsources: ${JSON.stringify(page.sources)}\nsummary: ${JSON.stringify(page.summary)}\n---\n\n${page.body}`;
}

export function OperationsPanel({ space, writable }: { space: string; writable: boolean }) {
  const [operationList, setOperationList] = useState<{ space: string; revision: number; ids: string[] } | null>(null);
  const [selected, setSelected] = useState("");
  const [operationPreview, setOperationPreview] = useState<{
    space: string;
    selected: string;
    revision: number;
    value: WikiOperationPreview;
  } | null>(null);
  const [revision, setRevision] = useState(0);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState("");
  const loading = operationList?.space !== space || operationList.revision !== revision;
  const ids = operationList?.space === space ? operationList.ids : [];
  const preview =
    operationPreview?.space === space &&
    operationPreview.selected === selected &&
    operationPreview.revision === revision
      ? operationPreview.value
      : null;

  useEffect(
    () =>
      onIdeEvent("wikiChanged", (event) => {
        if (event.space === space) setRevision((n) => n + 1);
      }),
    [space],
  );
  useEffect(() => {
    let active = true;
    void call(commands.wikiOperations(space))
      .then((loadedIds) => {
        if (active) setOperationList({ space, revision, ids: loadedIds });
      })
      .catch((e: unknown) => {
        if (active) {
          setOperationList({ space, revision, ids: [] });
          setError(String(e));
        }
      });
    return () => {
      active = false;
    };
  }, [space, revision]);
  useEffect(() => {
    let active = true;
    if (selected)
      void call(commands.wikiOperationPreview(selected))
        .then((value) => {
          if (active) setOperationPreview({ space, selected, revision, value });
        })
        .catch((e: unknown) => {
          if (active) setError(String(e));
        });
    return () => {
      active = false;
    };
  }, [space, selected, revision]);

  async function decide(rollback: boolean) {
    if (!preview || busy) return;
    if (
      rollback &&
      !(await confirm({
        title: tx("Roll Back Wiki Operation"),
        message: tx`Restore all ${preview.pages.length} pages changed by operation ${preview.opId}? Later edits prevent rollback.`,
        ok: tx("Roll Back"),
        icon: "warning",
      }))
    )
      return;
    setBusy(true);
    setError(null);
    try {
      if (rollback) await call(commands.wikiRollback(preview.opId));
      else await call(commands.wikiOperationAccept(preview.opId));
      setRevision((n) => n + 1);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }

  async function share(importing: boolean) {
    setBusy(true);
    setError(null);
    setNotice("");
    try {
      if (importing) {
        const result = await call(commands.wikiTeamImport(space));
        setNotice(
          tx`${result.imported.length} pages imported; ${result.conflicts.length} conflict pages; ${result.unchanged} unchanged.`,
        );
        setSelected(result.opId);
      } else {
        const files = await call(commands.wikiTeamExport(space));
        setNotice(tx`${files.length} Markdown files exported to .thoughtworks/wiki/.`);
      }
      setRevision((n) => n + 1);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className={styles.report}>
      <div className={styles.reportInner}>
        {space !== "global" && (
          <section className={styles.card}>
            <div className={styles.editorBarGroup}>
              <Button variant="secondary" size="small" disabled={!writable || busy} onClick={() => void share(false)}>
                {tx("Export Team Wiki")}
              </Button>
              <Button variant="secondary" size="small" disabled={!writable || busy} onClick={() => void share(true)}>
                {tx("Import Team Wiki")}
              </Button>
              <span className={styles.cardHint}>
                {tx(".thoughtworks/wiki/ · conflicts are kept as separate pages for Lint")}
              </span>
            </div>
          </section>
        )}
        {notice && <p role="status">{notice}</p>}
        {error && (
          <p role="alert" className={styles.error}>
            {error}
          </p>
        )}
        <section className={styles.card}>
          <div className={styles.editorBarGroup}>
            <Select
              aria-label={tx("Wiki operation")}
              value={selected}
              onChange={setSelected}
              options={[
                { value: "", label: tx("Select an operation") },
                ...ids.map((id) => ({ value: id, label: id })),
              ]}
            />
            <Button
              variant="secondary"
              size="small"
              onClick={() => setRevision((n) => n + 1)}
              disabled={loading || busy}
            >
              {tx("Refresh")}
            </Button>
          </div>
          {loading && <p role="status">{tx("Loading operations…")}</p>}
          {!loading && ids.length === 0 && (
            <EmptyState title={tx("No Wiki operations yet")}>
              {tx("Start Ingest or save an Agent answer to review its changes here.")}
            </EmptyState>
          )}
          {preview && (
            <>
              <div className={styles.editorBarGroup}>
                <p role="status" className={styles.cardHint}>
                  {tx("Status")}: {preview.status} · {preview.pages.length} {tx("pages")}
                </p>
                <Button
                  variant="primary"
                  size="small"
                  disabled={!writable || busy || preview.status !== "pending"}
                  onClick={() => void decide(false)}
                >
                  {tx("Accept Operation")}
                </Button>
                <Button
                  variant="destructive"
                  size="small"
                  disabled={!writable || busy || preview.status === "rolled_back"}
                  onClick={() => void decide(true)}
                >
                  {tx("Roll Back Operation")}
                </Button>
              </div>
              <ul className={styles.list}>
                {preview.pages.map((change) => (
                  <li key={change.pageId} className={styles.sourceRow}>
                    <span>{change.after?.title ?? change.before?.title ?? change.pageId}</span>
                    <span className={styles.kindBadge}>
                      {change.before ? (change.after ? tx("Changed") : tx("Deleted")) : tx("Created")}
                    </span>
                    <Button
                      variant="secondary"
                      size="small"
                      onClick={() =>
                        void executeAction("diff.compareTexts", {
                          path: `${change.pageId}.md`,
                          title: change.after?.title ?? change.before?.title ?? change.pageId,
                          left: { text: revisionText(change.before), label: tx("Before operation") },
                          right: { text: revisionText(change.after), label: tx("After operation") },
                        })
                      }
                    >
                      {tx("Show Diff")}
                    </Button>
                  </li>
                ))}
              </ul>
            </>
          )}
        </section>
      </div>
    </div>
  );
}
