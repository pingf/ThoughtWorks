//! The wiki's link graph (plans/4.md §5): Obsidian-style global and local graphs,
//! backlinks, shortest paths and hubs, with recursive CTEs (`USING KEY` keeps one row per
//! visited node, so a breadth-first walk never re-expands a node).

use crate::engine::Store;
use crate::error::StoreResult;
use duckdb::params;

/// A page, unresolved target, tag, or source in the graph.
#[derive(Clone, Debug, PartialEq, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct GraphNode {
    /// Page id, or a namespaced `ghost:`, `tag:` or `source:` id.
    pub id: String,
    pub title: String,
    /// The page kind, or `ghost`, `tag`, or `source`.
    pub kind: String,
    pub tags: Vec<String>,
    /// Links in plus links out.
    pub degree: i64,
    /// Hops from the root (local graph), else 0.
    pub depth: i32,
    pub updated_at: String,
    pub slug: String,
    pub created_at: String,
}

/// A link between two nodes (one per pair, direction and kind).
#[derive(Clone, Debug, PartialEq, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct GraphEdge {
    pub source: String,
    pub target: String,
    pub count: i64,
    pub kind: String,
}

/// A graph with what was left out.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct LocalGraph {
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
    /// Nodes beyond `max_nodes`, dropped lowest degree first.
    pub omitted: i64,
}

/// Page filters are applied before neighborhoods, synthetic nodes and the node cap.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct WikiGraphFilters {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kinds: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_tags: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_sources: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_orphans: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_after: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_before: Option<String>,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct WikiConnection {
    pub page_id: String,
    pub title: String,
    pub target: String,
    pub context: String,
    pub anchor: String,
    pub line: i32,
    pub unresolved: bool,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct WikiConnections {
    pub backlinks: Vec<WikiConnection>,
    pub outgoing: Vec<WikiConnection>,
    pub mentions: Vec<WikiConnection>,
}

/// Graph queries over one store.
pub struct WikiGraph<'a> {
    store: &'a Store,
}

const EDGES: &str = "
  SELECT l.src AS a, coalesce(l.dst, 'ghost:' || l.dst_unresolved) AS b, l.kind FROM wiki_link l
  JOIN wiki_page p ON p.id = l.src
  LEFT JOIN wiki_page target ON target.id = l.dst
  WHERE p.space_id = ?1 AND l.src IS DISTINCT FROM l.dst
    AND (l.dst IS NULL OR target.space_id = p.space_id)";

impl<'a> WikiGraph<'a> {
    pub(super) fn new(store: &'a Store) -> Self {
        Self { store }
    }

    /// Every matching page and its enabled synthetic neighbors in the space.
    pub fn global(
        &self, space: &str, ghosts: bool, max_nodes: usize, filters: Option<&WikiGraphFilters>,
    ) -> StoreResult<LocalGraph> {
        self.store.with(|c| {
            prepare(c, space, ghosts, filters)?;
            c.execute_batch("CREATE OR REPLACE TEMP TABLE g_nodes AS SELECT id, 0::INTEGER AS depth FROM g_candidates")?;
            collect(c, max_nodes)
        })
    }

    /// The bounded neighborhood of a matching root, traversing enabled edges in either direction.
    pub fn local(
        &self, space: &str, root: &str, depth: i32, ghosts: bool, max_nodes: usize,
        filters: Option<&WikiGraphFilters>,
    ) -> StoreResult<LocalGraph> {
        self.store.with(|c| {
            prepare(c, space, ghosts, filters)?;
            c.execute_batch("CREATE OR REPLACE TEMP TABLE g_nodes (id VARCHAR PRIMARY KEY, depth INTEGER)")?;
            // The recurring table contains every visited key, so cycles never replace shorter depths.
            c.execute(
                "INSERT INTO g_nodes
                 WITH RECURSIVE e AS (SELECT a, b FROM g_edges UNION ALL SELECT b, a FROM g_edges),
                 hood(node, depth) USING KEY (node) AS (
                   SELECT id, 0::INTEGER FROM g_candidates WHERE id = ?1
                   UNION
                   SELECT DISTINCT e.b, h.depth + 1 FROM hood h JOIN e ON e.a = h.node
                   WHERE h.depth < ?2
                     AND NOT EXISTS (SELECT 1 FROM recurring.hood seen WHERE seen.node = e.b)
                 )
                 SELECT node, depth FROM hood",
                params![root, depth.clamp(0, 5)],
            )?;
            collect(c, max_nodes)
        })
    }

