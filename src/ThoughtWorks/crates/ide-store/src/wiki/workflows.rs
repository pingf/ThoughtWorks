//! Operation review/acceptance, atomic undo, and portable Markdown team exchange.
use super::*;
use std::collections::BTreeSet;

pub(super) const MIGRATION: &str = "
CREATE TABLE wiki_operation (id VARCHAR PRIMARY KEY, status VARCHAR NOT NULL DEFAULT 'pending', created_at TIMESTAMPTZ NOT NULL DEFAULT now());
CREATE TABLE wiki_operation_page (
  op_id VARCHAR NOT NULL, page_id VARCHAR NOT NULL, space_id VARCHAR NOT NULL,
  before_state JSON, after_state JSON, after_rev INTEGER NOT NULL,
  PRIMARY KEY (op_id, page_id)
);
";

#[derive(Clone, Debug, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct WikiOperationChange {
    pub page_id: String,
    pub space_id: String,
    pub before: Option<WikiPage>,
    pub after: Option<WikiPage>,
    pub before_rev: Option<i32>,
    pub after_rev: i32,
}

#[derive(Clone, Debug, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct WikiOperationPreview {
    pub op_id: String,
    pub status: String,
    pub pages: Vec<WikiOperationChange>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct WikiTeamFile {
    pub name: String,
    pub markdown: String,
}

#[derive(Clone, Debug, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct WikiTeamImport {
    pub op_id: String,
    pub imported: Vec<String>,
    pub conflicts: Vec<String>,
    pub unchanged: usize,
}

// Keep timestamps, raw frontmatter and actual relation rows, including rename aliases.
// Public page projections alone cannot faithfully restore these values.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct Snapshot {
    page: WikiPage,
    frontmatter: Json,
    created_at: String,
    updated_at: String,
}

struct Change {
    page_id: String,
    space_id: String,
    before: Option<Snapshot>,
    after: Option<Snapshot>,
    after_rev: i32,
}

fn snapshot(c: &duckdb::Connection, id: &str) -> StoreResult<Option<Snapshot>> {
    let Some(mut page) = read_page(c, "p.id = ?", id)? else { return Ok(None) };
    let (fm, created_at, updated_at, aliases, tags, sources): (String, String, String, String, String, String) = c.query_row(
        "SELECT frontmatter::VARCHAR, created_at::VARCHAR, updated_at::VARCHAR,
                coalesce((SELECT to_json(list(alias ORDER BY alias))::VARCHAR FROM wiki_alias WHERE page_id=p.id), '[]'),
                coalesce((SELECT to_json(list(tag ORDER BY tag))::VARCHAR FROM wiki_tag WHERE page_id=p.id), '[]'),
                coalesce((SELECT to_json(list(source_id ORDER BY source_id))::VARCHAR FROM wiki_page_source WHERE page_id=p.id), '[]')
         FROM wiki_page p WHERE id = ?",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
    )?;
    page.aliases = serde_json::from_str(&aliases)?;
    page.tags = serde_json::from_str(&tags)?;
    page.sources = serde_json::from_str(&sources)?;
    Ok(Some(Snapshot { page, frontmatter: serde_json::from_str(&fm)?, created_at, updated_at }))
}

fn encode(state: &Option<Snapshot>) -> StoreResult<Option<String>> {
    state.as_ref().map(serde_json::to_string).transpose().map_err(Into::into)
}

fn latest_rev(c: &duckdb::Connection, id: &str) -> StoreResult<i32> {
    Ok(c.query_row("SELECT coalesce(max(rev), 0) FROM wiki_page_rev WHERE page_id = ?", [id], |r| r.get(0))?)
}

fn status(c: &duckdb::Connection, op: &str) -> StoreResult<String> {
    c.query_row("SELECT status FROM wiki_operation WHERE id = ?", [op], |r| r.get(0))
        .optional()?
        .ok_or_else(|| StoreError::Invalid(format!("operation {op} has no complete review snapshots")))
}

