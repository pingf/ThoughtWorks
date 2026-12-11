//! The LLM Wiki knowledge base (plans/4.md §4, §5): spaces, pages with revisions, parsed
//! `[[wikilinks]]`, sources, the operation log, hybrid search (BM25 + vector + fuzzy,
//! fused by reciprocal rank) and the link graph (recursive CTEs with `USING KEY`).

mod graph;
mod index;
mod links;
mod search;
mod workflows;

pub use workflows::{WikiOperationChange, WikiOperationPreview, WikiTeamFile, WikiTeamImport};

pub use index::WikiIndex;

pub use graph::{GraphEdge, GraphNode, LocalGraph, WikiConnection, WikiConnections, WikiGraph, WikiGraphFilters};
pub use links::{ParsedLink, parse_links};
pub use search::{SearchHit, SearchMode, chunk_page, cjk_tokens};

use crate::engine::Store;
use crate::error::{StoreError, StoreResult};
use duckdb::{OptionalExt, params};
use serde_json::Value as Json;

pub const MIGRATIONS: &[(i64, &str)] = &[(
    1,
    "
    CREATE TABLE wiki_space (
      id VARCHAR PRIMARY KEY, scope VARCHAR NOT NULL, project_key VARCHAR NOT NULL DEFAULT '',
      title VARCHAR NOT NULL, created_at TIMESTAMPTZ NOT NULL DEFAULT now()
    );
    CREATE TABLE wiki_source (
      id VARCHAR PRIMARY KEY, space_id VARCHAR NOT NULL, kind VARCHAR NOT NULL,
      uri VARCHAR, title VARCHAR, hash VARCHAR, text VARCHAR, bytes UBIGINT,
      added_at TIMESTAMPTZ NOT NULL DEFAULT now(), ingested_at TIMESTAMPTZ
    );
    CREATE TABLE wiki_page (
      id VARCHAR PRIMARY KEY, space_id VARCHAR NOT NULL, slug VARCHAR NOT NULL, title VARCHAR NOT NULL,
      kind VARCHAR NOT NULL, frontmatter JSON NOT NULL, body VARCHAR NOT NULL, summary VARCHAR NOT NULL,
      rev INTEGER NOT NULL, created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
      updated_at TIMESTAMPTZ NOT NULL DEFAULT now(), updated_by VARCHAR NOT NULL,
      UNIQUE (space_id, slug)
    );
    CREATE TABLE wiki_page_rev (
      page_id VARCHAR NOT NULL, rev INTEGER NOT NULL, title VARCHAR NOT NULL, body VARCHAR NOT NULL,
      frontmatter JSON NOT NULL, changed_at TIMESTAMPTZ NOT NULL DEFAULT now(), changed_by VARCHAR NOT NULL, op_id VARCHAR,
      deleted BOOLEAN NOT NULL DEFAULT false,
      PRIMARY KEY (page_id, rev)
    );
    CREATE TABLE wiki_alias (space_id VARCHAR NOT NULL, alias VARCHAR NOT NULL, page_id VARCHAR NOT NULL,
      PRIMARY KEY (space_id, alias));
    CREATE TABLE wiki_link (
      src VARCHAR NOT NULL, dst VARCHAR, dst_unresolved VARCHAR NOT NULL, anchor VARCHAR, kind VARCHAR NOT NULL,
      line INTEGER NOT NULL
    );
    CREATE INDEX wiki_link_src ON wiki_link (src);
    CREATE INDEX wiki_link_dst ON wiki_link (dst);
    CREATE TABLE wiki_tag (page_id VARCHAR NOT NULL, tag VARCHAR NOT NULL, PRIMARY KEY (page_id, tag));
    CREATE TABLE wiki_page_source (page_id VARCHAR NOT NULL, source_id VARCHAR NOT NULL,
      PRIMARY KEY (page_id, source_id));
    CREATE TABLE wiki_log (
      id VARCHAR PRIMARY KEY, space_id VARCHAR NOT NULL, op VARCHAR NOT NULL, title VARCHAR NOT NULL,
      logged_at TIMESTAMPTZ NOT NULL DEFAULT now(), pages_touched VARCHAR[] NOT NULL, detail JSON
    );
    CREATE TABLE wiki_chunk (
      id BIGINT PRIMARY KEY, page_id VARCHAR NOT NULL, space_id VARCHAR NOT NULL, ord INTEGER NOT NULL,
      heading VARCHAR NOT NULL, text VARCHAR NOT NULL, tokens VARCHAR NOT NULL,
      start_line INTEGER NOT NULL, end_line INTEGER NOT NULL, page_rev INTEGER NOT NULL
    );
    CREATE INDEX wiki_chunk_page ON wiki_chunk (page_id);
    CREATE SEQUENCE wiki_chunk_id START 1;
    CREATE TABLE wiki_chunk_vec (chunk_id BIGINT PRIMARY KEY, model VARCHAR NOT NULL, dim INTEGER NOT NULL,
      vec FLOAT[] NOT NULL);
    CREATE TABLE wiki_index_state (key VARCHAR PRIMARY KEY, value VARCHAR NOT NULL);
    ",
), (2, "DROP SCHEMA IF EXISTS fts_main_wiki_chunk CASCADE;
    DROP TABLE IF EXISTS wiki_chunk_vec; DROP TABLE IF EXISTS wiki_chunk;
    DROP TABLE IF EXISTS wiki_index_state; DROP SEQUENCE IF EXISTS wiki_chunk_id;"),
    (3, workflows::MIGRATION),
];

/// The page kinds of an LLM Wiki (plans/4.md §4.1).
pub const PAGE_KINDS: [&str; 7] = ["summary", "entity", "concept", "comparison", "overview", "answer", "schema"];

/// A knowledge space: the person's global wiki, or one project's.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct WikiSpace {
    pub id: String,
    pub scope: String,
    pub project_key: String,
    pub title: String,
}

