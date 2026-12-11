//! The LLM Wiki (plans/4.md §4, §5): one knowledge base per host (`<data>/wiki.duckdb`),
//! shared by every window. A window reaches the global space and, with a project open, that
//! project's space (`project:<key>`); writing a project space needs the project trusted.
//! Every write tells the windows showing the space ([`IdeEvent::WikiChanged`]).

use crate::{Host, Project};
use ide_command::command;
use ide_core::error::ErrorKind;
use ide_core::{IdeError, IdeEvent, IdeResult};
use ide_store::wiki::{
    LocalGraph, SearchHit, WikiConnections, WikiGraphFilters, WikiLintReport, WikiLogEntry, WikiPage,
    WikiPageInput, WikiPageSummary, WikiRepo, WikiRevision, WikiSpace,
};
use std::sync::Arc;

#[path = "wiki_embeddings.rs"]
mod embeddings;
pub mod team;
pub mod workflows;

/// Id of the person's own space.
pub const GLOBAL: &str = "global";
const GLOBAL_TITLE: &str = "Global";
/// Who the person's own edits are recorded as.
const BY_USER: &str = "user";
/// The longest link path [`path`] looks for.
const MAX_PATH_DEPTH: i32 = 8;
const MAX_LOCAL_DEPTH: u32 = 5;
const MAX_GRAPH_NODES: u32 = 5000;
const MAX_RESULTS: u32 = 200;

/// A page linking to another, at the line of the link.
#[derive(Clone, Debug, PartialEq, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct WikiBacklink {
    pub page_id: String,
    pub title: String,
    /// 1-based line of the link in the linking page.
    pub line: i32,
}

impl Host {
    /// The knowledge base, opened on first use; in memory (with a warning) when its file
    /// cannot be opened.
    pub fn wiki(&self) -> &WikiRepo {
        self.wiki.get_or_init(|| {
            let store = ide_store::open_wiki(&self.data_dir).unwrap_or_else(|error| {
                tracing::warn!(%error, "cannot open the knowledge base; using an in-memory one");
                ide_store::memory_wiki()
            });
            let repo = WikiRepo::new_with_index_dir(store, &self.local_data_dir.join("wiki-index"));
            embeddings::start(self, repo.clone());
            repo
        })
    }
}

/// The project (not LightEdit) open in `window`.
fn window_project(host: &Host, window: &str) -> Option<Arc<Project>> {
    host.project(window).ok().filter(|p| !p.light)
}

/// The id of `project`'s space.
pub fn project_space(project: &Project) -> String {
    format!("project:{}", ide_store::project_key(&project.root))
}

fn unreachable_space(space: &str) -> IdeError {
    IdeError::new(ErrorKind::PermissionDenied, format!("the wiki space {space} is not open in this window"))
}

/// Refuses a space `window` cannot reach; for a write, a project space also needs the
/// project trusted.
pub fn check(host: &Host, window: &str, space: &str, write: bool) -> IdeResult<()> {
    if space == GLOBAL {
        return Ok(());
    }
    match window_project(host, window) {
        Some(p) if project_space(&p) == space => {
            if write {
                p.require_trust()
            } else {
                Ok(())
            }
        }
        _ => Err(unreachable_space(space)),
    }
}

fn ensure_project(repo: &WikiRepo, project: &Project) -> IdeResult<WikiSpace> {
    let title = project.root.file_name().map_or_else(|| project.root.to_string_lossy(), |n| n.to_string_lossy());
    Ok(repo.ensure_space("project", &ide_store::project_key(&project.root), &title)?)
}

/// Creates `space` (with its schema page) before its first write.
fn ensure(host: &Host, window: &str, space: &str) -> IdeResult<()> {
    if space == GLOBAL {
        host.wiki().ensure_space("global", "", GLOBAL_TITLE)?;
    } else {
        let project = window_project(host, window)
            .filter(|p| project_space(p) == space)
            .ok_or_else(|| unreachable_space(space))?;
        ensure_project(host.wiki(), &project)?;
    }
    Ok(())
}

