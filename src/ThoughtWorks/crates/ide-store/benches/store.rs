//! Plan 4 store measurements, using real disk repositories and generated fixtures.
//!
//! Run `cargo bench -p ide-store --bench store` with the packaged extensions under
//! THOUGHTWORKS_DUCKDB_EXT_DIR/{v2.0.1}/{platform}/. No downloads are performed.
//! `pnpm perf:rust -- --package ide-store` runs this executable and enforces budgets.
//! THOUGHTWORKS_PERF_OUT overrides the JSON destination; otherwise it is written to
//! CARGO_TARGET_DIR/perf/store-metrics.json (or beside the executable's release dir).
//! Setup, input construction, warmup and result assertions are outside timed spans.
//! Search uses individual request p95, never a percentile of batched averages.
//! Every mode sees 10,000 pages and 100,000 real Markdown chunks. Vector modes add
//! 1,024d vectors. Search reports the slowest mode's p95; no network model is used.
//! FTS rebuild includes snapshot copying, token indexing and publication. Saves use
//! the production transaction/revision/link/chunk path with background rebuild off.

use duckdb::params;
use ide_store::usage::{UsageFilter, UsageRepo};
use ide_store::wiki::{WikiPageInput, WikiRepo, chunk_page, cjk_tokens};
use ide_store::{Store, StoreResult, open_app, open_wiki};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    hint::black_box,
    path::PathBuf,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

type Result<T, E = Box<dyn std::error::Error>> = std::result::Result<T, E>;
const PAGES: usize = 10_000;
const CHUNKS: usize = 100_000;
const EDGES: usize = 50_000;
const DIM: usize = 1024;
const SAMPLES: usize = 120;
const WARMUP: usize = 12;
const SPACE: &str = "benchmark";
const MODEL: &str = "deterministic-fixture-1024";
const EPOCH_MS: i64 = 1_795_000_000_000;
const OFFSETS: [usize; 5] = [1, 17, 101, 997, 2503];
const TOPICS: [(&str, &str, &str); 12] = [
    (
        "Payment authorization",
        "payments",
        "Payment authorization checks the card issuer response before reserving funds. Idempotency keys prevent duplicate charges when a client retries after a timeout.",
    ),
    (
        "Inventory reservation",
        "inventory",
        "Inventory reservation allocates stock to a pending order. A reservation expires when checkout is abandoned and releases the quantity back to the warehouse.",
    ),
    (
        "Database replication",
        "databases",
        "Database replication ships committed changes to read replicas. Operators monitor replication lag and route read after write requests to the primary.",
    ),
    (
        "Deployment rollback",
        "delivery",
        "Deployment rollback restores the last compatible release. Schema migrations remain compatible with both application versions while a rolling deployment is active.",
    ),
    (
        "Authentication sessions",
        "security",
        "Authentication sessions bind a signed credential to an account. Refresh token rotation detects reuse and revokes the affected session without exposing secrets in logs.",
    ),
    (
        "Search relevance",
        "search",
        "Search relevance combines lexical terms with semantic similarity. Evaluation queries cover short titles, misspellings and multilingual documents with explicit source citations.",
    ),
    (
        "Message delivery",
        "messaging",
        "Message delivery uses acknowledgements and a durable outbox. Consumers deduplicate event identifiers and preserve ordering within each business aggregate.",
    ),
    (
        "Cache invalidation",
        "caching",
        "Cache invalidation follows the committed data version. Readers may use a bounded stale value while one worker refreshes the entry and other requests share the result.",
    ),
    (
        "Incident response",
        "operations",
        "Incident response begins with user impact and a timeline. The on call engineer records evidence, applies a reversible mitigation and verifies recovery with service metrics.",
    ),
    (
        "Access control",
        "permissions",
        "Access control evaluates the principal, resource and requested operation. Project roles inherit organization policy and explicit denials take precedence over broad grants.",
    ),
    (
        "知识检索",
        "knowledge",
        "知识检索结合全文匹配与语义向量。每条结论保留资料来源，页面更新后重新生成分块，通过双向链接发现相关概念。检索结果包含标题、原文片段和行号。",
    ),
    (
        "事务一致性",
        "transactions",
        "事务一致性要求配置修改与修订记录同时提交。写入失败时保持原有状态，后台索引可由权威页面重建。并发读取使用一致快照，避免展示部分更新的数据。",
    ),
];
const SECTIONS: [&str; 10] = [
    "Overview",
    "Request lifecycle",
    "Data model",
    "Failure recovery",
    "Related systems",
    "Operational limits",
    "Observability",
    "Tradeoffs",
    "Worked example",
    "References",
];
const QUERIES: [&str; 12] = [
    "Payment authorization",
    "Inventory reservation",
    "Database replication",
    "Deployment rollback",
    "Authentication sessions",
    "Search relevance",
    "Message delivery",
    "Cache invalidation",
    "Incident response",
    "Access contro",
    "知识检索",
    "事务一致性",
];

