//! Background Wiki embeddings: bounded batches, exponential retry, no text without consent.
use crate::Host;
use ide_core::IdeResult;
use ide_store::wiki::{SearchHit, WikiRepo};
use std::{sync::Arc, time::Duration};

pub(super) fn start(host: &Host, repo: WikiRepo) {
    let gateway = Arc::downgrade(&host.gateway);
    host.runtime.spawn(async move {
        let mut backoff = Duration::from_secs(1);
        let mut previous = None;
        loop {
            let Some(service) = gateway.upgrade() else {
                break;
            };
            let settings = service.embedding_settings().ok().flatten();
            if settings != previous {
                backoff = Duration::from_secs(1);
                previous = settings.clone();
            }
            let work_repo = repo.clone();
            let work_settings = settings.clone();
            let batch = tokio::task::spawn_blocking(move || {
                let model = work_settings.as_ref().map(|s| s.index_model());
                work_repo
                    .configure_embedding(model.as_deref().zip(work_settings.as_ref().map(|s| s.dimensions as usize)))?;
                match model {
                    Some(model) => work_repo.chunks_without_vectors(&model, 64),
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
                            let vectors: Vec<_> =
                                batch.into_iter().zip(vectors).map(|((id, _), vector)| (id, vector)).collect();
                            let repo = repo.clone();
                            let stored = tokio::task::spawn_blocking(move || repo.put_vectors(&model, &vectors)).await;
                            if matches!(stored, Ok(Ok(()))) {
                                backoff = Duration::from_secs(1);
                                Duration::from_millis(10)
                            } else {
                                let delay = backoff;
                                backoff = (backoff * 2).min(Duration::from_secs(60));
                                delay
                            }
                        }
                        Err(error) => {
                            tracing::warn!(%error, "Wiki embeddings unavailable; lexical search remains active");
                            let delay = backoff;
                            backoff = (backoff * 2).min(Duration::from_secs(60));
                            delay
                        }
                    }
                }
                _ => Duration::from_millis(250),
            };
            drop(service);
            tokio::time::sleep(delay).await;
        }
    });
}

/// Called from the host's blocking adapters, just like the DuckDB search itself.
/// A failed/slow provider never prevents lexical and fuzzy results.
pub(super) fn search(host: &Host, space: &str, query: &str, limit: usize) -> IdeResult<Vec<SearchHit>> {
    let repo = host.wiki();
    let settings = host.gateway.embedding_settings().ok().flatten();
    let model = settings.as_ref().map(|s| s.index_model());
    repo.configure_embedding(model.as_deref().zip(settings.as_ref().map(|s| s.dimensions as usize)))?;
    let vector = settings.as_ref().and_then(|settings| {
        // During rebuild no partial vector population is used.
        if !repo.chunks_without_vectors(&settings.index_model(), 1).ok()?.is_empty() {
            return None;
        }
        host.runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(2), host.gateway.embed(settings, &[query.to_owned()]))
                .await
                .ok()?
                .ok()?
                .into_iter()
                .next()
        })
    });
    // Recheck the generation after encoding (including when consent was revoked).
    let current = host.gateway.embedding_settings().ok().flatten();
    let vector = if current == settings { vector } else { None };
    Ok(repo.search(space, query, vector.as_deref(), limit)?)
}
