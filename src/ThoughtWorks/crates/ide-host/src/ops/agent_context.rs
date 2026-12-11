//! Cross-window vectorized agent context search & optional Gateway neural embedding worker.

use crate::Host;
use ide_agent::AgentStatus;
use ide_core::{IdeError, IdeResult};
use ide_store::agent_context::{
    AgentContextRepo, AgentContextStats, AgentQuotaUsage, ContextSearchFilter, ContextSearchMode, embed_local_text,
};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// One conversation row submitted for per-conversation vector similarity search.
#[derive(Clone, Debug, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ConversationVectorItem {
    pub row_index: u32,
    pub text: String,
}

/// One semantically matched conversation row with calibrated similarity rate (`0.0..=1.0`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ConversationVectorHit {
    pub row_index: u32,
    /// Calibrated similarity score in `0.0..=1.0` (displayed as `0%..100%`).
    pub score: f64,
    /// Raw cosine similarity before calibration.
    pub raw_cosine: f64,
    /// Top overlapping keywords/phrases that contributed to the match.
    pub matched_terms: Vec<String>,
}

/// Result of vector similarity search within a single agent conversation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ConversationVectorResult {
    /// `"neural"` when Model Gateway embeddings were used, `"local"` for local 256-dim vectors.
    pub engine: String,
    pub model: Option<String>,
    pub hits: Vec<ConversationVectorHit>,
}

/// Enriched cross-window search hit returned to the Quick-Switch Agent Context dialog.
#[derive(Clone, Debug, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AgentContextHit {
    pub project_key: String,
    pub project_name: String,
    pub project_root: String,
    /// Open IDE window label holding this project (`None` when the project is currently closed).
    pub window: Option<String>,
    /// Whether this session belongs to the caller's current IDE window.
    pub current_window: bool,
    /// Whether the project is currently open in an IDE window.
    pub window_open: bool,
    pub task_id: String,
    pub provider: String,
    pub title: String,
    pub model: Option<String>,
    pub status: String,
    pub created_ms: f64,
    pub updated_ms: f64,
    pub matched_ms: f64,
    pub matched_role: String,
    pub snippet: String,
    pub highlights: Vec<(u32, u32)>,
    pub score: f64,
    pub vector_score: f64,
    pub via: ContextSearchMode,
}

impl Host {
    /// Unified cross-window DuckDB vectorized agent context store (`agent-context.duckdb`),
    /// opened lazily on first use.
    pub fn agent_context(&self) -> &AgentContextRepo {
        self.agent_context.get_or_init(|| {
            let store = ide_store::open_agent_context(&self.data_dir).unwrap_or_else(|error| {
                tracing::warn!(%error, "cannot open agent context vector store; using an in-memory one");
                ide_store::memory_agent_context()
            });
            let repo = AgentContextRepo::new(store);
            start_neural_worker(self, repo.clone());
            repo
        })
    }
}

fn start_neural_worker(host: &Host, repo: AgentContextRepo) {
    let gateway = Arc::downgrade(&host.gateway);
    host.runtime.spawn(async move {
        let mut backoff = Duration::from_secs(2);
        let mut previous = None;
        loop {
            let Some(service) = gateway.upgrade() else {
                break;
            };
            let settings = service.embedding_settings().ok().flatten();
            if settings != previous {
                backoff = Duration::from_secs(2);
                previous = settings.clone();
            }
            let work_repo = repo.clone();
            let work_settings = settings.clone();
            let batch = tokio::task::spawn_blocking(move || {
                let model = work_settings.as_ref().map(|s| s.index_model());
                work_repo
                    .configure_neural_model(model.as_deref().zip(work_settings.as_ref().map(|s| s.dimensions as usize)))?;
                match model {
                    Some(model) => work_repo.chunks_without_neural_vectors(&model, 32),
                    None => Ok(Vec::new()),
                }
            })
            .await;

            let delay = match (settings, batch) {
                (Some(settings), Ok(Ok(batch))) if !batch.is_empty() => {
                    let texts: Vec<_> = batch.iter().map(|(_, text)| text.clone()).collect();
                    match service.embed(&settings, &texts).await {
                        Ok(vectors) => {
                            let model = settings.index_model();
                            let pairs: Vec<_> =
                                batch.into_iter().zip(vectors).map(|((id, _), vec)| (id, vec)).collect();
                            let repo = repo.clone();
                            let stored =
                                tokio::task::spawn_blocking(move || repo.put_neural_vectors(&model, &pairs)).await;
                            if matches!(stored, Ok(Ok(()))) {
                                backoff = Duration::from_secs(2);
                                Duration::from_millis(50)
                            } else {
                                let d = backoff;
                                backoff = (backoff * 2).min(Duration::from_secs(60));
                                d
                            }
                        }
                        Err(error) => {
                            tracing::debug!(%error, "Agent context neural embeddings unavailable; local DuckDB vectors remain active");
                            let d = backoff;
                            backoff = (backoff * 2).min(Duration::from_secs(60));
                            d
                        }
                    }
                }
                _ => Duration::from_secs(2),
            };
            drop(service);
            tokio::time::sleep(delay).await;
        }
    });
}