fn page_id(page: usize) -> String {
    format!("page-{page:05}")
}
fn title(page: usize) -> String {
    format!("{} guide {page:05}", TOPICS[page % TOPICS.len()].0)
}
fn tags(page: usize) -> Vec<String> {
    vec![TOPICS[page % TOPICS.len()].1.into(), format!("team-{}", page % 20)]
}

fn body(page: usize) -> String {
    let (_, _, explanation) = TOPICS[page % TOPICS.len()];
    let mut body = String::new();
    for (section, heading) in SECTIONS.iter().enumerate() {
        body.push_str(&format!("## {heading}\n{explanation}\n"));
        body.push_str(&format!("Service {} owns this workflow in region {}. Example request req-{page:05}-{section} carries revision {} and records the outcome in the audit trail.\n", page % 97, page % 7, page % 31 + 1));
        body.push_str("The client receives a stable operation identifier. If the response is interrupted, consult the recorded outcome before repeating a write. Review the deployment checklist and compare the observed state with the documented invariant.\n");
        if section < OFFSETS.len() {
            body.push_str(&format!("Related design: [[{}]].\n", title((page + OFFSETS[section]) % PAGES)));
        }
    }
    body
}

fn seed_wiki(repo: &WikiRepo) -> StoreResult<()> {
    repo.store().transaction(|c| {
        c.execute("INSERT INTO wiki_space(id,scope,project_key,title) VALUES (?,'global','','Performance fixture')", [SPACE])?;
        {
            let mut pages = c.appender("wiki_page")?;
            let mut page_tags = c.appender("wiki_tag")?;
            let mut aliases = c.appender("wiki_alias")?;
            for page in 0..PAGES {
                let id = page_id(page);
                let title = title(page);
                let tags = tags(page);
                let fm = json!({"tags": tags, "aliases": [format!("{} handbook {page:05}", TOPICS[page % TOPICS.len()].0)], "sources": []}).to_string();
                pages.append_row(params![id, SPACE, format!("guide-{page:05}"), title, "concept", fm, body(page), TOPICS[page % TOPICS.len()].2, 1i32,
                    "2026-11-01 00:00:00+00", "2026-11-01 00:00:00+00", "benchmark"])?;
                for tag in &tags { page_tags.append_row(params![id, tag])?; }
                aliases.append_row(params![SPACE, format!("{} handbook {page:05}", TOPICS[page % TOPICS.len()].0), id])?;
            }
            pages.flush()?;
            page_tags.flush()?;
            aliases.flush()?;
        }
        // Five distinct directed links per page, spread across short and long hops.
        c.execute_batch("INSERT INTO wiki_link
            SELECT 'page-' || lpad(p.i::VARCHAR,5,'0'), 'page-' || lpad(((p.i+o.delta)%10000)::VARCHAR,5,'0'),
              target.title, '', 'wikilink', o.line
            FROM range(10000) p(i) CROSS JOIN (VALUES (1,5),(17,10),(101,15),(997,20),(2503,25)) o(delta,line)
            JOIN wiki_page target ON target.id='page-' || lpad(((p.i+o.delta)%10000)::VARCHAR,5,'0')")?;
        Ok(())
    })?;
    repo.search_index().store().transaction(|c| {
        let mut pages = c.appender("wiki_page")?;
        let mut aliases = c.appender("wiki_alias")?;
        let mut chunks = c.appender("wiki_chunk")?;
        for page in 0..PAGES {
            let id = page_id(page);
            let title = title(page);
            pages.append_row(params![id, SPACE, title, "concept", 1i32, "2026-11-01 00:00:00+00", 5i64])?;
            aliases.append_row(params![SPACE, format!("{} handbook {page:05}", TOPICS[page % TOPICS.len()].0), id])?;
            let split = chunk_page(&title, &tags(page), &body(page));
            assert_eq!(split.len(), 10, "fixture must remain exactly ten real chunks per page");
            for (ord, chunk) in split.iter().enumerate() {
                let tokens = cjk_tokens(&format!("{}\n{}", chunk.heading, chunk.text));
                // Negative seed ids leave the production sequence free for timed saves.
                let chunk_id = -((page * 10 + ord + 1) as i64);
                chunks.append_row(params![
                    chunk_id,
                    id,
                    SPACE,
                    ord as i32,
                    chunk.heading,
                    chunk.text,
                    tokens,
                    chunk.start_line,
                    chunk.end_line,
                    1i32
                ])?;
            }
        }
        pages.flush()?;
        aliases.flush()?;
        chunks.flush()?;
        Ok(())
    })?;
    repo.search_index().store().with(|c| {
        c.execute_batch("INSERT INTO wiki_index_state VALUES ('generation','1'),('fts','stale'); CHECKPOINT")?;
        Ok(())
    })?;
    repo.store().with(|c| {
        c.execute_batch("CHECKPOINT")?;
        Ok(())
    })
}

fn seed_vectors(repo: &WikiRepo) -> StoreResult<()> {
    repo.configure_embedding(Some((MODEL, DIM)))?;
    // Generate bounded batches in SQL: deterministic, nonzero dense vectors with
    // topic-correlated components and chunk-specific variation; no fixture binary.
    repo.search_index().store().transaction(|c| {
        for batch in 0..100i64 {
            c.execute(
                "INSERT INTO wiki_chunk_vec
                SELECT id, ?, 1024, vec, sqrt(list_inner_product(vec, vec)) FROM (
                    SELECT id, list_transform(range(1024), lambda d:
                        (sin((((abs(id)-1)//10)%12+1)*(d+1)*0.013) + cos((abs(id)%997+1)*(d+1)*0.007))::FLOAT) AS vec
                    FROM wiki_chunk WHERE id BETWEEN ? AND ?)",
                params![MODEL, -(batch + 1) * 1000, -batch * 1000 - 1],
            )?;
        }
        Ok(())
    })?;
    repo.search_index().store().with(|c| {
        c.execute_batch("CHECKPOINT")?;
        Ok(())
    })
}

fn seed_usage(store: &Store) -> StoreResult<()> {
    store.transaction(|c| {
        c.execute(
            "INSERT INTO gateway_usage
            SELECT 'attempt-' || i, 'request-' || (i//2), ? + i*1000,
                'agent-' || (i%20), 'provider-' || (i%4), i%10<>0, i%2=1,
                (200+i%1800)::UBIGINT, (50+i%450)::UBIGINT, (i%128)::UBIGINT, (i%64)::UBIGINT,
                CASE WHEN i%17=0 THEN NULL ELSE (i%100+1)*0.00001 END,
                json_object('id','attempt-' || i,'requestId','request-' || (i//2),
                    'model','model-' || (i%8),'kind',CASE WHEN i%7=0 THEN 'embedding' ELSE 'chat' END,
                    'inputTokens',200+i%1800,'outputTokens',50+i%450,'durationMs',30+i%970),
                CASE WHEN i%7=0 THEN 'embedding' ELSE 'chat' END
            FROM range(100000) rows(i)",
            [EPOCH_MS],
        )?;
        Ok(())
    })?;
    store.with(|c| {
        c.execute_batch("CHECKPOINT")?;
        Ok(())
    })
}

fn count(store: &Store, table: &str) -> StoreResult<usize> {
    store.read(|c| Ok(c.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get::<_, i64>(0))? as usize))
}

fn stats(samples: &[f64]) -> Value {
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    json!({"samples": samples.len(), "p95_us": sorted[(samples.len()*95).div_ceil(100)-1],
        "mean_us": samples.iter().sum::<f64>() / samples.len() as f64,
        "min_us": sorted[0], "max_us": sorted[sorted.len()-1], "samples_us": samples})
}

fn measure<T>(
    samples: usize,
    warmup: usize,
    mut operation: impl FnMut(usize) -> Result<(f64, T)>,
    mut validate: impl FnMut(T),
) -> Result<Value> {
    let mut elapsed = Vec::with_capacity(samples);
    for i in 0..warmup + samples {
        let (micros, value) = operation(i)?;
        validate(value);
        if i >= warmup {
            elapsed.push(micros);
        }
    }
    Ok(stats(&elapsed))
}

fn search(repo: &WikiRepo, vector: bool) -> Result<Value> {
    let vectors: Vec<Vec<f32>> = (0..QUERIES.len())
        .map(|query| {
            (0..DIM)
                .map(|d| {
                    (((query + 1) as f64 * (d + 1) as f64 * 0.013).sin()
                        + ((query + 1) as f64 * (d + 1) as f64 * 0.007).cos()) as f32
                })
                .collect()
        })
        .collect();
    measure(
        SAMPLES,
        WARMUP,
        |i| {
            let q = i % QUERIES.len();
            let input = vector.then_some(vectors[q].as_slice());
            let start = Instant::now();
            let hits = repo.search(SPACE, black_box(QUERIES[q]), black_box(input), 20)?;
            Ok((start.elapsed().as_secs_f64() * 1e6, hits))
        },
        |hits| {
            assert!(!hits.is_empty(), "search fixture returned no results");
            assert!(hits.iter().all(|hit| !hit.snippet.is_empty() && hit.end_line >= hit.start_line));
            if vector {
                assert!(hits.iter().any(|hit| hit.via.vector), "semantic route silently fell back");
            }
        },
    )
}

// Mirror the production vector SELECT only for EXPLAIN; measured requests always
// call WikiRepo::search. A built HNSW index alone does not prove optimizer use.
fn hnsw_plan(repo: &WikiRepo) -> StoreResult<String> {
    let vector = (0..DIM)
        .map(|d| (((d + 1) as f64 * 0.013).sin() + ((d + 1) as f64 * 0.007).cos()) as f32)
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join(",");
    repo.search_index().store().with(|c| {
        let table: String = c.query_row(
            "SELECT table_name FROM duckdb_tables() WHERE temporary AND starts_with(table_name,'wiki_hnsw_')",
            [],
            |r| r.get(0),
        )?;
        let table = table.replace('"', "\"\"");
        let mut statement = c.prepare(&format!(
            "EXPLAIN SELECT chunk_id FROM \"{table}\"
             ORDER BY array_cosine_distance(vec, ?::FLOAT[{DIM}]) LIMIT 50"
        ))?;
        let rows = statement.query_map([format!("[{vector}]")], |r| r.get::<_, String>(1))?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?.join("\n"))
    })
}

fn output_path() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("THOUGHTWORKS_PERF_OUT") {
        return Ok(path.into());
    }
    let target = if let Some(path) = std::env::var_os("CARGO_TARGET_DIR") {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").join(path)
    } else {
        let exe = std::env::current_exe()?;
        exe.ancestors()
            .find(|p| p.file_name().is_some_and(|name| name == "release" || name == "debug"))
            .and_then(|p| p.parent())
            .ok_or("cannot locate Cargo target directory")?
            .to_path_buf()
    };
    Ok(target.join("perf/store-metrics.json"))
}

fn main() -> Result<()> {
    let started_at_ms = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
    let fixture = tempfile::tempdir()?;
    let wiki = open_wiki(fixture.path())?;
    let repo = WikiRepo::new_without_background(wiki, fixture.path());
    assert!(
        repo.store().is_persistent() && repo.search_index().store().is_persistent(),
        "disk fixture silently fell back to memory"
    );
    if !repo.search_index().store().extensions().fts {
        return Err("FTS extension is required: set THOUGHTWORKS_DUCKDB_EXT_DIR to the packaged extension root".into());
    }
    seed_wiki(&repo)?;
    assert_eq!(count(repo.store(), "wiki_page")?, PAGES);
    assert_eq!(count(repo.store(), "wiki_link")?, EDGES);
    assert_eq!(count(repo.search_index().store(), "wiki_chunk")?, CHUNKS);
    let mut details = BTreeMap::<String, Value>::new();
    let mut metrics = BTreeMap::<String, f64>::new();

    // Every sample explicitly invalidates freshness outside the timed region.
    // Three complete builds, including the first cold build, must fit the budget.
    let rebuild = measure(
        3,
        0,
        |_| {
            repo.search_index().store().with(|c| {
                c.execute("INSERT OR REPLACE INTO wiki_index_state VALUES ('fts','stale')", [])?;
                Ok(())
            })?;
            let start = Instant::now();
            let rebuilt = repo.refresh_index()?;
            Ok((start.elapsed().as_secs_f64() * 1e6, rebuilt))
        },
        |rebuilt| assert!(rebuilt, "FTS rebuild was skipped"),
    )?;
    metrics.insert("wiki/fts_rebuild_100k".into(), rebuild["max_us"].as_f64().unwrap());
    details.insert("wiki/fts_rebuild_100k".into(), rebuild);

    let lexical = search(&repo, false)?;
    let mut search_p95 = lexical["p95_us"].as_f64().unwrap();
    details.insert("wiki/search/bm25_fuzzy".into(), lexical);
    seed_vectors(&repo)?;
    assert_eq!(count(repo.search_index().store(), "wiki_chunk_vec")?, CHUNKS);
    let cosine = search(&repo, true)?;
    search_p95 = search_p95.max(cosine["p95_us"].as_f64().unwrap());
    details.insert("wiki/search/core_cosine".into(), cosine);
    let vss = repo.search_index().store().extensions().vss;
    let mut hnsw_status = "unavailable: packaged vss extension missing";
    let mut vector_plan = None;
    if vss {
        let build_started = Instant::now();
        repo.search_index().rebuild_hnsw()?;
        details.insert(
            "wiki/hnsw_build_100k_1024".into(),
            json!({"elapsed_us": build_started.elapsed().as_secs_f64() * 1e6}),
        );
        let ready = repo.search_index().store().with(|c| {
            Ok(c.query_row(
                "SELECT EXISTS(SELECT 1 FROM wiki_index_state WHERE key='hnsw' AND value='ready')",
                [],
                |r| r.get::<_, bool>(0),
            )?)
        })?;
        assert!(ready, "vss is loaded but the HNSW path was not built");
        let plan = hnsw_plan(&repo)?;
        let uses_hnsw = plan.contains("HNSW_INDEX_SCAN") || plan.contains("Hnsw Index Scan");
        hnsw_status = if uses_hnsw { "measured: HNSW_INDEX_SCAN" } else { "index built; optimizer chose exact scan" };
        let hnsw = search(&repo, true)?;
        search_p95 = search_p95.max(hnsw["p95_us"].as_f64().unwrap());
        details.insert(if uses_hnsw { "wiki/search/hnsw" } else { "wiki/search/vss_exact_scan" }.into(), hnsw);
        vector_plan = Some(plan);
    }
    metrics.insert("wiki/search".into(), search_p95);

    let global = measure(
        SAMPLES,
        WARMUP,
        |_| {
            let start = Instant::now();
            let graph = repo.graph().global(SPACE, false, PAGES, None)?;
            Ok((start.elapsed().as_secs_f64() * 1e6, graph))
        },
        |graph| {
            assert_eq!(graph.nodes.len(), PAGES);
            assert_eq!(graph.edges.len(), EDGES);
            assert_eq!(graph.omitted, 0);
        },
    )?;
    metrics.insert("wiki/graph_global_10k_50k".into(), global["p95_us"].as_f64().unwrap());
    details.insert("wiki/graph_global_10k_50k".into(), global);
    let local = measure(
        SAMPLES,
        WARMUP,
        |i| {
            let root = page_id((i * 7919) % PAGES);
            let start = Instant::now();
            let graph = repo.graph().local(SPACE, black_box(&root), 2, false, PAGES, None)?;
            Ok((start.elapsed().as_secs_f64() * 1e6, graph))
        },
        |graph| {
            assert!(graph.nodes.len() > 10);
            assert!(graph.nodes.iter().all(|n| n.depth <= 2));
            assert_eq!(graph.omitted, 0);
        },
    )?;
    metrics.insert("wiki/graph_local_depth2".into(), local["p95_us"].as_f64().unwrap());
    details.insert("wiki/graph_local_depth2".into(), local);

    // Save last so vector invalidation cannot make the search fixtures incomplete.
    let saves = measure(
        SAMPLES,
        WARMUP,
        |i| {
            let page = (i * 7919) % PAGES;
            let input = WikiPageInput {
                id: page_id(page),
                title: title(page),
                kind: "concept".into(),
                tags: tags(page),
                body: body(page).replace("recorded outcome", "verified outcome"),
                ..Default::default()
            };
            let start = Instant::now();
            let saved = repo.write_page(SPACE, black_box(input), "benchmark", None)?;
            Ok((start.elapsed().as_secs_f64() * 1e6, saved))
        },
        |saved| {
            assert!(saved.rev > 1);
            assert!(saved.body.contains("verified outcome"));
        },
    )?;
    assert_eq!(count(repo.search_index().store(), "wiki_chunk")?, CHUNKS);
    metrics.insert("wiki/save_page".into(), saves["p95_us"].as_f64().unwrap());
    details.insert("wiki/save_page".into(), saves);

    let app = open_app(&fixture.path().join("thoughtworks.duckdb"))?;
    seed_usage(&app)?;
    assert_eq!(count(&app, "gateway_usage")?, 100_000);
    let usage_repo = UsageRepo::new(app);
    let usage = measure(
        SAMPLES,
        WARMUP,
        |_| {
            let filter =
                UsageFilter { since_ms: Some(EPOCH_MS), until_ms: Some(EPOCH_MS + 100_000_000), ..Default::default() };
            let start = Instant::now();
            let report = usage_repo.report(black_box(&filter), 100)?;
            Ok((start.elapsed().as_secs_f64() * 1e6, report))
        },
        |(totals, records)| {
            assert_eq!(totals.attempts, 100_000);
            assert_eq!(totals.requests, 50_000);
            assert_eq!(records.len(), 100);
        },
    )?;
    metrics.insert("gateway/usage_100k".into(), usage["p95_us"].as_f64().unwrap());
    details.insert("gateway/usage_100k".into(), usage);

    let output = json!({"version":1,"unit":"us","started_at_ms":started_at_ms,
        "fixture":{"pages":PAGES,"chunks":CHUNKS,"edges":EDGES,"usage_rows":100_000,"vector_dimensions":DIM,
            "seed":"plan4-v1","disk_backed":true,"background_index_worker":false},
        "search_modes":{"bm25_fuzzy":"measured","core_cosine":"measured","hnsw":hnsw_status},
        "vector_query_plan":vector_plan,
        "statistics":{"wiki/search":"maximum of per-mode request p95","wiki/fts_rebuild_100k":"maximum of three full builds","other_metrics":"request p95","warmup_requests":WARMUP},
        "metrics":metrics,"details":details});
    let path = output_path()?;
    std::fs::create_dir_all(path.parent().ok_or("measurement path needs a parent")?)?;
    let temporary = path.with_extension("json.tmp");
    std::fs::write(&temporary, serde_json::to_vec_pretty(&output)?)?;
    std::fs::rename(temporary, &path)?;
    println!("Store measurements: {}", path.display());
    println!("{}", serde_json::to_string(&output["metrics"])?);
    Ok(())
}