pub(super) fn begin_change(c: &duckdb::Connection, op: Option<&str>, space: &str, id: &str) -> StoreResult<()> {
    let Some(op) = op else { return Ok(()) };
    if op.trim().is_empty() {
        return Err(StoreError::Invalid("an operation needs an id".into()));
    }
    c.execute("INSERT INTO wiki_operation (id) VALUES (?) ON CONFLICT DO NOTHING", [op])?;
    if status(c, op)? != "pending" {
        return Err(StoreError::Invalid("the operation is already closed".into()));
    }
    let previous: Option<i32> = c
        .query_row("SELECT after_rev FROM wiki_operation_page WHERE op_id = ? AND page_id = ?", params![op, id], |r| {
            r.get(0)
        })
        .optional()?;
    if let Some(previous) = previous {
        if latest_rev(c, id)? != previous {
            return Err(StoreError::Invalid(format!("page {id} was edited outside this operation")));
        }
    } else {
        let before = snapshot(c, id)?;
        c.execute(
            "INSERT INTO wiki_operation_page VALUES (?, ?, ?, ?::JSON, ?::JSON, ?)",
            params![op, id, space, encode(&before)?, encode(&before)?, latest_rev(c, id)?],
        )?;
    }
    Ok(())
}

pub(super) fn finish_change(c: &duckdb::Connection, op: Option<&str>, id: &str, rev: i32) -> StoreResult<()> {
    if let Some(op) = op {
        c.execute(
            "UPDATE wiki_operation_page SET after_state = ?::JSON, after_rev = ? WHERE op_id = ? AND page_id = ?",
            params![encode(&snapshot(c, id)?)?, rev, op, id],
        )?;
    }
    Ok(())
}

pub(super) fn check_aliases(c: &duckdb::Connection, space: &str, id: &str, aliases: &[String]) -> StoreResult<()> {
    if aliases.is_empty() {
        return Ok(());
    }
    let trimmed: Vec<_> = aliases.iter().map(|alias| alias.trim()).collect();
    let mut stmt = c.prepare(
        "SELECT alias FROM wiki_alias WHERE space_id=? AND page_id<>? AND alias IN (SELECT unnest(?::VARCHAR[]))",
    )?;
    let conflicts = stmt
        .query_map(params![space, id, serde_json::to_string(&trimmed)?], |r| r.get::<_, String>(0))?
        .collect::<Result<std::collections::HashSet<_>, _>>()?;
    if let Some(alias) = aliases.iter().find(|alias| conflicts.contains(alias.trim())) {
        return Err(StoreError::Invalid(format!("alias {alias:?} belongs to another page")));
    }
    Ok(())
}

fn changes(c: &duckdb::Connection, op: &str) -> StoreResult<Vec<Change>> {
    let mut stmt = c.prepare(
        "SELECT page_id, space_id, before_state::VARCHAR, after_state::VARCHAR, after_rev
        FROM wiki_operation_page WHERE op_id = ? ORDER BY page_id",
    )?;
    let rows = stmt.query_map([op], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, i32>(4)?,
        ))
    })?;
    let mut result = Vec::new();
    for row in rows {
        let (page_id, space_id, before, after, after_rev) = row?;
        result.push(Change {
            page_id,
            space_id,
            before: before.map(|s| serde_json::from_str(&s)).transpose()?,
            after: after.map(|s| serde_json::from_str(&s)).transpose()?,
            after_rev,
        });
    }
    Ok(result)
}

fn require_unchanged(c: &duckdb::Connection, changes: &[Change]) -> StoreResult<()> {
    for change in changes {
        if latest_rev(c, &change.page_id)? != change.after_rev || snapshot(c, &change.page_id)? != change.after {
            return Err(StoreError::Invalid(format!(
                "page {} changed after this operation; review the intervening edit first",
                change.page_id
            )));
        }
    }
    Ok(())
}