fn live_status_str(status: AgentStatus) -> &'static str {
    match status {
        AgentStatus::Starting => "starting",
        AgentStatus::Running => "running",
        AgentStatus::NeedsInput => "needsInput",
        AgentStatus::Ready => "ready",
        AgentStatus::Failed => "failed",
        AgentStatus::Limited => "limited",
        AgentStatus::Archived => "archived",
    }
}

pub(super) async fn search(
    host: &Host,
    window: &str,
    query: String,
    provider: Option<String>,
    project_scope: Option<String>,
    role: Option<String>,
    limit: Option<u32>,
) -> IdeResult<Vec<AgentContextHit>> {
    let current_window = host.owner_window(window).to_owned();
    let repo = host.agent_context().clone();
    let current_project_key = host.project(&current_window).ok().filter(|p| !p.light).map(|p| {
        let canonical = dunce::canonicalize(&p.root).unwrap_or_else(|_| p.root.clone());
        ide_store::project_key(&canonical)
    });

    let project_key = match project_scope.as_deref().map(str::trim) {
        None | Some("") | Some("all") => None,
        Some("current") => match current_project_key.clone() {
            Some(pk) => Some(pk),
            None => return Ok(Vec::new()),
        },
        Some(other) => {
            if other.contains('/') || other.contains('\\') {
                let p = Path::new(other);
                let canonical = dunce::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
                Some(ide_store::project_key(&canonical))
            } else {
                Some(other.to_owned())
            }
        }
    };

    let filter = ContextSearchFilter {
        project_key,
        provider: provider.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()),
        role: role.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()),
    };

    // Optional neural query embedding (best-effort with tight timeout; never blocks local DuckDB vectors).
    let trimmed_query = query.trim().to_owned();
    let neural_vec = if !trimmed_query.is_empty() {
        if let Some(settings) = host.gateway.embedding_settings().ok().flatten() {
            tokio::time::timeout(
                Duration::from_millis(1200),
                host.gateway.embed(&settings, std::slice::from_ref(&trimmed_query)),
            )
            .await
            .ok()
            .and_then(Result::ok)
            .and_then(|mut vecs| vecs.pop())
        } else {
            None
        }
    } else {
        None
    };

    let dispatcher = host.agent_dispatcher.clone();
    let limit = limit.unwrap_or(30).clamp(1, 100) as usize;

    host.blocking(move || {
        let raw_hits = repo
            .search(&trimmed_query, neural_vec.as_deref(), &filter, limit)
            .map_err(|e| IdeError::internal(format!("agent context search failed: {e}")))?;

        let open_windows = dispatcher.list_windows(Some(&current_window));
        let mut window_by_key: HashMap<String, (String, bool)> = HashMap::new();
        for w in &open_windows {
            if w.light {
                continue;
            }
            let canonical = dunce::canonicalize(&w.project_root.0).unwrap_or_else(|_| w.project_root.0.clone());
            let pk = ide_store::project_key(&canonical);
            window_by_key.insert(pk, (w.window.clone(), w.current));
        }

        let live_tasks = dispatcher
            .list_tasks(None, Some(&current_window), true, None, None, true)
            .unwrap_or_default();
        let mut live_by_key: HashMap<(String, String), (String, AgentStatus, Option<String>, f64)> = HashMap::new();
        for dt in live_tasks {
            let canonical = dunce::canonicalize(&dt.project_root.0).unwrap_or_else(|_| dt.project_root.0.clone());
            let pk = ide_store::project_key(&canonical);
            live_by_key.insert(
                (pk, dt.task.id.clone()),
                (dt.task.title, dt.task.status, dt.task.model, dt.task.updated_ms),
            );
        }

        let mut out = Vec::with_capacity(raw_hits.len());
        for hit in raw_hits {
            let live = live_by_key.get(&(hit.project_key.clone(), hit.task_id.clone()));
            if let Some((_, AgentStatus::Archived, _, _)) = live {
                continue;
            }
            let (win_label, is_current) = match window_by_key.get(&hit.project_key) {
                Some((label, current)) => (Some(label.clone()), *current),
                None => (None, current_project_key.as_deref() == Some(hit.project_key.as_str())),
            };
            let (title, status, model, updated_ms) = match live {
                Some((t, st, m, upd)) => (t.clone(), live_status_str(*st).to_owned(), m.clone(), (*upd).max(hit.updated_ms)),
                None => (hit.title, hit.status, hit.model, hit.updated_ms),
            };
            out.push(AgentContextHit {
                project_key: hit.project_key,
                project_name: hit.project_name,
                project_root: hit.project_root,
                window_open: win_label.is_some(),
                window: win_label,
                current_window: is_current,
                task_id: hit.task_id,
                provider: hit.provider,
                title,
                model,
                status,
                created_ms: hit.created_ms,
                updated_ms,
                matched_ms: hit.matched_ms,
                matched_role: hit.matched_role,
                snippet: hit.snippet,
                highlights: hit.highlights,
                score: hit.score,
                vector_score: hit.vector_score,
                via: hit.via,
            });
        }
        Ok(out)
    })
    .await
}