/// Tells the windows showing `space` that it changed: every project window for the global
/// space, the project's windows for a project space, and the calling window.
pub fn changed(host: &Host, window: &str, space: &str) {
    let event = IdeEvent::WikiChanged { space: space.to_owned() };
    let caller = host.project(window).ok();
    let mut told_caller = false;
    for project in host.projects() {
        if space == GLOBAL || project_space(&project) == space {
            told_caller |= caller.as_ref().is_some_and(|c| Arc::ptr_eq(c, &project));
            project.sink.emit(event.clone());
        }
    }
    if !told_caller {
        host.window_sink(window).emit(event);
    }
}

/// A page by id, readable from `window`.
fn readable_page(host: &Host, window: &str, id: &str) -> IdeResult<WikiPage> {
    let page = host.wiki().page(id)?.ok_or_else(|| IdeError::not_found(format!("no wiki page {id}")))?;
    check(host, window, &page.space_id, false)?;
    Ok(page)
}

/// The spaces `window` reaches, created on first use: `global`, and its project's.
pub fn spaces(host: &Host, window: &str) -> IdeResult<Vec<WikiSpace>> {
    let repo = host.wiki();
    let info = repo.store().info()?;
    let notice = if !repo.store().is_persistent() {
        Some("The knowledge database could not be opened. Changes in this session will not survive restart. Check the application log and database permissions.".to_owned())
    } else if info.read_only {
        Some(
            "The knowledge database has a newer schema and is read-only. Upgrade ThoughtWorks before editing pages."
                .to_owned(),
        )
    } else {
        info.recovered_from.map(|backup| format!("The knowledge database was recovered from {backup}. Review recent pages; the damaged database was preserved."))
    };
    if let Some(body) = notice {
        host.window_sink(window).emit(IdeEvent::Notify {
            level: ide_core::event::NotifyLevel::Warning,
            title: "Knowledge storage needs attention".into(),
            body: Some(body),
        });
    }
    let mut out = vec![repo.ensure_space("global", "", GLOBAL_TITLE)?];
    if let Some(project) = window_project(host, window) {
        out.push(ensure_project(repo, &project)?);
    }
    Ok(out)
}

/// `index.md`: every page of the space by kind.
pub fn index(host: &Host, window: &str, space: String) -> IdeResult<Vec<WikiPageSummary>> {
    check(host, window, &space, false)?;
    Ok(host.wiki().index(&space)?)
}

/// A page of the space by id, else by slug, title or alias (as a `[[link]]` resolves).
pub fn page(host: &Host, window: &str, space: String, name_or_id: String) -> IdeResult<Option<WikiPage>> {
    check(host, window, &space, false)?;
    let repo = host.wiki();
    if let Some(page) = repo.page(&name_or_id)?.filter(|p| p.space_id == space) {
        return Ok(Some(page));
    }
    Ok(repo.resolve(&space, &name_or_id)?)
}

/// Creates or updates a page of `space` as `by`, as part of operation `op_id`.
pub fn write(
    host: &Host,
    window: &str,
    space: &str,
    input: WikiPageInput,
    by: &str,
    op_id: Option<&str>,
) -> IdeResult<WikiPage> {
    check(host, window, space, true)?;
    ensure(host, window, space)?;
    if !input.sources.is_empty() {
        let sources = host.wiki().sources(space)?;
        if input.sources.iter().any(|id| !sources.iter().any(|source| &source.id == id)) {
            return Err(IdeError::invalid("Page sources must belong to this knowledge space"));
        }
    }
    let page = host.wiki().write_page(space, input, by, op_id)?;
    changed(host, window, space);
    Ok(page)
}

/// The person saves a page (`input.id` empty creates one).
pub fn save(host: &Host, window: &str, space: String, input: WikiPageInput) -> IdeResult<WikiPage> {
    write(host, window, &space, input, BY_USER, None)
}

/// Removes a page (its revisions stay, so it can be restored by a rollback).
pub fn delete(host: &Host, window: &str, id: String) -> IdeResult<()> {
    let repo = host.wiki();
    let Some(page) = repo.page(&id)? else { return Ok(()) };
    check(host, window, &page.space_id, true)?;
    repo.delete_page(&id, BY_USER, None)?;
    changed(host, window, &page.space_id);
    Ok(())
}

/// Hybrid search (BM25, vectors when embeddings exist, fuzzy titles) in the space.
pub fn search(host: &Host, window: &str, space: String, query: String, limit: u32) -> IdeResult<Vec<SearchHit>> {
    check(host, window, &space, false)?;
    embeddings::search(host, &space, &query, limit.clamp(1, MAX_RESULTS) as usize)
}

