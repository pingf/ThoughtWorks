//! Hybrid search over wiki chunks (plans/4.md §4.4): BM25 (`fts`), vector nearest
//! neighbours (`vss` HNSW, or brute-force cosine), and fuzzy title / alias matching, fused
//! with reciprocal rank fusion. Each part degrades on its own: no `fts` → `ILIKE`,
//! no vectors → BM25 + fuzzy only.

use crate::engine::Extensions;
use crate::error::StoreResult;
use duckdb::{Connection, OptionalExt, params};
use std::{
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
    sync::{LazyLock, mpsc},
};

// Reused across Wiki indexes. If workers cannot be created, retrieval stays serial.
static LEXICAL_WORKERS: LazyLock<Option<rayon::ThreadPool>> = LazyLock::new(|| {
    rayon::ThreadPoolBuilder::new().num_threads(2).thread_name(|i| format!("wiki-search-{i}")).build().ok()
});

/// RRF constant (Cormack et al.).
const RRF_K: f64 = 60.0;
const MAX_CHUNK: usize = 1500;
const OVERLAP: usize = 150;
const CANDIDATES: usize = 50;

/// Which retrievers produced a hit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct SearchMode {
    pub bm25: bool,
    pub vector: bool,
    pub fuzzy: bool,
}

/// One page in the results, with its best chunk.
#[derive(Clone, Debug, PartialEq, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct SearchHit {
    pub page_id: String,
    pub title: String,
    pub kind: String,
    pub heading: String,
    pub snippet: String,
    pub start_line: i32,
    pub chunk_id: i64,
    pub end_line: i32,
    /// Character ranges in the plain-text snippet.
    pub highlights: Vec<(u32, u32)>,
    pub score: f64,
    pub via: SearchMode,
}

/// A chunk of a page: its heading path, text and line span.
#[derive(Clone, Debug, PartialEq)]
pub struct Chunk {
    pub heading: String,
    pub text: String,
    pub start_line: i32,
    pub end_line: i32,
}

/// Splits a page by Markdown headings, then long sections into windows of at most
/// `MAX_CHUNK` characters overlapping by `OVERLAP`.
pub fn chunk_page(title: &str, tags: &[String], body: &str) -> Vec<Chunk> {
    let mut sections: Vec<(Vec<String>, Vec<&str>, i32)> = vec![(vec![], vec![], 1)];
    let mut path: Vec<(usize, String)> = Vec::new();
    let mut fence = false;
    for (i, line) in body.lines().enumerate() {
        let t = line.trim_start();
        if t.starts_with("```") || t.starts_with("~~~") {
            fence = !fence;
        }
        let level = t.chars().take_while(|c| *c == '#').count();
        if !fence && (1..=6).contains(&level) && t[level..].starts_with(' ') {
            path.retain(|(l, _)| *l < level);
            path.push((level, t[level..].trim().to_owned()));
            sections.push((path.iter().map(|p| p.1.clone()).collect(), vec![line], i as i32 + 1));
            continue;
        }
        sections.last_mut().unwrap().1.push(line);
    }
    let prefix = std::iter::once(title.to_owned()).chain(tags.iter().map(|t| format!("#{t}"))).collect::<Vec<_>>();
    let mut out = Vec::new();
    for (heads, lines, start) in sections {
        let text = lines.join("\n");
        if text.is_empty() && heads.is_empty() {
            continue;
        }
        let heading = prefix.iter().cloned().chain(heads).collect::<Vec<_>>().join(" › ");
        let end = start + lines.len().saturating_sub(1) as i32;
        let chars: Vec<char> = text.chars().collect();
        if chars.len() <= MAX_CHUNK {
            out.push(Chunk { heading, text, start_line: start, end_line: end });
            continue;
        }
        let mut from = 0;
        while from < chars.len() {
            let to = (from + MAX_CHUNK).min(chars.len());
            let start_line = start + chars[..from].iter().filter(|c| **c == '\n').count() as i32;
            let end_line = start_line + chars[from..to].iter().filter(|c| **c == '\n').count() as i32;
            out.push(Chunk { heading: heading.clone(), text: chars[from..to].iter().collect(), start_line, end_line });
            if to == chars.len() {
                break;
            }
            from = to - OVERLAP;
        }
    }
    if out.is_empty() {
        out.push(Chunk { heading: prefix.join(" › "), text: String::new(), start_line: 1, end_line: 1 });
    }
    out
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x3040..=0x30ff | 0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xac00..=0xd7af | 0xf900..=0xfaff)
}