pub(super) async fn stats(host: &Host) -> IdeResult<AgentContextStats> {
    let repo = host.agent_context().clone();
    host.blocking(move || repo.stats().map_err(|e| IdeError::internal(format!("agent context stats failed: {e}"))))
        .await
}

pub(super) async fn set_quota(
    host: &Host,
    provider: String,
    max_bytes: f64,
    max_chunks: u32,
) -> IdeResult<AgentQuotaUsage> {
    if !max_bytes.is_finite() || max_bytes <= 0.0 {
        return Err(IdeError::invalid("maxBytes must be a positive number"));
    }
    let repo = host.agent_context().clone();
    let max_bytes = max_bytes.round() as i64;
    let max_chunks = max_chunks as i32;
    host.blocking(move || {
        repo.set_provider_quota(&provider, max_bytes, max_chunks)
            .map_err(|e| IdeError::internal(format!("setting agent context quota failed: {e}")))
    })
    .await
}

const MAX_VECTOR_ITEMS: usize = 200;
const MAX_NEURAL_ITEMS: usize = 64;
const MAX_NEURAL_ITEM_CHARS: usize = 1_500;
const LOCAL_WINDOW_CHARS: usize = 240;
const LOCAL_WINDOW_STRIDE: usize = 120;

/// Matches a query semantically against the active conversation's rows using Model Gateway
/// neural embeddings when configured, automatically falling back to local 256-dim CJK + English
/// hashed vector similarity so vector search always works offline with zero setup.
pub(super) async fn match_conversation(
    host: &Host,
    query: String,
    items: Vec<ConversationVectorItem>,
) -> IdeResult<ConversationVectorResult> {
    let trimmed = query.trim().to_owned();
    if trimmed.is_empty() || items.is_empty() {
        return Ok(ConversationVectorResult { engine: "local".to_owned(), model: None, hits: Vec::new() });
    }
    let items: Vec<ConversationVectorItem> = items
        .into_iter()
        .filter(|it| !it.text.trim().is_empty())
        .take(MAX_VECTOR_ITEMS)
        .collect();
    if items.is_empty() {
        return Ok(ConversationVectorResult { engine: "local".to_owned(), model: None, hits: Vec::new() });
    }

    // Try Model Gateway neural embeddings when configured and item count is within fast-batch cap.
    if items.len() <= MAX_NEURAL_ITEMS
        && let Some(settings) = host.gateway.embedding_settings().ok().flatten()
    {
        let mut texts = Vec::with_capacity(items.len() + 1);
        texts.push(truncate_chars(&trimmed, MAX_NEURAL_ITEM_CHARS));
        for item in &items {
            texts.push(truncate_chars(&item.text, MAX_NEURAL_ITEM_CHARS));
        }
        if let Ok(Ok(vectors)) =
            tokio::time::timeout(Duration::from_millis(2500), host.gateway.embed(&settings, &texts)).await
            && vectors.len() == texts.len()
        {
            let query_vec = &vectors[0];
            let hits = score_neural_conversation(&trimmed, &items, query_vec, &vectors[1..]);
            return Ok(ConversationVectorResult {
                engine: "neural".to_owned(),
                model: Some(settings.index_model()),
                hits,
            });
        }
    }

    host.blocking(move || {
        let hits = score_local_conversation(&trimmed, &items);
        Ok(ConversationVectorResult { engine: "local".to_owned(), model: None, hits })
    })
    .await
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    text.chars().take(max_chars).collect()
}