fn preview(c: &duckdb::Connection, op: &str) -> StoreResult<WikiOperationPreview> {
    Ok(WikiOperationPreview {
        op_id: op.into(),
        status: status(c, op)?,
        pages: changes(c, op)?
            .into_iter()
            .map(|change| WikiOperationChange {
                page_id: change.page_id,
                space_id: change.space_id,
                before_rev: change.before.as_ref().map(|s| s.page.rev),
                before: change.before.map(|s| s.page),
                after: change.after.map(|s| s.page),
                after_rev: change.after_rev,
            })
            .collect(),
    })
}

fn remove_page(c: &duckdb::Connection, id: &str) -> StoreResult<()> {
    for table in ["wiki_alias", "wiki_tag", "wiki_page_source"] {
        c.execute(&format!("DELETE FROM {table} WHERE page_id = ?"), [id])?;
    }
    c.execute("DELETE FROM wiki_link WHERE src = ?", [id])?;
    c.execute("DELETE FROM wiki_page WHERE id = ?", [id])?;
    Ok(())
}

fn insert_snapshot(c: &duckdb::Connection, state: &Snapshot, rev: i32, by: &str) -> StoreResult<()> {
    let p = &state.page;
    check_aliases(c, &p.space_id, &p.id, &p.aliases)?;
    c.execute("INSERT INTO wiki_page (id, space_id, slug, title, kind, frontmatter, body, summary, rev, created_at, updated_at, updated_by)
        VALUES (?, ?, ?, ?, ?, ?::JSON, ?, ?, ?, ?::TIMESTAMPTZ, now(), ?)",
        params![p.id, p.space_id, p.slug, p.title, p.kind, state.frontmatter.to_string(), p.body, p.summary, rev, state.created_at, by])?;
    for (table, values) in [("wiki_tag", &p.tags), ("wiki_page_source", &p.sources)] {
        for value in values {
            c.execute(&format!("INSERT INTO {table} VALUES (?, ?) ON CONFLICT DO NOTHING"), params![p.id, value])?;
        }
    }
    for alias in &p.aliases {
        c.execute("INSERT INTO wiki_alias VALUES (?, ?, ?) ON CONFLICT DO NOTHING", params![p.space_id, alias, p.id])?;
    }
    store_links(c, &p.space_id, &p.id, &p.body)?;
    Ok(())
}

fn revision(
    c: &duckdb::Connection,
    id: &str,
    rev: i32,
    state: &Snapshot,
    deleted: bool,
    by: &str,
    op: &str,
) -> StoreResult<()> {
    c.execute(
        "INSERT INTO wiki_page_rev (page_id, rev, title, body, frontmatter, changed_by, op_id, deleted)
        VALUES (?, ?, ?, ?, ?::JSON, ?, ?, ?)",
        params![id, rev, state.page.title, state.page.body, state.frontmatter.to_string(), by, op, deleted],
    )?;
    Ok(())
}

impl WikiRepo {
    pub fn operation_preview(&self, op_id: &str) -> StoreResult<WikiOperationPreview> {
        self.store.with(|c| preview(c, op_id))
    }

    /// Accept only the exact revisions shown by this operation's preview.
    pub fn accept_operation(&self, op_id: &str) -> StoreResult<WikiOperationPreview> {
        self.store.transaction(|c| {
            if status(c, op_id)? != "pending" {
                return Err(StoreError::Invalid("the operation is already closed".into()));
            }
            require_unchanged(c, &changes(c, op_id)?)?;
            c.execute("UPDATE wiki_operation SET status = 'accepted' WHERE id = ?", [op_id])?;
            preview(c, op_id)
        })
    }