/// Text for the full-text index: words as they are, CJK runs as overlapping bigrams (the
/// `fts` tokenizer splits on whitespace and punctuation, which CJK text has none of).
pub fn cjk_tokens(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 2);
    let mut run: Vec<char> = Vec::new();
    let flush = |run: &mut Vec<char>, out: &mut String| {
        match run.len() {
            0 => {}
            1 => {
                out.push(' ');
                out.push(run[0]);
            }
            _ => {
                for w in run.windows(2) {
                    out.push(' ');
                    out.extend(w);
                }
            }
        }
        run.clear();
        out.push(' ');
    };
    for c in text.chars() {
        if is_cjk(c) {
            run.push(c);
        } else {
            if !run.is_empty() {
                flush(&mut run, &mut out);
            }
            out.push(c);
        }
    }
    flush(&mut run, &mut out);
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Replaces the page's chunks and marks the full-text index stale.
pub(super) fn index_page(
    c: &Connection,
    space: &str,
    page: &str,
    rev: i32,
    title: &str,
    tags: &[String],
    body: &str,
) -> StoreResult<()> {
    remove_chunks(c, page)?;
    let chunks = chunk_page(title, tags, body);
    let mut ids = c.prepare("SELECT nextval('wiki_chunk_id') FROM range(?)")?;
    let ids = ids.query_map([chunks.len() as i64], |r| r.get::<_, i64>(0))?.collect::<Result<Vec<_>, _>>()?;
    {
        let mut appender = c.appender("wiki_chunk")?;
        for ((ord, chunk), id) in chunks.into_iter().enumerate().zip(ids) {
            let tokens = cjk_tokens(&format!("{}\n{}", chunk.heading, chunk.text));
            appender.append_row(params![
                id,
                page,
                space,
                ord as i32,
                chunk.heading,
                chunk.text,
                tokens,
                chunk.start_line,
                chunk.end_line,
                rev
            ])?;
        }
        appender.flush()?;
    }
    c.execute("INSERT OR IGNORE INTO wiki_chunk_pending SELECT id FROM wiki_chunk WHERE page_id=?", [page])?;
    mark_stale(c)
}

pub(super) fn unindex_page(c: &Connection, page: &str) -> StoreResult<()> {
    remove_chunks(c, page)?;
    mark_stale(c)
}

fn remove_chunks(c: &Connection, page: &str) -> StoreResult<()> {
    c.execute("DELETE FROM wiki_chunk_pending WHERE chunk_id IN (SELECT id FROM wiki_chunk WHERE page_id=?)", [page])?;
    c.execute("DELETE FROM wiki_chunk_vec WHERE chunk_id IN (SELECT id FROM wiki_chunk WHERE page_id = ?)", [page])?;
    c.execute("DELETE FROM wiki_chunk WHERE page_id = ?", [page])?;
    Ok(())
}

fn mark_stale(c: &Connection) -> StoreResult<()> {
    c.execute("INSERT INTO wiki_index_state VALUES ('generation','1') ON CONFLICT(key) DO UPDATE SET value=CAST(CAST(wiki_index_state.value AS BIGINT)+1 AS VARCHAR)", [])?;
    c.execute("DELETE FROM wiki_index_state WHERE key='hnsw'", [])?;
    c.execute("INSERT OR REPLACE INTO wiki_index_state VALUES ('fts', 'stale')", [])?;
    Ok(())
}