fn cosine_similarity(a: &[f32], b: &[f32]) -> f64 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0f64;
    let mut na = 0.0f64;
    let mut nb = 0.0f64;
    for (&x, &y) in a.iter().zip(b.iter()) {
        let xf = x as f64;
        let yf = y as f64;
        dot += xf * yf;
        na += xf * xf;
        nb += yf * yf;
    }
    let denom = na.sqrt() * nb.sqrt();
    if denom <= 1e-12 { 0.0 } else { (dot / denom).clamp(-1.0, 1.0) }
}

fn score_neural_conversation(
    query: &str,
    items: &[ConversationVectorItem],
    query_vec: &[f32],
    item_vecs: &[Vec<f32>],
) -> Vec<ConversationVectorHit> {
    let q_terms = extract_terms(query);
    let mut hits = Vec::new();
    for (item, vec) in items.iter().zip(item_vecs.iter()) {
        let raw = cosine_similarity(query_vec, vec);
        let (overlap_ratio, matched_terms) = term_overlap(&q_terms, &item.text);
        // Neural cosine for relevant pairs typically sits in 0.30..0.90; calibrate smoothly to 0..1.
        let calibrated = if raw <= 0.22 {
            0.0
        } else {
            ((raw - 0.22) / 0.68).clamp(0.0, 1.0)
        };
        let blended = (calibrated * 0.88 + overlap_ratio * 0.12).clamp(0.0, 0.99);
        let final_score = if item.text.to_lowercase().contains(&query.to_lowercase()) {
            blended.max(0.86)
        } else {
            blended
        };
        if final_score >= 0.30 {
            hits.push(ConversationVectorHit {
                row_index: item.row_index,
                score: (final_score * 1000.0).round() / 1000.0,
                raw_cosine: (raw * 1000.0).round() / 1000.0,
                matched_terms,
            });
        }
    }
    hits.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.row_index.cmp(&b.row_index)));
    hits
}

pub(crate) fn score_local_conversation(query: &str, items: &[ConversationVectorItem]) -> Vec<ConversationVectorHit> {
    let (q_vec, q_norm) = embed_local_text(query);
    if q_norm <= f32::EPSILON {
        return Vec::new();
    }
    let q_lower = query.to_lowercase();
    let q_terms = extract_terms(query);
    let mut hits = Vec::new();

    for item in items {
        let best_cos = best_local_window_cosine(&q_vec, &item.text);
        let (overlap_ratio, matched_terms) = term_overlap(&q_terms, &item.text);
        let exact_sub = item.text.to_lowercase().contains(&q_lower);

        // Combine sliding-window 256-dim vector cosine with term coverage for stable match rates.
        let mut score = if best_cos <= 0.08 && overlap_ratio <= 0.0 {
            0.0
        } else {
            (best_cos.max(0.0) * 0.72 + overlap_ratio * 0.28).clamp(0.0, 0.99)
        };
        if exact_sub {
            score = score.max(0.82).min(0.99);
        } else if best_cos >= 0.26 {
            // Boost clear semantic vector alignment onto an intuitive 45%..95% scale.
            let boosted = (0.35 + best_cos * 0.65).clamp(0.0, 0.96);
            score = score.max(boosted * 0.85 + overlap_ratio * 0.15);
        }

        if score >= 0.28 {
            hits.push(ConversationVectorHit {
                row_index: item.row_index,
                score: (score * 1000.0).round() / 1000.0,
                raw_cosine: (best_cos.max(0.0) * 1000.0).round() / 1000.0,
                matched_terms,
            });
        }
    }

    hits.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.row_index.cmp(&b.row_index)));
    hits
}

fn best_local_window_cosine(query_vec: &[f32], text: &str) -> f64 {
    let (full_vec, full_norm) = embed_local_text(text);
    let mut best = if full_norm > f32::EPSILON { cosine_similarity(query_vec, &full_vec) } else { 0.0 };
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= LOCAL_WINDOW_CHARS {
        return best;
    }
    let mut start = 0usize;
    let mut windows = 0usize;
    while start < chars.len() && windows < 24 {
        let end = (start + LOCAL_WINDOW_CHARS).min(chars.len());
        let slice: String = chars[start..end].iter().collect();
        let (w_vec, w_norm) = embed_local_text(&slice);
        if w_norm > f32::EPSILON {
            let cos = cosine_similarity(query_vec, &w_vec);
            if cos > best {
                best = cos;
            }
        }
        if end == chars.len() {
            break;
        }
        start += LOCAL_WINDOW_STRIDE;
        windows += 1;
    }
    best
}