/// The pages linking to `page_id`, with the line of each link.
pub fn backlinks(host: &Host, window: &str, page_id: String) -> IdeResult<Vec<WikiBacklink>> {
    readable_page(host, window, &page_id)?;
    Ok(host
        .wiki()
        .graph()
        .backlinks(&page_id)?
        .into_iter()
        .map(|(page_id, title, line)| WikiBacklink { page_id, title, line })
        .collect())
}

pub fn connections(host: &Host, window: &str, page_id: String) -> IdeResult<WikiConnections> {
    readable_page(host, window, &page_id)?;
    Ok(host.wiki().graph().connections(&page_id)?)
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct WikiGraphOptions {
    pub root: Option<String>,
    pub depth: u32,
    pub ghosts: bool,
    pub max_nodes: u32,
    pub filters: Option<WikiGraphFilters>,
}

/// The space's link graph (`root` None), or the pages within `depth` links of `root`.
pub fn graph(
    host: &Host,
    window: &str,
    space: String,
    options: WikiGraphOptions,
) -> IdeResult<LocalGraph> {
    check(host, window, &space, false)?;
    let WikiGraphOptions { root, depth, ghosts, max_nodes, filters } = options;
    let repo = host.wiki();
    let max_nodes = max_nodes.clamp(1, MAX_GRAPH_NODES) as usize;
    match root {
        None => Ok(repo.graph().global(&space, ghosts, max_nodes, filters.as_ref())?),
        Some(root) => {
            if readable_page(host, window, &root)?.space_id != space {
                return Err(IdeError::not_found(format!("no wiki page {root} in {space}")));
            }
            Ok(repo.graph().local(&space, &root, depth.min(MAX_LOCAL_DEPTH) as i32, ghosts, max_nodes, filters.as_ref())?)
        }
    }
}

/// The shortest link path between two pages of the space (either direction), as page ids.
pub fn path(host: &Host, window: &str, space: String, from: String, to: String) -> IdeResult<Option<Vec<String>>> {
    check(host, window, &space, false)?;
    Ok(host.wiki().graph().path(&space, &from, &to, MAX_PATH_DEPTH)?)
}

/// Orphans, unresolved links and unsourced pages: what a Lint starts from.
pub fn lint(host: &Host, window: &str, space: String) -> IdeResult<WikiLintReport> {
    check(host, window, &space, false)?;
    Ok(host.wiki().lint(&space)?)
}

/// The newest `log.md` entries, newest first.
pub fn log(host: &Host, window: &str, space: String, limit: u32) -> IdeResult<Vec<WikiLogEntry>> {
    check(host, window, &space, false)?;
    Ok(host.wiki().log_tail(&space, limit.clamp(1, MAX_RESULTS) as usize)?)
}

pub fn revisions(host: &Host, window: &str, page_id: String) -> IdeResult<Vec<WikiRevision>> {
    readable_page(host, window, &page_id)?;
    Ok(host.wiki().revisions(&page_id)?)
}

/// Undoes every page write of operation `op_id`; returns how many pages it restored. Refused
/// unless every space it wrote is one `window` may write (`global`, its trusted project's).
pub fn rollback(host: &Host, window: &str, op_id: String) -> IdeResult<usize> {
    let repo = host.wiki();
    let spaces = repo.op_spaces(&op_id)?;
    for space in &spaces {
        if space.is_empty() {
            return Err(IdeError::invalid(
                "the operation wrote a page that was deleted since, so where it belongs is unknown",
            ));
        }
        check(host, window, space, true)?;
    }
    let restored = repo.rollback(&op_id, BY_USER)?;
    for space in &spaces {
        changed(host, window, space);
    }
    Ok(restored)
}

/// Runs a store-backed command on the blocking pool (DuckDB calls block).
pub(crate) async fn run_blocking<T: Send + 'static>(
    host: &Arc<Host>,
    window: &str,
    f: impl FnOnce(&Host, &str) -> IdeResult<T> + Send + 'static,
) -> IdeResult<T> {
    let (h, w) = (host.clone(), window.to_owned());
    host.blocking(move || f(&h, &w)).await
}