fn fts_state(c: &Connection) -> StoreResult<Option<String>> {
    Ok(c.query_row("SELECT value FROM wiki_index_state WHERE key = 'fts'", [], |r| r.get(0)).optional()?)
}

/// Rebuilds the BM25 index when chunks changed since the last build (the `fts` index does
/// not follow table updates). Returns whether it rebuilt.
pub(super) fn refresh_fts(c: &Connection, ext: Extensions) -> StoreResult<bool> {
    if !ext.fts || fts_state(c)?.as_deref() == Some("fresh") {
        return Ok(false);
    }
    c.execute_batch(
        "PRAGMA create_fts_index('wiki_chunk', 'id', 'heading', 'tokens', stemmer = 'porter', stopwords = 'english',
           ignore = '[^\\p{L}\\p{N}]+', strip_accents = 1, lower = 1, overwrite = 1)",
    )?;
    c.execute("INSERT OR REPLACE INTO wiki_index_state VALUES ('fts', 'fresh')", [])?;
    Ok(true)
}

pub(super) fn chunks_without_vectors(c: &Connection, model: &str, limit: usize) -> StoreResult<Vec<(i64, String)>> {
    let mut stmt = c.prepare(
        "SELECT ch.id, ch.heading || '\n' || ch.text FROM wiki_chunk ch
         LEFT JOIN wiki_chunk_vec v ON v.chunk_id = ch.id AND v.model = ?
         WHERE v.chunk_id IS NULL ORDER BY ch.id LIMIT ?",
    )?;
    let rows = stmt.query_map(params![model, limit as i64], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

pub(super) fn put_vectors(c: &Connection, model: &str, vectors: &[(i64, Vec<f32>)]) -> StoreResult<()> {
    if vectors.is_empty() {
        return Ok(());
    }
    let configured: Option<String> =
        c.query_row("SELECT value FROM wiki_index_state WHERE key='model'", [], |r| r.get(0)).optional()?;
    let dimension = vectors[0].1.len();
    if configured.as_deref() != Some(format!("{model}|{dimension}").as_str()) {
        return Err(crate::StoreError::Invalid("embedding model changed; discard stale batch".into()));
    }
    if vectors
        .iter()
        .any(|(_, v)| v.len() != dimension || v.iter().any(|n| !n.is_finite()) || !v.iter().any(|n| *n != 0.0))
    {
        return Err(crate::StoreError::Invalid("invalid embedding vector".into()));
    }
    for (id, vec) in vectors {
        let literal = format!("[{}]", vec.iter().map(|v| v.to_string()).collect::<Vec<_>>().join(","));
        c.execute(
            "INSERT OR REPLACE INTO wiki_chunk_vec
             SELECT ?, ?, ?, vec, sqrt(list_inner_product(vec, vec)) FROM (SELECT ?::FLOAT[] AS vec)
             WHERE EXISTS (SELECT 1 FROM wiki_chunk WHERE id=?)",
            params![id, model, vec.len() as i32, literal, id],
        )?;
    }
    Ok(())
}

fn ranked(c: &Connection, sql: &str, args: &[&dyn duckdb::ToSql]) -> StoreResult<Vec<i64>> {
    let mut stmt = c.prepare(sql)?;
    let rows = stmt.query_map(args, |r| r.get::<_, i64>(0))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn bm25(fts: &crate::Store, space: &str, tokens: &str) -> StoreResult<Vec<i64>> {
    fts.read(|c| {
        ranked(
            c,
            &format!(
                "SELECT id FROM (SELECT id, fts_main_wiki_chunk.match_bm25(id, ?) AS s FROM wiki_chunk WHERE space_id = ?)
                 WHERE s IS NOT NULL ORDER BY s DESC LIMIT {CANDIDATES}"
            ),
            &[&tokens, &space],
        )
    })
}

/// The three retrievers, fused by RRF, best chunk per page.
pub(super) fn search(
    c: &Connection,
    fts: Option<&crate::Store>,
    space: &str,
    query: &str,
    query_vec: Option<&[f32]>,
    limit: usize,
) -> StoreResult<Vec<SearchHit>> {
    let query = query.trim();
    if query.is_empty() {
        return Ok(Vec::new());
    }
    let tokens = cjk_tokens(query);
    // 1) Lexical: BM25 when the index is current, else ILIKE on every term.
    let pending: i64 = c.query_row("SELECT count(*) FROM wiki_chunk_pending", [], |r| r.get(0))?;
    let fts_ready = pending == 0 && fts.is_some() && fts_state(c)?.as_deref() == Some("fresh");
    let (lexical, lexical_task) = if fts_ready {
        let fts = fts.expect("fresh FTS snapshot");
        if let Some(workers) = LEXICAL_WORKERS.as_ref() {
            let fts = fts.clone();
            let space = space.to_owned();
            let (send, receive) = mpsc::sync_channel(1);
            workers.spawn(move || {
                // Propagate panics to the calling search instead of Rayon's detached
                // task handler, which would otherwise abort the process.
                let result = catch_unwind(AssertUnwindSafe(|| bm25(&fts, &space, &tokens)));
                let _ = send.send(result);
            });
            (Vec::new(), Some(receive))
        } else {
            (bm25(fts, space, &tokens)?, None)
        }
    } else {
        let terms: Vec<String> =
            tokens.split_whitespace().map(|t| format!("%{}%", t.replace(['%', '_'], ""))).collect();
        let conds = terms.iter().map(|_| "tokens ILIKE ?").collect::<Vec<_>>().join(" AND ");
        let mut args: Vec<&dyn duckdb::ToSql> = vec![&space];
        args.extend(terms.iter().map(|t| t as &dyn duckdb::ToSql));
        (
            ranked(
                c,
                &format!(
                    "SELECT id FROM wiki_chunk WHERE space_id = ? AND {conds} ORDER BY page_rev DESC LIMIT {CANDIDATES}"
                ),
                &args,
            )?,
            None,
        )
    };
    // Keep every mutable-index query on its existing writer and hold that connection
    // from the freshness check through hydration. Only immutable BM25 runs elsewhere.
    let other_retrievers = (|| -> StoreResult<_> {
        // 2) Semantic: nearest chunks by cosine distance (HNSW index when vss is loaded).
        let vector = match query_vec.filter(|v| !v.is_empty()) {
            Some(v) if v.iter().all(|n| n.is_finite()) && v.iter().any(|n| *n != 0.0) => {
                let literal = serde_json::to_string(v)?;
                let dim = v.len();
                let hnsw_ready = c
                    .query_row("SELECT value FROM wiki_index_state WHERE key='hnsw'", [], |r| r.get::<_, String>(0))
                    .optional()?
                    .is_some();
                let incomplete: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM wiki_chunk ch LEFT JOIN wiki_chunk_vec v ON v.chunk_id=ch.id WHERE v.chunk_id IS NULL)", [], |r| r.get(0))?;
                if incomplete {
                    Vec::new()
                } else {
                    let nearest = if hnsw_ready {
                        let table = super::index::hnsw_table(space);
                        ranked(c, &format!("SELECT chunk_id FROM {table} ORDER BY array_cosine_distance(vec, ?::FLOAT[{dim}]) LIMIT {CANDIDATES}"), &[&literal]).ok()
                    } else {
                        None
                    };
                    nearest.unwrap_or_else(|| {
                        // Space membership needs only IDs. A semijoin keeps the stored
                        // vectors on the scan side instead of carrying them as join payload.
                        // The positive query norm is common to every row; cached document
                        // norms preserve cosine ordering without recomputing them per request.
                        ranked(
                            c,
                            &format!(
                                "SELECT chunk_id FROM wiki_chunk_vec
                     WHERE dim={dim} AND chunk_id IN (SELECT id FROM wiki_chunk WHERE space_id=?)
                     ORDER BY -list_inner_product(vec, ?::FLOAT[]) / norm LIMIT {CANDIDATES}"
                            ),
                            &[&space, &literal],
                        )
                        .unwrap_or_default()
                    })
                }
            }
            _ => Vec::new(),
        };
        // 3) Fuzzy: titles and aliases close to the query (typos, short queries).
        let fuzzy = ranked(
            c,
            "SELECT ch.id FROM (
           SELECT page_id, max(jaro_winkler_similarity(lower(name), lower(?))) AS s
           FROM (SELECT id AS page_id, title AS name FROM wiki_page WHERE space_id = ?
                 UNION ALL SELECT page_id, alias FROM wiki_alias WHERE space_id = ?)
           GROUP BY page_id HAVING s >= 0.85) f
         JOIN wiki_chunk ch ON ch.page_id = f.page_id AND ch.ord = 0 ORDER BY f.s DESC LIMIT 20",
            &[&query, &space, &space],
        )?;
        Ok((vector, fuzzy))
    })();
    let lexical = if let Some(task) = lexical_task {
        // Blocking here deliberately does not yield to Rayon's writer queue while
        // its connection mutex is held. Scoped Rayon waits can deadlock that queue.
        match task.recv().expect("lexical worker sends its outcome") {
            Ok(result) => result?,
            Err(panic) => resume_unwind(panic),
        }
    } else {
        lexical
    };
    let (vector, fuzzy) = other_retrievers?;

    let mut scores: std::collections::HashMap<i64, (f64, SearchMode)> = std::collections::HashMap::new();
    for (list, weight, which) in [(&lexical, 1.0, 0), (&vector, 1.0, 1), (&fuzzy, 0.5, 2)] {
        for (rank, id) in list.iter().enumerate() {
            let e = scores.entry(*id).or_default();
            e.0 += weight / (RRF_K + rank as f64 + 1.0);
            match which {
                0 => e.1.bm25 = true,
                1 => e.1.vector = true,
                _ => e.1.fuzzy = true,
            }
        }
    }
    let mut hits: Vec<SearchHit> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut ordered: Vec<_> = scores.into_iter().collect();
    ordered.sort_by(|a, b| b.1.0.total_cmp(&a.1.0).then(a.0.cmp(&b.0)));
    if ordered.is_empty() {
        return Ok(hits);
    }
    // Hydrate all candidates in one query, then retain the RRF order when choosing
    // each page's best chunk. Hub/recency boosts still apply after that choice.
    let ids = serde_json::to_string(&ordered.iter().map(|(id, _)| *id).collect::<Vec<_>>())?;
    let mut stmt = c.prepare(
        "SELECT ch.id, p.id, p.title, p.kind, ch.heading, ch.text, ch.start_line,
                p.inbound, epoch_ms(p.updated_at)::DOUBLE
         FROM wiki_chunk ch JOIN wiki_page p ON p.id = ch.page_id
         WHERE ch.id IN (SELECT unnest(?::BIGINT[]))",
    )?;
    type SearchRow = (String, String, String, String, String, i32, i64, f64);
    let mut rows = stmt
        .query_map([ids], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                (r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?),
            ))
        })?
        .collect::<Result<std::collections::HashMap<i64, SearchRow>, _>>()?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as f64;
    for (id, (score, via)) in ordered {
        let Some((page_id, title, kind, heading, text, start_line, inbound, updated)) = rows.remove(&id) else {
            continue;
        };
        if !seen.insert(page_id.clone()) {
            continue;
        }
        // Hubs (many inbound links) rank slightly higher.
        let age_days = ((now - updated) / 86_400_000.0).max(0.0);
        let score = score * if inbound >= 5 { 1.1 } else { 1.0 } * (1.0 + 0.05 / (1.0 + age_days / 30.0));
        let (snippet, line_offset, line_count, highlights) = snippet(&text, query);
        hits.push(SearchHit {
            page_id,
            title,
            kind,
            heading,
            snippet,
            start_line: start_line + line_offset,
            end_line: start_line + line_offset + line_count,
            chunk_id: id,
            highlights,
            score,
            via,
        });
    }
    hits.sort_by(|a, b| b.score.total_cmp(&a.score));
    hits.truncate(limit.min(100));
    Ok(hits)
}