fn is_cjk_char(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30FF}' | '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}' | '\u{AC00}'..='\u{D7AF}')
}

fn extract_terms(query: &str) -> Vec<String> {
    let mut terms = Vec::new();
    let mut seen = HashSet::new();
    let mut word = String::new();
    let mut cjk = Vec::new();

    let mut push_term = |t: String| {
        if !t.is_empty() && seen.insert(t.clone()) {
            terms.push(t);
        }
    };

    for ch in query.chars() {
        if is_cjk_char(ch) {
            if !word.is_empty() {
                push_term(std::mem::take(&mut word).to_lowercase());
            }
            cjk.push(ch);
        } else if ch.is_alphanumeric() || ch == '_' || ch == '-' {
            if !cjk.is_empty() {
                flush_cjk_terms(&mut cjk, &mut push_term);
            }
            word.push(ch);
        } else {
            if !word.is_empty() {
                push_term(std::mem::take(&mut word).to_lowercase());
            }
            if !cjk.is_empty() {
                flush_cjk_terms(&mut cjk, &mut push_term);
            }
        }
    }
    if !word.is_empty() {
        push_term(word.to_lowercase());
    }
    if !cjk.is_empty() {
        flush_cjk_terms(&mut cjk, &mut push_term);
    }
    terms
}

fn flush_cjk_terms(run: &mut Vec<char>, push: &mut impl FnMut(String)) {
    if run.len() == 1 {
        push(run[0].to_string());
    } else {
        for pair in run.windows(2) {
            let mut s = String::with_capacity(8);
            s.push(pair[0]);
            s.push(pair[1]);
            push(s);
        }
    }
    run.clear();
}

fn term_overlap(q_terms: &[String], text: &str) -> (f64, Vec<String>) {
    if q_terms.is_empty() {
        return (0.0, Vec::new());
    }
    let lower = text.to_lowercase();
    let mut matched = Vec::new();
    for term in q_terms {
        if lower.contains(term.as_str()) {
            matched.push(term.clone());
        }
    }
    let ratio = (matched.len() as f64) / (q_terms.len() as f64);
    matched.truncate(4);
    (ratio, matched)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_vector_search_ranks_semantic_cjk_and_english_rows() {
        let items = vec![
            ConversationVectorItem {
                row_index: 0,
                text: "请帮我修复插件兼容性和多项目工作目录隔离的问题".to_owned(),
            },
            ConversationVectorItem {
                row_index: 2,
                text: "We updated ThoughtReverie execution trace to display source window, project path, and agent context provenance.".to_owned(),
            },
            ConversationVectorItem {
                row_index: 5,
                text: "Unrelated CSS border color tweak in settings panel.".to_owned(),
            },
        ];

        let cjk_hits = score_local_conversation("多项目目录隔离 插件兼容", &items);
        assert!(!cjk_hits.is_empty());
        assert_eq!(cjk_hits[0].row_index, 0);
        assert!(cjk_hits[0].score > 0.45);
        assert!(!cjk_hits[0].matched_terms.is_empty());

        let en_hits = score_local_conversation("reverie provenance window project", &items);
        assert!(!en_hits.is_empty());
        assert_eq!(en_hits[0].row_index, 2);
        assert!(en_hits[0].score > 0.40);
    }

    #[test]
    fn sliding_window_prevents_long_reply_dilution() {
        let long_padding = "General build logs and unrelated notes about formatting rules. ".repeat(40);
        let items = vec![
            ConversationVectorItem {
                row_index: 1,
                text: format!("{long_padding}\nFixed WebKit CSS.highlights repaint bug in FindBar when stepping across folded blocks.\n{long_padding}"),
            },
            ConversationVectorItem {
                row_index: 3,
                text: "Changed font family for terminal window.".to_owned(),
            },
        ];
        let hits = score_local_conversation("WebKit CSS highlights FindBar folded", &items);
        assert!(!hits.is_empty());
        assert_eq!(hits[0].row_index, 1);
        assert!(hits[0].score > 0.50);
    }
}