/// `global` and, with a project open, the project's space (both created on first use).
#[command(trust = always)]
pub async fn wiki_spaces(host: &Arc<Host>, window: &str) -> IdeResult<Vec<WikiSpace>> {
    run_blocking(host, window, spaces).await
}

#[command(trust = always)]
pub async fn wiki_index(host: &Arc<Host>, window: &str, space: String) -> IdeResult<Vec<WikiPageSummary>> {
    run_blocking(host, window, move |h, w| index(h, w, space)).await
}

/// A page by id, else by slug, title or alias.
#[command(trust = always)]
pub async fn wiki_page(
    host: &Arc<Host>,
    window: &str,
    space: String,
    name_or_id: String,
) -> IdeResult<Option<WikiPage>> {
    run_blocking(host, window, move |h, w| page(h, w, space, name_or_id)).await
}

/// Saves the person's edit (`input.id` empty creates a page); a stale `baseRev` is refused.
#[command(trust = always)]
pub async fn wiki_save(host: &Arc<Host>, window: &str, space: String, input: WikiPageInput) -> IdeResult<WikiPage> {
    run_blocking(host, window, move |h, w| save(h, w, space, input)).await
}

#[command(trust = always)]
pub async fn wiki_delete(host: &Arc<Host>, window: &str, id: String) -> IdeResult<()> {
    run_blocking(host, window, move |h, w| delete(h, w, id)).await
}

#[command(trust = always)]
pub async fn wiki_search(
    host: &Arc<Host>,
    window: &str,
    space: String,
    query: String,
    limit: u32,
) -> IdeResult<Vec<SearchHit>> {
    run_blocking(host, window, move |h, w| search(h, w, space, query, limit)).await
}

#[command(trust = always)]
pub async fn wiki_backlinks(host: &Arc<Host>, window: &str, page_id: String) -> IdeResult<Vec<WikiBacklink>> {
    run_blocking(host, window, move |h, w| backlinks(h, w, page_id)).await
}

#[command(trust = always)]
pub async fn wiki_connections(host: &Arc<Host>, window: &str, page_id: String) -> IdeResult<WikiConnections> {
    run_blocking(host, window, move |h, w| connections(h, w, page_id)).await
}

/// The space's graph (`root` null), or the local graph within `depth` links of `root`.
#[command(trust = always)]
pub async fn wiki_graph(
    host: &Arc<Host>,
    window: &str,
    space: String,
    options: WikiGraphOptions,
) -> IdeResult<LocalGraph> {
    run_blocking(host, window, move |h, w| graph(h, w, space, options)).await
}

#[command(trust = always)]
pub async fn wiki_path(
    host: &Arc<Host>,
    window: &str,
    space: String,
    from: String,
    to: String,
) -> IdeResult<Option<Vec<String>>> {
    run_blocking(host, window, move |h, w| path(h, w, space, from, to)).await
}

#[command(trust = always)]
pub async fn wiki_lint(host: &Arc<Host>, window: &str, space: String) -> IdeResult<WikiLintReport> {
    run_blocking(host, window, move |h, w| lint(h, w, space)).await
}

#[command(trust = always)]
pub async fn wiki_log(host: &Arc<Host>, window: &str, space: String, limit: u32) -> IdeResult<Vec<WikiLogEntry>> {
    run_blocking(host, window, move |h, w| log(h, w, space, limit)).await
}

#[command(trust = always)]
pub async fn wiki_revisions(host: &Arc<Host>, window: &str, page_id: String) -> IdeResult<Vec<WikiRevision>> {
    run_blocking(host, window, move |h, w| revisions(h, w, page_id)).await
}

/// Undoes one operation (an agent's Ingest or Lint); returns how many pages it restored.
#[command(trust = always)]
pub async fn wiki_rollback(host: &Arc<Host>, window: &str, op_id: String) -> IdeResult<u32> {
    run_blocking(host, window, move |h, w| rollback(h, w, op_id).map(|n| n as u32)).await
}

ide_command::domain!(
    wiki:
    wiki_backlinks,
    wiki_connections,
    wiki_delete,
    wiki_graph,
    wiki_index,
    wiki_lint,
    wiki_log,
    wiki_page,
    wiki_path,
    wiki_revisions,
    wiki_rollback,
    wiki_save,
    wiki_search,
    wiki_spaces,
);