/// A page as stored.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct WikiPage {
    pub id: String,
    pub space_id: String,
    pub slug: String,
    pub title: String,
    pub kind: String,
    pub tags: Vec<String>,
    pub aliases: Vec<String>,
    pub sources: Vec<String>,
    pub body: String,
    pub summary: String,
    pub rev: i32,
    pub updated_at: String,
    pub updated_by: String,
}

/// A page in a list (index, search results' page part).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct WikiPageSummary {
    pub id: String,
    pub slug: String,
    pub title: String,
    pub kind: String,
    pub summary: String,
    pub updated_at: String,
    pub inbound: i64,
}

/// What a write changes. `id` empty creates a page.
#[derive(Clone, Debug, Default, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct WikiPageInput {
    #[serde(default)]
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub sources: Vec<String>,
    pub body: String,
    #[serde(default)]
    pub summary: Option<String>,
    /// The page revision the edit started from; a newer stored revision rejects the write.
    #[serde(default)]
    pub base_rev: Option<i32>,
}

/// One entry of `log.md`.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct WikiLogEntry {
    pub id: String,
    pub op: String,
    pub title: String,
    pub at: String,
    pub pages: Vec<String>,
}

/// A stored revision of a page.
#[derive(Clone, Debug, PartialEq, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct WikiRevision {
    pub rev: i32,
    pub title: String,
    pub at: String,
    pub by: String,
    pub op_id: Option<String>,
    pub deleted: bool,
}

/// A raw source the wiki was built from (immutable).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct WikiSource {
    pub id: String,
    pub kind: String,
    pub uri: Option<String>,
    pub title: Option<String>,
    pub hash: String,
    pub bytes: u64,
}

/// Deterministic problems a Lint pass starts from (plans/4.md §4.3).
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct WikiLintReport {
    /// Pages nothing links to (the schema page and the index excepted).
    pub orphans: Vec<WikiPageSummary>,
    /// Link targets without a page, with how often they are linked.
    pub unresolved: Vec<(String, i64)>,
    /// Pages that cite no source.
    pub unsourced: Vec<WikiPageSummary>,
    /// Pages not updated for 180 days; prompts semantic review rather than automatic edits.
    pub stale: Vec<WikiPageSummary>,
}