/// Plain text, exact original line span, and Unicode character highlights.
fn snippet(text: &str, query: &str) -> (String, i32, i32, Vec<(u32, u32)>) {
    let chars: Vec<char> = text.chars().collect();
    let terms: Vec<Vec<char>> =
        query.split_whitespace().map(|q| q.chars().flat_map(char::to_lowercase).collect()).collect();
    let at = chars
        .iter()
        .enumerate()
        .find(|(i, _)| {
            terms
                .iter()
                .any(|term| chars[*i..].iter().take(term.len()).flat_map(|c| c.to_lowercase()).eq(term.iter().copied()))
        })
        .map(|(i, _)| i)
        .unwrap_or(0);
    let from = at.saturating_sub(60);
    let to = (from + 200).min(chars.len());
    let snippet: String = chars[from..to].iter().collect();
    let mut highlights = Vec::new();
    for i in from..to {
        for term in &terms {
            if i + term.len() <= to
                && chars[i..i + term.len()].iter().flat_map(|c| c.to_lowercase()).eq(term.iter().copied())
            {
                highlights.push(((i - from) as u32, (i - from + term.len()) as u32));
            }
        }
    }
    (
        snippet,
        chars[..from].iter().filter(|c| **c == '\n').count() as i32,
        chars[from..to].iter().filter(|c| **c == '\n').count() as i32,
        highlights,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunks_follow_headings_and_window_long_sections() {
        let body = format!("Intro line.\n\n# Setup\nInstall it.\n## Linux\napt install\n# Long\n{}", "x".repeat(3200));
        let chunks = chunk_page("Guide", &["howto".into()], &body);
        let heads: Vec<_> = chunks.iter().map(|c| c.heading.as_str()).collect();
        assert_eq!(heads[..3], ["Guide › #howto", "Guide › #howto › Setup", "Guide › #howto › Setup › Linux"]);
        let long: Vec<_> = chunks.iter().filter(|c| c.heading.ends_with("Long")).collect();
        assert_eq!(long.len(), 3);
        assert!(long.iter().all(|c| c.text.chars().count() <= MAX_CHUNK));
        assert_eq!(chunks[1].start_line, 3);
    }

    #[test]
    fn cjk_runs_become_bigrams() {
        assert_eq!(cjk_tokens("混合检索 uses DuckDB"), "混合 合检 检索 uses DuckDB");
        assert_eq!(cjk_tokens("库"), "库");
    }

    #[test]
    fn no_extensions_and_pending_fts_keep_scoped_hybrid_results() {
        let store = crate::Store::memory(super::super::index::MIGRATIONS, false).unwrap();
        store.transaction(|c| {
            c.execute_batch("INSERT INTO wiki_page VALUES ('p','s','Knowledge','concept',1,now(),0), ('foreign','other','Secret','concept',1,now(),0);
                INSERT INTO wiki_index_state VALUES ('model','m|2');")?;
            index_page(c, "s", "p", 1, "Knowledge", &[], "混合检索 lexical body")?;
            index_page(c, "other", "foreign", 1, "Secret", &[], "foreign scope")?;
            let vectors: Vec<_> = chunks_without_vectors(c, "m", 64)?.into_iter().map(|(id,_)| (id, vec![1.0,0.0])).collect();
            put_vectors(c, "m", &vectors)?;
            Ok(())
        }).unwrap();
        assert!(!store.extensions().vss && !store.extensions().fts);
        let hits = store.with(|c| search(c, None, "s", "混合检索", Some(&[1.0, 0.0]), 10)).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].page_id, "p");
        assert!(hits[0].via.bm25 && hits[0].via.vector);
        let typo = store.with(|c| search(c, None, "s", "Knowlege", None, 10)).unwrap();
        assert!(typo[0].via.fuzzy);
        let unavailable = store.with(|c| search(c, None, "s", "lexical", None, 10)).unwrap();
        assert!(unavailable[0].via.bm25 && !unavailable[0].via.vector);
    }
}