    /// Snapshot space ids survive deletion, preserving the host's authorization boundary.
    pub fn op_spaces(&self, op_id: &str) -> StoreResult<Vec<String>> {
        self.store.with(|c| {
            let mut stmt = c.prepare("SELECT DISTINCT space_id FROM wiki_operation_page WHERE op_id = ?
                UNION SELECT coalesce(p.space_id, '') FROM wiki_page_rev r LEFT JOIN wiki_page p ON p.id = r.page_id
                WHERE r.op_id = ? AND NOT EXISTS (SELECT 1 FROM wiki_operation_page o WHERE o.op_id = r.op_id AND o.page_id = r.page_id)
                ORDER BY 1")?;
            Ok(stmt.query_map(params![op_id, op_id], |r| r.get(0))?.collect::<Result<_, _>>()?)
        })
    }

    pub fn operation_ids(&self, space: &str) -> StoreResult<Vec<String>> {
        self.store.with(|c| {
            let mut stmt = c.prepare(
                "SELECT o.id FROM wiki_operation o WHERE EXISTS
                (SELECT 1 FROM wiki_operation_page p WHERE p.op_id = o.id AND p.space_id = ?)
                ORDER BY o.created_at DESC, o.id DESC",
            )?;
            Ok(stmt.query_map([space], |r| r.get(0))?.collect::<Result<_, _>>()?)
        })
    }

    /// Restore all before-images in one transaction, refusing any intervening edit.
    /// Revisions remain monotonic and deleted pages retain their identity and metadata.
    pub fn rollback(&self, op_id: &str, by: &str) -> StoreResult<usize> {
        let count = self.store.transaction(|c| {
            if status(c, op_id)? == "rolled_back" {
                return Err(StoreError::Invalid("the operation was already rolled back".into()));
            }
            let changes = changes(c, op_id)?;
            require_unchanged(c, &changes)?;
            // Remove all affected rows before restoring: rename swaps are safe, and a slug
            // or alias claimed by an unrelated page makes the entire transaction fail.
            for change in &changes {
                remove_page(c, &change.page_id)?;
            }
            let undo = format!("undo:{op_id}");
            for change in &changes {
                let rev = change.after_rev + 1;
                match &change.before {
                    Some(before) => {
                        insert_snapshot(c, before, rev, by)?;
                        revision(c, &change.page_id, rev, before, false, by, &undo)?;
                    }
                    None => {
                        if let Some(after) = &change.after {
                            revision(c, &change.page_id, rev, after, true, by, &undo)?;
                        }
                    }
                }
            }
            let spaces: BTreeSet<_> = changes.iter().map(|change| &change.space_id).collect();
            for space in spaces {
                relink(c, space)?;
            }
            c.execute("UPDATE wiki_operation SET status = 'rolled_back' WHERE id = ?", [op_id])?;
            Ok(changes.len())
        })?;
        self.index.sync_best_effort(&self.store);
        Ok(count)
    }

    /// Every file carries a stable page id and the hash of its common ancestor.
    /// Markdown body edits leave this base hash unchanged for three-way merging.
    pub fn team_export(&self, space: &str) -> StoreResult<Vec<WikiTeamFile>> {
        self.store.transaction(|c| {
            let mut stmt = c.prepare("SELECT id FROM wiki_page WHERE space_id = ? ORDER BY id")?;
            let ids = stmt.query_map([space], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
            let mut files = Vec::with_capacity(ids.len());
            for id in ids {
                let state = snapshot(c, &id)?.ok_or_else(|| StoreError::Invalid("page vanished".into()))?;
                let page = PortablePage::from(&state.page);
                let metadata = TeamMetadata { version: 1, id: id.clone(), base_hash: page.hash()?, page };
                files.push(WikiTeamFile {
                    name: format!("{id}.md"),
                    markdown: format!(
                        "---\nthoughtworks: {}\n---\n{}",
                        serde_json::to_string(&metadata)?,
                        state.page.body
                    ),
                });
            }
            Ok(files)
        })
    }

    /// Merge an entire directory atomically. Divergent edits create separate conflict
    /// pages for Lint; the existing page is preserved. Missing files never imply deletion.
    pub fn team_import(&self, space: &str, files: &[WikiTeamFile], by: &str) -> StoreResult<WikiTeamImport> {
        let incoming = files.iter().map(parse_team_file).collect::<StoreResult<Vec<_>>>()?;
        let mut seen = BTreeSet::new();
        for (metadata, _) in &incoming {
            if !seen.insert(&metadata.id) {
                return Err(StoreError::Invalid(format!("duplicate imported page {}", metadata.id)));
            }
        }
        let result = self.store.transaction(|c| {
            let op_id = uuid::Uuid::new_v4().to_string();
            c.execute("INSERT INTO wiki_operation (id) VALUES (?)", [&op_id])?;
            let mut result = WikiTeamImport { op_id: op_id.clone(), imported: Vec::new(), conflicts: Vec::new(), unchanged: 0 };
            for (metadata, body) in &incoming {
                let mut portable = metadata.page.clone();
                portable.body = body.clone();
                let incoming_hash = portable.hash()?;
                let existing = snapshot(c, &metadata.id)?;
                if existing.as_ref().is_some_and(|s| s.page.space_id != space) {
                    return Err(StoreError::Invalid("an imported page id belongs to another space".into()));
                }
                let local_hash = existing.as_ref().map(|s| PortablePage::from(&s.page).hash()).transpose()?;
                if local_hash.as_deref() == Some(incoming_hash.as_str())
                    || (existing.is_some() && incoming_hash == metadata.base_hash) {
                    result.unchanged += 1;
                    continue;
                }
                let deleted_locally = existing.is_none() && latest_rev(c, &metadata.id)? > 0;
                let conflict = deleted_locally || local_hash.as_ref().is_some_and(|hash| hash != &metadata.base_hash);
                let id = if conflict { uuid::Uuid::new_v4().to_string() } else { metadata.id.clone() };
                // A fresh space has an untouched generated schema. Replace that seed
                // with the team's stable schema identity, recording its deletion for undo.
                if !conflict && existing.is_none() && portable.kind == "schema" && portable.title == "WIKI"
                    && let Some(seed_id) = resolve_name(c, space, "WIKI")?
                    && let Some(seed) = snapshot(c, &seed_id)?
                    && seed.page.kind == "schema" && seed.page.rev == 1
                    && seed.page.updated_by == "system" && seed.page.body == DEFAULT_SCHEMA {
                    begin_change(c, Some(&op_id), space, &seed_id)?;
                    revision(c, &seed_id, 2, &seed, true, by, &op_id)?;
                    remove_page(c, &seed_id)?;
                    finish_change(c, Some(&op_id), &seed_id, 2)?;
                }
                if conflict {
                    let local = existing.as_ref().map(|s| s.page.body.as_str()).unwrap_or("(Deleted locally)");
                    let title = portable.title.clone();
                    // Quote complete metadata as well as text: conflicts can concern tags,
                    // aliases, summaries or kind even when bodies are identical.
                    let local_metadata = existing.as_ref().map(|s| PortablePage::from(&s.page));
                    portable.body = format!("# Merge conflict: {title}\n\nPage id: {}\nBase hash: {}\n\n## Local\n\n{local}\n\n## Incoming\n\n{}\n\n## Metadata\n\nLocal: {}\n\nIncoming: {}\n",
                        metadata.id, metadata.base_hash, portable.body, serde_json::to_string(&local_metadata)?, serde_json::to_string(&portable)?);
                    portable.title = format!("Conflict: {title} ({})", &id[..8]);
                    portable.kind = "concept".into();
                    portable.tags = vec!["conflict".into()];
                    portable.aliases.clear();
                    portable.sources.clear();
                    portable.summary = format!("Conflicting team edits for page {}", metadata.id);
                }
                begin_change(c, Some(&op_id), space, &id)?;
                let rev = latest_rev(c, &id)? + 1;
                let slug = unique_slug(c, space, &slugify(&portable.title), Some(&id))?;
                let now: String = c.query_row("SELECT now()::VARCHAR", [], |r| r.get(0))?;
                let state = Snapshot {
                    frontmatter: serde_json::json!({"tags": portable.tags, "aliases": portable.aliases, "sources": portable.sources}),
                    created_at: existing.as_ref().filter(|_| !conflict).map(|s| s.created_at.clone()).unwrap_or_else(|| now.clone()),
                    updated_at: now.clone(),
                    page: WikiPage { id: id.clone(), space_id: space.into(), slug, title: portable.title, kind: portable.kind,
                        tags: portable.tags, aliases: portable.aliases, sources: portable.sources, body: portable.body,
                        summary: portable.summary, rev, updated_at: now, updated_by: by.into() },
                };
                remove_page(c, &id)?;
                insert_snapshot(c, &state, rev, by)?;
                revision(c, &id, rev, &state, false, by, &op_id)?;
                finish_change(c, Some(&op_id), &id, rev)?;
                if conflict { result.conflicts.push(id); } else { result.imported.push(id); }
            }
            relink(c, space)?;
            Ok(result)
        })?;
        self.index.sync_best_effort(&self.store);
        Ok(result)
    }
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct PortablePage {
    title: String,
    kind: String,
    tags: Vec<String>,
    aliases: Vec<String>,
    sources: Vec<String>,
    summary: String,
    #[serde(skip)]
    body: String,
}

impl From<&WikiPage> for PortablePage {
    fn from(p: &WikiPage) -> Self {
        Self {
            title: p.title.clone(),
            kind: p.kind.clone(),
            tags: p.tags.clone(),
            aliases: p.aliases.clone(),
            sources: p.sources.clone(),
            summary: p.summary.clone(),
            body: p.body.clone(),
        }
    }
}

impl PortablePage {
    fn hash(&self) -> StoreResult<String> {
        fn sorted(values: &[String]) -> Vec<&str> {
            let mut values: Vec<&str> = values.iter().map(String::as_str).collect();
            values.sort_unstable();
            values.dedup();
            values
        }
        let metadata = serde_json::to_vec(&(
            &self.title,
            &self.kind,
            sorted(&self.tags),
            sorted(&self.aliases),
            sorted(&self.sources),
            &self.summary,
        ))?;
        let mut hash = blake3::Hasher::new();
        hash.update(&(metadata.len() as u64).to_le_bytes());
        hash.update(&metadata);
        let mut lines = self.body.split("\r\n");
        hash.update(lines.next().unwrap_or_default().as_bytes());
        for line in lines {
            hash.update(b"\n");
            hash.update(line.as_bytes());
        }
        Ok(hash.finalize().to_hex().to_string())
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct TeamMetadata {
    version: u32,
    id: String,
    base_hash: String,
    page: PortablePage,
}

fn parse_team_file(file: &WikiTeamFile) -> StoreResult<(TeamMetadata, String)> {
    let invalid = || StoreError::Invalid(format!("invalid team Wiki Markdown: {}", file.name));
    let normalized;
    let markdown = if file.markdown.contains("\r\n") {
        normalized = file.markdown.replace("\r\n", "\n");
        normalized.as_str()
    } else {
        &file.markdown
    };
    let rest = markdown.strip_prefix("---\nthoughtworks: ").ok_or_else(invalid)?;
    let (header, body) = rest.split_once("\n---\n").ok_or_else(invalid)?;
    let metadata: TeamMetadata = serde_json::from_str(header)?;
    if metadata.version != 1
        || !uuid::Uuid::parse_str(&metadata.id).is_ok_and(|id| id.to_string() == metadata.id)
        || file.name != format!("{}.md", metadata.id)
        || metadata.page.title.trim().is_empty()
        || !PAGE_KINDS.contains(&metadata.page.kind.as_str())
        || metadata.base_hash.len() != 64
        || !metadata.base_hash.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(invalid());
    }
    Ok((metadata, body.into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> (WikiRepo, String) {
        let repo = WikiRepo::new(crate::memory_wiki());
        let space = repo.ensure_space("project", "test", "Test").unwrap().id;
        (repo, space)
    }

    fn input(title: &str, body: &str) -> WikiPageInput {
        WikiPageInput { title: title.into(), body: body.into(), ..Default::default() }
    }

    #[test]
    fn rollback_refuses_intervening_edits_without_partial_restore() {
        let (repo, space) = repo();
        let a = repo.write_page(&space, input("A", "old"), "user", None).unwrap();
        let b = repo.write_page(&space, input("B", "old"), "user", None).unwrap();
        for page in [&a, &b] {
            repo.write_page(
                &space,
                WikiPageInput { id: page.id.clone(), ..input(&page.title, "operation") },
                "agent",
                Some("op"),
            )
            .unwrap();
        }
        repo.write_page(&space, WikiPageInput { id: b.id.clone(), ..input("B", "later edit") }, "user", None).unwrap();
        assert!(repo.rollback("op", "user").is_err());
        assert_eq!(repo.page(&a.id).unwrap().unwrap().body, "operation");
        assert_eq!(repo.page(&b.id).unwrap().unwrap().body, "later edit");
        assert!(repo.accept_operation("op").is_err());
    }

    #[test]
    fn deletion_preview_acceptance_and_undo_preserve_metadata() {
        let (repo, space) = repo();
        let page = repo
            .write_page(
                &space,
                WikiPageInput {
                    kind: "answer".into(),
                    tags: vec!["tag".into()],
                    aliases: vec!["alias".into()],
                    sources: vec!["source".into()],
                    summary: Some("custom summary".into()),
                    ..input("Original", "before")
                },
                "user",
                None,
            )
            .unwrap();
        repo.delete_page(&page.id, "agent", Some("delete")).unwrap();
        let preview = repo.operation_preview("delete").unwrap();
        assert_eq!(preview.pages[0].before.as_ref().unwrap().body, "before");
        assert!(preview.pages[0].after.is_none());
        assert_eq!(repo.op_spaces("delete").unwrap(), vec![space.clone()]);
        assert_eq!(repo.accept_operation("delete").unwrap().status, "accepted");
        repo.rollback("delete", "user").unwrap();
        let restored = repo.page(&page.id).unwrap().unwrap();
        assert_eq!(restored.kind, page.kind);
        assert_eq!(restored.summary, page.summary);
        assert_eq!(restored.sources, page.sources);
        assert_eq!(restored.tags, page.tags);
        assert_eq!(repo.resolve(&space, "alias").unwrap().unwrap().id, page.id);
        assert!(restored.rev > page.rev);
        assert!(repo.rollback("delete", "user").is_err());
    }

    #[test]
    fn team_import_preserves_ids_and_three_way_conflicts() {
        let (source, space) = repo();
        let page = source.write_page(&space, input("Shared", "base"), "user", None).unwrap();
        let exported = source.team_export(&space).unwrap();
        let file = exported.into_iter().find(|file| file.name == format!("{}.md", page.id)).unwrap();
        let (target, target_space) = repo();
        let fresh = target.team_import(&target_space, std::slice::from_ref(&file), "user").unwrap();
        assert_eq!(fresh.imported, vec![page.id.clone()]);
        let mut edited = file.clone();
        edited.markdown = edited.markdown.strip_suffix("base").unwrap().to_owned() + "incoming";
        target.team_import(&target_space, std::slice::from_ref(&edited), "user").unwrap();
        assert_eq!(target.page(&page.id).unwrap().unwrap().body, "incoming");
        target
            .write_page(&target_space, WikiPageInput { id: page.id.clone(), ..input("Shared", "local") }, "user", None)
            .unwrap();
        let merge = target.team_import(&target_space, &[edited], "user").unwrap();
        assert_eq!(merge.conflicts.len(), 1);
        assert_eq!(target.page(&page.id).unwrap().unwrap().body, "local");
        assert!(target.page(&merge.conflicts[0]).unwrap().unwrap().body.contains("incoming"));
        target.rollback(&merge.op_id, "user").unwrap();
        assert!(target.page(&merge.conflicts[0]).unwrap().is_none());
        assert_eq!(target.team_import(&target_space, &[file], "user").unwrap().unchanged, 1);
    }
    #[test]
    fn preview_tracks_first_before_and_last_after_then_closes_writes() {
        let (repo, space) = repo();
        let page = repo.write_page(&space, input("Before", "original"), "user", None).unwrap();
        for body in ["first", "second"] {
            repo.write_page(
                &space,
                WikiPageInput {
                    id: page.id.clone(),
                    kind: "answer".into(),
                    summary: Some("changed summary".into()),
                    ..input("After", body)
                },
                "agent",
                Some("edit"),
            )
            .unwrap();
        }
        let preview = repo.operation_preview("edit").unwrap();
        assert_eq!(preview.pages[0].before.as_ref().unwrap().title, "Before");
        assert_eq!(preview.pages[0].after.as_ref().unwrap().body, "second");
        assert_eq!(preview.pages[0].before_rev, Some(1));
        assert_eq!(preview.pages[0].after_rev, 3);
        repo.accept_operation("edit").unwrap();
        assert!(repo.write_page(&space, input("Forbidden append", "text"), "agent", Some("edit")).is_err());
        repo.rollback("edit", "user").unwrap();
        let restored = repo.page(&page.id).unwrap().unwrap();
        assert_eq!(restored.slug, page.slug);
        assert_eq!(restored.kind, page.kind);
        assert_eq!(restored.summary, page.summary);
        assert_eq!(restored.body, page.body);
        assert!(repo.resolve(&space, "After").unwrap().is_none());
    }

    #[test]
    fn rollback_refuses_a_reclaimed_alias_atomically() {
        let (repo, space) = repo();
        let page = repo
            .write_page(
                &space,
                WikiPageInput { aliases: vec!["shared alias".into()], ..input("Deleted", "original") },
                "user",
                None,
            )
            .unwrap();
        repo.delete_page(&page.id, "agent", Some("delete")).unwrap();
        let created =
            repo.write_page(&space, input("Created", "keep until rollback succeeds"), "agent", Some("delete")).unwrap();
        let other = repo
            .write_page(
                &space,
                WikiPageInput { aliases: vec!["shared alias".into()], ..input("Other", "intervening") },
                "user",
                None,
            )
            .unwrap();
        assert!(repo.rollback("delete", "user").is_err());
        assert!(repo.page(&page.id).unwrap().is_none());
        assert!(repo.page(&created.id).unwrap().is_some());
        assert_eq!(repo.resolve(&space, "shared alias").unwrap().unwrap().id, other.id);
    }

    #[test]
    fn fresh_team_schema_keeps_identity_and_undo_restores_seed() {
        let (source, space) = repo();
        let schema = source.resolve(&space, "WIKI").unwrap().unwrap();
        let mut files = source.team_export(&space).unwrap();
        for file in &mut files {
            file.markdown = file.markdown.replace('\n', "\r\n");
        }
        let (target, target_space) = repo();
        let seed = target.resolve(&target_space, "WIKI").unwrap().unwrap();
        let imported = target.team_import(&target_space, &files, "user").unwrap();
        assert_eq!(target.resolve(&target_space, "WIKI").unwrap().unwrap().id, schema.id);
        assert!(target.page(&seed.id).unwrap().is_none());
        assert!(target.operation_ids(&target_space).unwrap().contains(&imported.op_id));
        assert_eq!(target.team_import(&target_space, &files, "user").unwrap().unchanged, 1);
        target.rollback(&imported.op_id, "user").unwrap();
        assert_eq!(target.resolve(&target_space, "WIKI").unwrap().unwrap().id, seed.id);
    }

    #[test]
    fn team_import_cannot_claim_another_spaces_identity() {
        let (repo, space) = repo();
        let other = repo.ensure_space("project", "other", "Other").unwrap().id;
        let files = repo.team_export(&space).unwrap();
        let before = repo.index(&other).unwrap();
        assert!(repo.team_import(&other, &files, "user").is_err());
        assert_eq!(repo.index(&other).unwrap(), before);
    }
}