/// A stable slug for a title: lowercase, words joined by `-`, CJK kept.
pub fn slugify(title: &str) -> String {
    let mut out = String::new();
    for c in title.trim().chars() {
        if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let out = out.trim_matches('-').to_owned();
    if out.is_empty() { "page".into() } else { out }
}

/// The knowledge base.
#[derive(Clone)]
pub struct WikiRepo {
    store: Store,
    index: WikiIndex,
}

impl WikiRepo {
    pub fn new(store: Store) -> Self {
        let index = WikiIndex::for_wiki(&store);
        Self { store, index }
    }

    pub fn new_with_index_dir(store: Store, dir: &std::path::Path) -> Self {
        let index = WikiIndex::in_directory(&store, dir);
        Self { store, index }
    }

    /// Explicit maintenance mode: saves update chunks synchronously; the caller
    /// schedules full-text refresh and HNSW rebuilding instead of a timer thread.
    pub fn new_without_background(store: Store, dir: &std::path::Path) -> Self {
        let index = WikiIndex::without_background(&store, dir);
        Self { store, index }
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    /// The space for `scope` (`global`, or `project` with its key), created on first use
    /// together with its schema page `WIKI.md`.
    pub fn ensure_space(&self, scope: &str, project_key: &str, title: &str) -> StoreResult<WikiSpace> {
        let id = if scope == "global" { "global".to_owned() } else { format!("project:{project_key}") };
        if let Some(space) = self.space(&id)? {
            return Ok(space);
        }
        let created = self.store.with(|c| {
            Ok(c.execute(
                "INSERT INTO wiki_space (id, scope, project_key, title) VALUES (?, ?, ?, ?) ON CONFLICT DO NOTHING",
                params![id, scope, project_key, title],
            )? > 0)
        })?;
        if created {
            self.write_page(
                &id,
                WikiPageInput {
                    title: "WIKI".into(),
                    kind: "schema".into(),
                    body: DEFAULT_SCHEMA.into(),
                    summary: Some("How this wiki is organized, and how to ingest, query and lint it.".into()),
                    ..Default::default()
                },
                "system",
                None,
            )?;
        }
        self.space(&id)?.ok_or_else(|| StoreError::Invalid(format!("no space {id}")))
    }

    pub fn space(&self, id: &str) -> StoreResult<Option<WikiSpace>> {
        self.store.with(|c| {
            Ok(c.query_row("SELECT id, scope, project_key, title FROM wiki_space WHERE id = ?", [id], |r| {
                Ok(WikiSpace { id: r.get(0)?, scope: r.get(1)?, project_key: r.get(2)?, title: r.get(3)? })
            })
            .optional()?)
        })
    }

    pub fn spaces(&self) -> StoreResult<Vec<WikiSpace>> {
        self.store.with(|c| {
            let mut stmt = c.prepare("SELECT id, scope, project_key, title FROM wiki_space ORDER BY scope, title")?;
            let rows = stmt.query_map([], |r| {
                Ok(WikiSpace { id: r.get(0)?, scope: r.get(1)?, project_key: r.get(2)?, title: r.get(3)? })
            })?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
    }

    /// Creates or updates a page: stores a revision, re-parses its links, re-resolves links
    /// elsewhere that named it, and re-chunks it for search. Returns the stored page.
    pub fn write_page(
        &self,
        space: &str,
        input: WikiPageInput,
        by: &str,
        op_id: Option<&str>,
    ) -> StoreResult<WikiPage> {
        let title = input.title.trim().to_owned();
        if title.is_empty() {
            return Err(StoreError::Invalid("a page needs a title".into()));
        }
        let kind = if input.kind.is_empty() { "concept".to_owned() } else { input.kind.clone() };
        if !PAGE_KINDS.contains(&kind.as_str()) {
            return Err(StoreError::Invalid(format!("unknown page kind {kind:?}")));
        }
        let summary = input.summary.clone().unwrap_or_else(|| first_sentence(&input.body));
        let frontmatter = serde_json::json!({ "tags": input.tags, "aliases": input.aliases, "sources": input.sources });
        let frontmatter_json = frontmatter.to_string();
        let id = self.store.transaction(|c| {
            let existing: Option<(String, i32, String, String, String, String)> = if input.id.is_empty() {
                None
            } else {
                c.query_row("SELECT id, rev, title, slug, body, frontmatter::VARCHAR FROM wiki_page WHERE id = ? AND space_id = ?", params![input.id, space], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
                })
                .optional()?
            };
            if !input.id.is_empty() && existing.is_none() {
                return Err(StoreError::Invalid(format!("no page {}", input.id)));
            }
            if let (Some(base), Some((_, rev, ..))) = (input.base_rev, &existing)
                && base != *rev
            {
                return Err(StoreError::Invalid(format!(
                    "the page changed since revision {base} (now {rev}); reload it and apply the edit again"
                )));
            }
            let target_id = existing.as_ref().map(|e| e.0.clone()).unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
            workflows::begin_change(c, op_id, space, &target_id)?;
            let old_frontmatter = existing.as_ref().map(|e| serde_json::from_str::<Json>(&e.5)).transpose()?;
            let changed = |key: &str| old_frontmatter.as_ref().and_then(|fm| fm.get(key)) != frontmatter.get(key);
            let aliases_changed = changed("aliases");
            workflows::check_aliases(c, space, &target_id, &input.aliases)?;
            let base_slug = slugify(&title);
            let slug = if existing.as_ref().is_some_and(|e| e.3 == base_slug) {
                base_slug
            } else {
                unique_slug(c, space, &base_slug, existing.as_ref().map(|e| e.0.as_str()))?
            };
            let names_changed = aliases_changed || existing.as_ref().is_none_or(|e| e.2 != title || e.3 != slug);
            let (id, rev) = match &existing {
                Some((id, rev, old_title, ..)) => {
                    c.execute(
                        "UPDATE wiki_page SET slug = ?, title = ?, kind = ?, frontmatter = ?::JSON, body = ?, summary = ?,
                           rev = ?, updated_at = now(), updated_by = ? WHERE id = ?",
                        params![slug, title, kind, frontmatter_json, input.body, summary, rev + 1, by, id],
                    )?;
                    // A renamed page answers to its old title too, so links to it keep resolving.
                    if !old_title.eq_ignore_ascii_case(&title) {
                        c.execute(
                            "INSERT INTO wiki_alias VALUES (?, ?, ?) ON CONFLICT DO NOTHING",
                            params![space, old_title, id],
                        )?;
                    }
                    (id.clone(), rev + 1)
                }
                None => {
                    let id = target_id.clone();
                    c.execute(
                        "INSERT INTO wiki_page (id, space_id, slug, title, kind, frontmatter, body, summary, rev, updated_by)
                         VALUES (?, ?, ?, ?, ?, ?::JSON, ?, ?, 1, ?)",
                        params![id, space, slug, title, kind, frontmatter_json, input.body, summary, by],
                    )?;
                    (id, 1)
                }
            };
            c.execute(
                "INSERT INTO wiki_page_rev (page_id, rev, title, body, frontmatter, changed_by, op_id) VALUES (?, ?, ?, ?, ?::JSON, ?, ?)",
                params![id, rev, title, input.body, frontmatter_json, by, op_id],
            )?;
            if names_changed {
                if existing.is_some() {
                    c.execute("DELETE FROM wiki_alias WHERE page_id = ? AND alias NOT IN (SELECT title FROM wiki_page_rev WHERE page_id = ?)", params![id, id])?;
                }
                let aliases: Vec<_> = input.aliases.iter().map(|a| a.trim()).filter(|a| !a.is_empty()).collect();
                if !aliases.is_empty() {
                    c.execute("INSERT INTO wiki_alias SELECT DISTINCT ?, unnest(?::VARCHAR[]), ? ON CONFLICT DO NOTHING", params![space, serde_json::to_string(&aliases)?, id])?;
                }
            }
            if changed("tags") {
                if existing.is_some() {
                    c.execute("DELETE FROM wiki_tag WHERE page_id = ?", [&id])?;
                }
                let tags: Vec<_> = input.tags.iter().map(|t| t.trim().trim_start_matches('#')).filter(|t| !t.is_empty()).collect();
                if !tags.is_empty() {
                    c.execute("INSERT OR IGNORE INTO wiki_tag SELECT DISTINCT ?, unnest(?::VARCHAR[])", params![id, serde_json::to_string(&tags)?])?;
                }
            }
            if changed("sources") {
                if existing.is_some() {
                    c.execute("DELETE FROM wiki_page_source WHERE page_id = ?", [&id])?;
                }
                if !input.sources.is_empty() {
                    c.execute("INSERT OR IGNORE INTO wiki_page_source SELECT DISTINCT ?, unnest(?::VARCHAR[])", params![id, serde_json::to_string(&input.sources)?])?;
                }
            }
            let links = parse_links(&input.body);
            // Re-resolve retained links too: another page may now own a higher-priority
            // slug/title than the alias this link originally matched.
            if !links.is_empty() || existing.as_ref().is_some_and(|e| !parse_links(&e.4).is_empty()) {
                store_parsed_links(c, space, &id, &links)?;
            }
            if names_changed {
                relink(c, space)?;
            }
            workflows::finish_change(c, op_id, &id, rev)?;
            Ok(id)
        })?;
        self.index.sync_page_best_effort(&self.store, &id);
        self.page(&id)?.ok_or_else(|| StoreError::Invalid("page vanished".into()))
    }

    /// Removes a page (its revisions stay, so the operation can be rolled back).
    pub fn delete_page(&self, id: &str, by: &str, op_id: Option<&str>) -> StoreResult<()> {
        self.store.transaction(|c| {
            let page: Option<(String, i32, String, String, String)> = c
                .query_row(
                    "SELECT space_id, rev, title, body, frontmatter::VARCHAR FROM wiki_page WHERE id = ?",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()?;
            let Some((space, rev, title, body, fm)) = page else { return Ok(()) };
            workflows::begin_change(c, op_id, &space, id)?;
            c.execute(
                "INSERT INTO wiki_page_rev (page_id, rev, title, body, frontmatter, changed_by, op_id, deleted)
                 VALUES (?, ?, ?, ?, ?::JSON, ?, ?, true)",
                params![id, rev + 1, title, body, fm, by, op_id],
            )?;
            for table in ["wiki_tag", "wiki_page_source", "wiki_alias"] {
                c.execute(&format!("DELETE FROM {table} WHERE page_id = ?"), [id])?;
            }
            c.execute("DELETE FROM wiki_link WHERE src = ?", [id])?;
            c.execute("DELETE FROM wiki_page WHERE id = ?", [id])?;
            relink(c, &space)?;
            workflows::finish_change(c, op_id, id, rev + 1)?;
            Ok(())
        })?;
        self.index.sync_page_best_effort(&self.store, id);
        Ok(())
    }

    pub fn page(&self, id: &str) -> StoreResult<Option<WikiPage>> {
        self.store.with(|c| read_page(c, "p.id = ?", id))
    }

    /// A page by slug, title or alias (case-insensitive), as a `[[link]]` resolves.
    pub fn resolve(&self, space: &str, name: &str) -> StoreResult<Option<WikiPage>> {
        let id = self.store.with(|c| resolve_name(c, space, name))?;
        match id {
            Some(id) => self.page(&id),
            None => Ok(None),
        }
    }

    /// `index.md`: every page by kind, with its one-line summary and inbound link count.
    pub fn index(&self, space: &str) -> StoreResult<Vec<WikiPageSummary>> {
        self.store.with(|c| summaries(c, "p.space_id = ?", space, "p.kind, lower(p.title)"))
    }

    /// `index.md` as Markdown, grouped by page kind.
    pub fn index_markdown(&self, space: &str) -> StoreResult<String> {
        let pages = self.index(space)?;
        let mut out = String::from("# Index\n");
        for kind in PAGE_KINDS {
            let of_kind: Vec<_> = pages.iter().filter(|p| p.kind == kind).collect();
            if of_kind.is_empty() {
                continue;
            }
            out.push_str(&format!("\n## {kind}\n\n"));
            for p in of_kind {
                out.push_str(&format!("- [[{}]] — {}\n", p.title, p.summary));
            }
        }
        Ok(out)
    }

    /// Appends to `log.md`.
    pub fn log(
        &self,
        space: &str,
        op: &str,
        title: &str,
        pages: &[String],
        detail: Option<&Json>,
    ) -> StoreResult<String> {
        let id = uuid::Uuid::new_v4().to_string();
        self.store.with(|c| {
            c.execute(
                "INSERT INTO wiki_log (id, space_id, op, title, pages_touched, detail) VALUES (?, ?, ?, ?, ?::VARCHAR[], ?::JSON)",
                params![id, space, op, title, serde_json::to_string(pages)?, detail.map(Json::to_string)],
            )?;
            Ok(())
        })?;
        Ok(id)
    }

    /// The newest log entries, newest first.
    pub fn log_tail(&self, space: &str, limit: usize) -> StoreResult<Vec<WikiLogEntry>> {
        self.store.with(|c| {
            let mut stmt = c.prepare(
                "SELECT id, op, title, strftime(logged_at, '%Y-%m-%d %H:%M'), to_json(pages_touched)::VARCHAR
                 FROM wiki_log WHERE space_id = ? ORDER BY logged_at DESC, id DESC LIMIT ?",
            )?;
            let rows = stmt.query_map(params![space, limit as i64], |r| {
                Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get::<_, String>(4)?))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (id, op, title, at, pages) = row?;
                out.push(WikiLogEntry { id, op, title, at, pages: serde_json::from_str(&pages)? });
            }
            Ok(out)
        })
    }

    /// `log.md` as Markdown (`## [YYYY-MM-DD] op | title`).
    pub fn log_markdown(&self, space: &str, limit: usize) -> StoreResult<String> {
        let mut out = String::from("# Log\n");
        for e in self.log_tail(space, limit)? {
            out.push_str(&format!("\n## [{}] {} | {}\n", &e.at[..10.min(e.at.len())], e.op, e.title));
        }
        Ok(out)
    }

    pub fn revisions(&self, page: &str) -> StoreResult<Vec<WikiRevision>> {
        self.store.with(|c| {
            let mut stmt = c.prepare(
                "SELECT rev, title, strftime(changed_at, '%Y-%m-%d %H:%M:%S'), changed_by, op_id, deleted FROM wiki_page_rev
                 WHERE page_id = ? ORDER BY rev DESC",
            )?;
            let rows = stmt.query_map([page], |r| {
                Ok(WikiRevision { rev: r.get(0)?, title: r.get(1)?, at: r.get(2)?, by: r.get(3)?, op_id: r.get(4)?, deleted: r.get(5)? })
            })?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
    }

    /// Records a raw source (its text is kept for re-reading; the source itself never changes).
    pub fn add_source(
        &self,
        space: &str,
        kind: &str,
        uri: Option<&str>,
        title: Option<&str>,
        text: &str,
    ) -> StoreResult<WikiSource> {
        let hash = blake3::hash(text.as_bytes()).to_hex().to_string();
        self.store.transaction(|c| {
            let existing = c.query_row(
                "SELECT id, kind, uri, title, hash, bytes FROM wiki_source WHERE space_id = ? AND hash = ?",
                params![space, hash],
                |r| Ok(WikiSource { id: r.get(0)?, kind: r.get(1)?, uri: r.get(2)?, title: r.get(3)?, hash: r.get(4)?, bytes: r.get(5)? }),
            ).optional()?;
            if let Some(source) = existing { return Ok(source); }
            let id = uuid::Uuid::new_v4().to_string();
            c.execute(
                "INSERT INTO wiki_source (id, space_id, kind, uri, title, hash, text, bytes) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                params![id, space, kind, uri, title, hash, text, text.len() as u64],
            )?;
            Ok(WikiSource { id, kind: kind.into(), uri: uri.map(Into::into), title: title.map(Into::into), hash, bytes: text.len() as u64 })
        })
    }

    pub fn sources(&self, space: &str) -> StoreResult<Vec<WikiSource>> {
        self.store.with(|c| {
            let mut stmt = c.prepare(
                "SELECT id, kind, uri, title, hash, bytes FROM wiki_source WHERE space_id = ? ORDER BY added_at DESC",
            )?;
            let rows = stmt.query_map([space], |r| {
                Ok(WikiSource {
                    id: r.get(0)?,
                    kind: r.get(1)?,
                    uri: r.get(2)?,
                    title: r.get(3)?,
                    hash: r.get(4)?,
                    bytes: r.get(5)?,
                })
            })?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
    }

    pub fn source_text(&self, id: &str) -> StoreResult<Option<String>> {
        self.store
            .with(|c| Ok(c.query_row("SELECT text FROM wiki_source WHERE id = ?", [id], |r| r.get(0)).optional()?))
    }

    /// Orphans, unresolved links and unsourced pages.
    pub fn lint(&self, space: &str) -> StoreResult<WikiLintReport> {
        self.store.with(|c| {
            let orphans = summaries(
                c,
                "p.space_id = ? AND p.kind <> 'schema' AND NOT EXISTS (SELECT 1 FROM wiki_link l WHERE l.dst = p.id AND l.src <> p.id)",
                space,
                "lower(p.title)",
            )?;
            let unsourced = summaries(
                c,
                "p.space_id = ? AND p.kind NOT IN ('schema', 'overview', 'answer')
                 AND NOT EXISTS (SELECT 1 FROM wiki_page_source s WHERE s.page_id = p.id)",
                space,
                "lower(p.title)",
            )?;
            let mut stmt = c.prepare(
                "SELECT l.dst_unresolved, count(*) FROM wiki_link l JOIN wiki_page p ON p.id = l.src
                 WHERE p.space_id = ? AND l.dst IS NULL GROUP BY l.dst_unresolved ORDER BY count(*) DESC, 1",
            )?;
            let unresolved = stmt.query_map([space], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
            // epoch_ms works without ICU, unlike epoch(TIMESTAMPTZ) or zoned interval arithmetic.
            let stale = summaries(c, "p.space_id = ? AND p.kind <> 'schema' AND epoch_ms(p.updated_at) < epoch_ms(now()) - 180::BIGINT * 86400000", space, "p.updated_at")?;
            Ok(WikiLintReport { orphans, unresolved, unsourced, stale })
        })
    }

    /// Hybrid search (§4.4). `query_vec`: the query's embedding when one is configured.
    pub fn search(
        &self,
        space: &str,
        query: &str,
        query_vec: Option<&[f32]>,
        limit: usize,
    ) -> StoreResult<Vec<SearchHit>> {
        self.index.search(space, query, query_vec, limit)
    }

    /// Rebuilds the full-text index if pages changed since the last build.
    pub fn refresh_index(&self) -> StoreResult<bool> {
        self.index.refresh()
    }

    /// Chunks that have no vector for `model` yet (the embedding worker's queue).
    pub fn chunks_without_vectors(&self, model: &str, limit: usize) -> StoreResult<Vec<(i64, String)>> {
        self.index.chunks_without_vectors(model, limit)
    }

    pub fn put_vectors(&self, model: &str, vectors: &[(i64, Vec<f32>)]) -> StoreResult<()> {
        self.index.put_vectors(model, vectors)
    }

    pub fn configure_embedding(&self, model: Option<(&str, usize)>) -> StoreResult<()> {
        self.index.configure_model(model)
    }

    pub fn search_index(&self) -> &WikiIndex {
        &self.index
    }

    pub fn graph(&self) -> WikiGraph<'_> {
        WikiGraph::new(&self.store)
    }
}

fn first_sentence(body: &str) -> String {
    let text = body
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with("---"))
        .unwrap_or_default();
    let end =
        text.find(['。', '.', '!', '?', '！', '？']).map(|i| i + text[i..].chars().next().map_or(1, char::len_utf8));
    let s = &text[..end.unwrap_or(text.len())];
    s.chars().take(160).collect()
}

fn unique_slug(c: &duckdb::Connection, space: &str, base: &str, own: Option<&str>) -> StoreResult<String> {
    for n in 1.. {
        let slug = if n == 1 { base.to_owned() } else { format!("{base}-{n}") };
        let taken: Option<String> = c
            .query_row("SELECT id FROM wiki_page WHERE space_id = ? AND slug = ?", params![space, slug], |r| r.get(0))
            .optional()?;
        if taken.is_none() || taken.as_deref() == own {
            return Ok(slug);
        }
    }
    unreachable!()
}

fn resolve_name(c: &duckdb::Connection, space: &str, name: &str) -> StoreResult<Option<String>> {
    let name = name.trim();
    Ok(c.query_row(
        "SELECT id FROM (
           SELECT id, 1 AS o FROM wiki_page WHERE space_id = ?1 AND slug = ?3
           UNION ALL SELECT id, 2 FROM wiki_page WHERE space_id = ?1 AND lower(title) = lower(?2)
           UNION ALL SELECT page_id, 3 FROM wiki_alias WHERE space_id = ?1 AND lower(alias) = lower(?2))
         ORDER BY o LIMIT 1",
        params![space, name, slugify(name)],
        |r| r.get(0),
    )
    .optional()?)
}

fn store_links(c: &duckdb::Connection, space: &str, page: &str, body: &str) -> StoreResult<()> {
    store_parsed_links(c, space, page, &parse_links(body))
}

fn resolve_names(
    c: &duckdb::Connection,
    space: &str,
    names: &[&str],
) -> StoreResult<std::collections::HashMap<String, String>> {
    if names.is_empty() {
        return Ok(std::collections::HashMap::new());
    }
    let slugs: Vec<_> = names.iter().map(|name| slugify(name)).collect();
    let mut stmt = c.prepare(
        "WITH names AS (SELECT DISTINCT unnest(?::VARCHAR[]) AS name, unnest(?::VARCHAR[]) AS slug),
         matches AS (
           SELECT n.name, p.id, 1 AS priority FROM names n JOIN wiki_page p ON p.slug=n.slug AND p.space_id=?3
           UNION ALL SELECT n.name, p.id, 2 FROM names n JOIN wiki_page p ON lower(p.title)=lower(n.name) AND p.space_id=?3
           UNION ALL SELECT n.name, a.page_id, 3 FROM names n JOIN wiki_alias a ON lower(a.alias)=lower(n.name) AND a.space_id=?3)
         SELECT name, id FROM matches QUALIFY row_number() OVER (PARTITION BY name ORDER BY priority)=1",
    )?;
    Ok(stmt
        .query_map(params![serde_json::to_string(names)?, serde_json::to_string(&slugs)?, space], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
        .collect::<Result<_, _>>()?)
}

fn store_parsed_links(c: &duckdb::Connection, space: &str, page: &str, links: &[ParsedLink]) -> StoreResult<()> {
    c.execute("DELETE FROM wiki_link WHERE src = ?", [page])?;
    if links.is_empty() {
        return Ok(());
    }
    let names: Vec<_> = links.iter().map(|link| link.target.as_str()).collect();
    let resolved = resolve_names(c, space, &names)?;
    let mut appender = c.appender("wiki_link")?;
    for link in links {
        appender.append_row(params![
            page,
            resolved.get(&link.target),
            link.target,
            link.anchor,
            link.kind,
            link.line
        ])?;
    }
    appender.flush()?;
    Ok(())
}

/// Re-resolves the space's links (by the name each was written with) after a page
/// appeared, was renamed or removed.
fn relink(c: &duckdb::Connection, space: &str) -> StoreResult<()> {
    c.execute(
        "UPDATE wiki_link SET dst = NULL WHERE dst IS NOT NULL AND dst NOT IN (SELECT id FROM wiki_page)
           AND src IN (SELECT id FROM wiki_page WHERE space_id = ?)",
        [space],
    )?;
    let mut stmt = c.prepare(
        "SELECT DISTINCT l.dst_unresolved FROM wiki_link l JOIN wiki_page p ON p.id = l.src
         WHERE p.space_id = ? AND l.dst IS NULL",
    )?;
    let names: Vec<String> = stmt.query_map([space], |r| r.get(0))?.collect::<Result<_, _>>()?;
    let names: Vec<_> = names.iter().map(String::as_str).collect();
    let resolved = resolve_names(c, space, &names)?;
    if !resolved.is_empty() {
        let (names, ids): (Vec<_>, Vec<_>) = resolved.iter().unzip();
        c.execute(
            "UPDATE wiki_link SET dst = resolved.id
             FROM (SELECT unnest(?::VARCHAR[]) AS name, unnest(?::VARCHAR[]) AS id) resolved
             WHERE dst IS NULL AND dst_unresolved = resolved.name
               AND src IN (SELECT id FROM wiki_page WHERE space_id = ?)",
            params![serde_json::to_string(&names)?, serde_json::to_string(&ids)?, space],
        )?;
    }
    Ok(())
}

fn read_page(c: &duckdb::Connection, filter: &str, arg: &str) -> StoreResult<Option<WikiPage>> {
    let row = c
        .query_row(
            &format!(
                "SELECT p.id, p.space_id, p.slug, p.title, p.kind, p.frontmatter::VARCHAR, p.body, p.summary, p.rev,
                        strftime(p.updated_at, '%Y-%m-%d %H:%M:%S'), p.updated_by
                 FROM wiki_page p WHERE {filter}"
            ),
            [arg],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, i32>(8)?,
                    r.get::<_, String>(9)?,
                    r.get::<_, String>(10)?,
                ))
            },
        )
        .optional()?;
    let Some((id, space_id, slug, title, kind, fm, body, summary, rev, updated_at, updated_by)) = row else {
        return Ok(None);
    };
    let fm: Json = serde_json::from_str(&fm)?;
    let list = |k: &str| -> Vec<String> {
        fm.get(k).and_then(Json::as_array).into_iter().flatten().filter_map(|v| v.as_str().map(str::to_owned)).collect()
    };
    Ok(Some(WikiPage {
        tags: list("tags"),
        aliases: list("aliases"),
        sources: list("sources"),
        id,
        space_id,
        slug,
        title,
        kind,
        body,
        summary,
        rev,
        updated_at,
        updated_by,
    }))
}

fn summaries(c: &duckdb::Connection, filter: &str, arg: &str, order: &str) -> StoreResult<Vec<WikiPageSummary>> {
    let mut stmt = c.prepare(&format!(
        "SELECT p.id, p.slug, p.title, p.kind, p.summary, strftime(p.updated_at, '%Y-%m-%d %H:%M'),
                (SELECT count(*) FROM wiki_link l WHERE l.dst = p.id AND l.src <> p.id)
         FROM wiki_page p WHERE {filter} ORDER BY {order}"
    ))?;
    let rows = stmt.query_map([arg], |r| {
        Ok(WikiPageSummary {
            id: r.get(0)?,
            slug: r.get(1)?,
            title: r.get(2)?,
            kind: r.get(3)?,
            summary: r.get(4)?,
            updated_at: r.get(5)?,
            inbound: r.get(6)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// The schema page a new space starts with: the LLM's instructions for this wiki.
pub const DEFAULT_SCHEMA: &str = "# WIKI\n\
\n\
This knowledge base is maintained by an agent and read by people. Raw sources are never \
edited; pages are written from them.\n\
\n\
## Pages\n\
\n\
- summary: one per source, what it says and why it matters.\n\
- entity: a person, system, product or place; facts with their sources.\n\
- concept: an idea or technique, explained and linked to where it appears.\n\
- comparison: two or more things side by side.\n\
- overview: the current synthesis of a topic.\n\
- answer: a question asked and answered, kept for later.\n\
\n\
Link related pages with `[[Page title]]` (or `[[Page title#Heading]]`, `[[Page title|shown text]]`). \
List the source ids a page relies on in its sources.\n\
\n\
## Ingest\n\
\n\
Read this page and the index first. Read the source, discuss the key points with the person, \
then write its summary page, update every entity and concept page it touches, note where it \
contradicts existing pages, and log the ingest.\n\
\n\
## Query\n\
\n\
Search the wiki, read the relevant pages, answer with `[[links]]` to them. Offer to save a good \
answer as an answer page.\n\
\n\
## Lint\n\
\n\
Check orphan pages, unresolved links, pages without sources, stale claims and contradictions; \
propose fixes one by one.\n";

#[cfg(test)]
mod tests;