    /// Linked references and unlinked prose mentions, scoped to the target page's space.
    pub fn connections(&self, page: &str) -> StoreResult<WikiConnections> {
        self.store.with(|c| {
            let mut result = WikiConnections::default();
            let mut stmt = c.prepare(
                "SELECT src.id, src.title, src.title, split_part(src.body, chr(10), l.line),
                        coalesce(l.anchor, ''), l.line, false
                 FROM wiki_link l JOIN wiki_page src ON src.id = l.src
                 JOIN wiki_page dst ON dst.id = l.dst AND dst.space_id = src.space_id
                 WHERE dst.id = ? AND src.id <> dst.id ORDER BY lower(src.title), src.id, l.line",
            )?;
            result.backlinks = stmt.query_map([page], connection_row)?.collect::<Result<_, _>>()?;
            let mut stmt = c.prepare(
                "SELECT coalesce(dst.id, 'ghost:' || l.dst_unresolved), coalesce(dst.title, l.dst_unresolved),
                        l.dst_unresolved, split_part(src.body, chr(10), l.line), coalesce(l.anchor, ''),
                        l.line, l.dst IS NULL
                 FROM wiki_link l JOIN wiki_page src ON src.id = l.src
                 LEFT JOIN wiki_page dst ON dst.id = l.dst
                 WHERE src.id = ? AND (l.dst IS NULL OR dst.space_id = src.space_id)
                 ORDER BY l.line, l.dst_unresolved, l.kind",
            )?;
            result.outgoing = stmt.query_map([page], connection_row)?.collect::<Result<_, _>>()?;
            let mut stmt = c.prepare(
                "SELECT title AS name FROM wiki_page WHERE id = ?1
                 UNION SELECT slug FROM wiki_page WHERE id = ?1
                 UNION SELECT a.alias FROM wiki_alias a JOIN wiki_page p ON p.id = a.page_id
                       AND p.space_id = a.space_id WHERE p.id = ?1",
            )?;
            let names = stmt.query_map([page], |r| r.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            let names: Vec<_> = names.into_iter().map(|n| n.to_lowercase()).filter(|n| !n.is_empty()).collect();
            let mut stmt = c.prepare(
                "SELECT src.id, src.title, src.body FROM wiki_page src JOIN wiki_page target
                 ON target.space_id = src.space_id WHERE target.id = ? AND src.id <> target.id
                 ORDER BY lower(src.title), src.id",
            )?;
            let mut rows = stmt.query([page])?;
            while let Some(row) = rows.next()? {
                let body: String = row.get(2)?;
                let mut mentions = super::links::unlinked_mentions(&body, &names).peekable();
                if mentions.peek().is_none() {
                    continue;
                }
                let id: String = row.get(0)?;
                let title: String = row.get(1)?;
                for (line, context) in mentions {
                    result.mentions.push(WikiConnection {
                        page_id: id.clone(), title: title.clone(), target: title.clone(), context: context.to_owned(),
                        anchor: String::new(), line, unresolved: false,
                    });
                }
            }
            Ok(result)
        })
    }

    /// Pages linking to `page`, with the line of each link.
    pub fn backlinks(&self, page: &str) -> StoreResult<Vec<(String, String, i32)>> {
        self.store.with(|c| {
            let mut stmt = c.prepare(
                "SELECT p.id, p.title, l.line FROM wiki_link l JOIN wiki_page p ON p.id = l.src
                 JOIN wiki_page target ON target.id = l.dst AND target.space_id = p.space_id
                 WHERE l.dst = ? AND l.src <> l.dst ORDER BY lower(p.title), l.line",
            )?;
            let rows = stmt.query_map([page], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
    }

    /// Pages and ghosts `page` links to.
    pub fn outlinks(&self, page: &str) -> StoreResult<Vec<(Option<String>, String, i32)>> {
        self.store.with(|c| {
            let mut stmt = c.prepare(
                "SELECT l.dst, coalesce(p.title, l.dst_unresolved), l.line FROM wiki_link l
                 JOIN wiki_page src ON src.id = l.src
                 LEFT JOIN wiki_page p ON p.id = l.dst WHERE l.src = ?
                 AND (l.dst IS NULL OR p.space_id = src.space_id) ORDER BY l.line",
            )?;
            let rows = stmt.query_map([page], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
    }

    /// The shortest link path from `from` to `to` (either direction), as page ids.
    pub fn path(&self, space: &str, from: &str, to: &str, max_depth: i32) -> StoreResult<Option<Vec<String>>> {
        self.store.with(|c| {
            let mut stmt = c.prepare(&format!(
                "WITH RECURSIVE e AS (SELECT a, b FROM ({EDGES}) UNION SELECT b, a FROM ({EDGES})),
                 walk(node, depth, trail) USING KEY (node) AS (
                   SELECT id, 0, [id] FROM wiki_page WHERE id = ?2 AND space_id = ?1
                   UNION
                   SELECT e.b, w.depth + 1, list_append(w.trail, e.b) FROM walk w JOIN e ON e.a = w.node
                   WHERE w.depth < ?4 AND e.b NOT LIKE 'ghost:%'
                     AND NOT EXISTS (SELECT 1 FROM recurring.walk seen WHERE seen.node = e.b)
                   QUALIFY row_number() OVER (PARTITION BY e.b ORDER BY w.trail) = 1
                 )
                 SELECT to_json(trail)::VARCHAR FROM walk WHERE node = ?3"
            ))?;
            let mut rows = stmt.query(params![space, from, to, max_depth])?;
            match rows.next()? {
                Some(row) => Ok(Some(serde_json::from_str(&row.get::<_, String>(0)?)?)),
                None => Ok(None),
            }
        })
    }

    /// The `n` pages with the most inbound links.
    pub fn hubs(&self, space: &str, n: usize) -> StoreResult<Vec<(String, String, i64)>> {
        self.store.with(|c| {
            let mut stmt = c.prepare(
                "SELECT p.id, p.title, count(l.src) AS inbound FROM wiki_page p
                 LEFT JOIN wiki_link l ON l.dst = p.id AND l.src <> p.id
                 WHERE p.space_id = ? GROUP BY p.id, p.title ORDER BY inbound DESC, lower(p.title) LIMIT ?",
            )?;
            let rows = stmt.query_map(params![space, n as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
    }
}

fn connection_row(r: &duckdb::Row<'_>) -> duckdb::Result<WikiConnection> {
    Ok(WikiConnection {
        page_id: r.get(0)?, title: r.get(1)?, target: r.get(2)?, context: r.get(3)?, anchor: r.get(4)?,
        line: r.get(5)?, unresolved: r.get(6)?,
    })
}

/// Materialize a scoped, filtered graph once; subsequent queries never scan per node.
fn prepare(c: &duckdb::Connection, space: &str, ghosts: bool, filters: Option<&WikiGraphFilters>) -> StoreResult<()> {
    let defaults = WikiGraphFilters::default();
    let f = filters.unwrap_or(&defaults);
    let orphan_filter = if f.show_orphans.unwrap_or(true) { "" } else {
        "AND p.id IN (SELECT a FROM scoped_edges UNION ALL SELECT b FROM scoped_edges)"
    };
    c.execute_batch(
        "CREATE OR REPLACE TEMP TABLE g_candidates (
           id VARCHAR, title VARCHAR, kind VARCHAR, tags VARCHAR[], slug VARCHAR,
           created_at TIMESTAMPTZ, updated_at TIMESTAMPTZ)",
    )?;
    c.execute(
        &format!("INSERT INTO g_candidates
         WITH scoped_edges AS ({EDGES})
         SELECT p.id, p.title, p.kind, coalesce(t.tags, []::VARCHAR[]), p.slug,
                p.created_at, p.updated_at
         FROM wiki_page p LEFT JOIN
           (SELECT page_id, list(tag ORDER BY tag) AS tags FROM wiki_tag GROUP BY page_id) t
           ON t.page_id = p.id
         WHERE p.space_id = ?1
           AND (?2 = '' OR contains(lower(p.title), lower(?2)) OR contains(lower(p.slug), lower(?2)))
           AND (?3 = '[]' OR p.kind IN (SELECT unnest(?3::VARCHAR[])))
           AND list_has_all(coalesce(t.tags, []::VARCHAR[]), ?4::VARCHAR[])
           {orphan_filter}
           AND (?5 IS NULL OR p.updated_at >= CAST(?5 AS TIMESTAMPTZ))
           AND (?6 IS NULL OR p.updated_at <= CAST(?6 AS TIMESTAMPTZ))"),
        params![space, f.query.as_deref().unwrap_or("").trim(),
            serde_json::to_string(f.kinds.as_deref().unwrap_or_default())?,
            serde_json::to_string(f.tags.as_deref().unwrap_or_default())?,
            f.updated_after, f.updated_before],
    )?;
    c.execute_batch("CREATE OR REPLACE TEMP TABLE g_pages AS SELECT id FROM g_candidates")?;
    if ghosts {
        c.execute_batch(
            "INSERT INTO g_candidates
             SELECT DISTINCT 'ghost:' || l.dst_unresolved, l.dst_unresolved, 'ghost', [], l.dst_unresolved, NULL, NULL
             FROM wiki_link l JOIN g_pages p ON p.id = l.src WHERE l.dst IS NULL",
        )?;
    }
    c.execute_batch(
        "CREATE OR REPLACE TEMP TABLE g_edges AS
         SELECT l.src AS a, b.id AS b, l.kind FROM wiki_link l
         JOIN g_candidates a ON a.id = l.src
         JOIN g_candidates b ON b.id = coalesce(l.dst, 'ghost:' || l.dst_unresolved)
         WHERE l.src IS DISTINCT FROM l.dst",
    )?;
    if f.show_tags.unwrap_or(false) {
        c.execute_batch(
            "INSERT INTO g_candidates SELECT DISTINCT 'tag:' || t.tag, t.tag, 'tag', [], t.tag, NULL, NULL
             FROM wiki_tag t JOIN g_pages p ON p.id = t.page_id;
             INSERT INTO g_edges SELECT t.page_id, 'tag:' || t.tag, 'tag'
             FROM wiki_tag t JOIN g_pages p ON p.id = t.page_id",
        )?;
    }
    if f.show_sources.unwrap_or(false) {
        c.execute(
            "INSERT INTO g_candidates SELECT DISTINCT 'source:' || s.id, coalesce(s.title, s.uri, s.id),
               'source', [], coalesce(s.uri, ''), s.added_at, coalesce(s.ingested_at, s.added_at)
             FROM wiki_source s JOIN wiki_page_source ps ON ps.source_id = s.id
             JOIN g_pages p ON p.id = ps.page_id WHERE s.space_id = ?",
            [space],
        )?;
        c.execute_batch(
            "INSERT INTO g_edges SELECT ps.page_id, 'source:' || ps.source_id, 'source'
             FROM wiki_page_source ps JOIN g_pages p ON p.id = ps.page_id
             JOIN g_candidates s ON s.id = 'source:' || ps.source_id",
        )?;
    }
    Ok(())
}

/// Count after filtering and neighborhood selection, then trim and return induced edges.
fn collect(c: &duckdb::Connection, max_nodes: usize) -> StoreResult<LocalGraph> {
    let total: i64 = c.query_row("SELECT count(*) FROM g_nodes", [], |r| r.get(0))?;
    c.execute_batch(
        "CREATE OR REPLACE TEMP TABLE g_degree AS
         SELECT id, count(*) AS degree FROM (SELECT a AS id FROM g_edges UNION ALL SELECT b FROM g_edges)
         GROUP BY id",
    )?;
    c.execute(
        "CREATE OR REPLACE TEMP TABLE g_keep AS
         SELECT n.id, n.depth, coalesce(d.degree, 0) AS degree
         FROM g_nodes n LEFT JOIN g_degree d ON d.id = n.id
         ORDER BY n.depth, degree DESC, n.id LIMIT ?",
        [max_nodes as i64],
    )?;
    let mut stmt = c.prepare(
        "SELECT p.id, p.title, p.kind, to_json(p.tags)::VARCHAR, n.degree, n.depth,
                coalesce(strftime(make_timestamp_ms(epoch_ms(p.updated_at)), '%Y-%m-%dT%H:%M:%S.%fZ'), ''), p.slug,
                coalesce(strftime(make_timestamp_ms(epoch_ms(p.created_at)), '%Y-%m-%dT%H:%M:%S.%fZ'), '')
         FROM g_keep n JOIN g_candidates p ON p.id = n.id
         ORDER BY n.depth, n.degree DESC, n.id",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((GraphNode {
            id: r.get(0)?, title: r.get(1)?, kind: r.get(2)?, tags: Vec::new(), degree: r.get(4)?,
            depth: r.get(5)?, updated_at: r.get(6)?, slug: r.get(7)?, created_at: r.get(8)?,
        }, r.get::<_, String>(3)?))
    })?;
    let mut nodes = Vec::new();
    for row in rows {
        let (mut node, tags) = row?;
        node.tags = serde_json::from_str(&tags)?;
        nodes.push(node);
    }
    let mut stmt = c.prepare(
        "SELECT a, b, count(*), kind FROM g_edges
         WHERE a IN (SELECT id FROM g_keep) AND b IN (SELECT id FROM g_keep)
         GROUP BY a, b, kind ORDER BY a, b, kind",
    )?;
    let edges = stmt.query_map([], |r| Ok(GraphEdge {
        source: r.get(0)?, target: r.get(1)?, count: r.get(2)?, kind: r.get(3)?,
    }))?.collect::<Result<_, _>>()?;
    Ok(LocalGraph { omitted: total - nodes.len() as i64, nodes, edges })
}
