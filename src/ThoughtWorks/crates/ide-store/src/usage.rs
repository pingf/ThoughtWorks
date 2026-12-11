//! Model Gateway usage (plans/4.md §3.4): one row per upstream attempt, aggregated in SQL
//! instead of re-reading one JSON file per attempt on every report.

use crate::engine::Store;
use crate::error::StoreResult;
use duckdb::params_from_iter;
use serde_json::Value as Json;

pub const MIGRATIONS: &[(i64, &str)] = &[
    (
        1,
        "
    CREATE TABLE gateway_usage (
      id VARCHAR PRIMARY KEY,
      request_id VARCHAR NOT NULL,
      time_ms BIGINT NOT NULL,
      agent_id VARCHAR,
      provider_id VARCHAR NOT NULL,
      success BOOLEAN NOT NULL,
      final_attempt BOOLEAN NOT NULL,
      input_tokens UBIGINT,
      output_tokens UBIGINT,
      cache_read_tokens UBIGINT,
      cache_write_tokens UBIGINT,
      estimated_cost DOUBLE,
      record JSON NOT NULL
    );
    CREATE INDEX gateway_usage_time ON gateway_usage (time_ms);
    ",
    ),
    (
        2,
        "
    ALTER TABLE gateway_usage ADD COLUMN kind VARCHAR DEFAULT 'chat';
    UPDATE gateway_usage SET kind=coalesce(json_extract_string(record, '$.kind'), 'chat');
    CREATE TABLE gateway_usage_daily (
      day_ms BIGINT, provider_id VARCHAR, agent_id VARCHAR, provider_group BOOLEAN, agent_group BOOLEAN, kind VARCHAR,
      requests UBIGINT, attempts UBIGINT, failures UBIGINT, input_tokens UBIGINT, output_tokens UBIGINT,
      cache_read_tokens UBIGINT, cache_write_tokens UBIGINT, estimated_cost DOUBLE, unpriced_attempts UBIGINT,
      PRIMARY KEY(day_ms,provider_id,agent_id,provider_group,agent_group,kind)
    );
",
    ),
];

/// One attempt, as the gateway records it: the indexed columns plus the full record.
pub struct UsageRow<'a> {
    pub id: &'a str,
    pub request_id: &'a str,
    pub time_ms: i64,
    pub agent_id: Option<&'a str>,
    pub provider_id: &'a str,
    pub success: bool,
    pub final_attempt: bool,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub cache_write_tokens: Option<u64>,
    pub estimated_cost: Option<f64>,
    pub record: &'a Json,
}

/// Which attempts a report covers.
#[derive(Default)]
pub struct UsageFilter<'a> {
    pub since_ms: Option<i64>,
    pub until_ms: Option<i64>,
    pub provider_id: Option<&'a str>,
    pub agent_id: Option<&'a str>,
}

/// Totals over the matching attempts.
#[derive(Debug, Default, PartialEq)]
pub struct UsageTotals {
    pub requests: u64,
    pub attempts: u64,
    /// Matching requests whose final attempt (anywhere in time) failed.
    pub failures: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub estimated_cost: f64,
    pub unpriced_attempts: u64,
}

#[derive(Clone)]
pub struct UsageRepo {
    store: Store,
}

impl UsageRepo {
    pub fn new(store: Store) -> Self {
        Self { store }
    }

    pub fn append(&self, row: &UsageRow) -> StoreResult<()> {
        self.store.with(|c| {
            c.execute(
                "INSERT OR REPLACE INTO gateway_usage (id,request_id,time_ms,agent_id,provider_id,success,final_attempt,
                   input_tokens,output_tokens,cache_read_tokens,cache_write_tokens,estimated_cost,record,kind)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?::JSON, ?)",
                duckdb::params![
                    row.id,
                    row.request_id,
                    row.time_ms,
                    row.agent_id,
                    row.provider_id,
                    row.success,
                    row.final_attempt,
                    row.input_tokens,
                    row.output_tokens,
                    row.cache_read_tokens,
                    row.cache_write_tokens,
                    row.estimated_cost,
                    serde_json::to_string(row.record)?,
                    row.record.get("kind").and_then(Json::as_str).unwrap_or("chat")
                ],
            )?;
            Ok(())
        })
    }

    /// Retains 180 complete days of attempts. Older finished requests become daily
    /// aggregates for all supported provider/agent filter combinations. Unfinished
    /// requests remain detailed until their final outcome is known.
    pub fn compact(&self, now_ms: i64) -> StoreResult<()> {
        let cutoff = (now_ms.saturating_sub(180 * 86_400_000)).div_euclid(86_400_000) * 86_400_000;
        self.store.transaction(|c| {
            c.execute("CREATE OR REPLACE TEMP TABLE usage_expired AS
                SELECT * FROM gateway_usage WHERE request_id IN (
                  SELECT request_id FROM gateway_usage GROUP BY request_id
                  HAVING max(time_ms) < ? AND bool_or(final_attempt))", [cutoff])?;
            c.execute_batch("INSERT INTO gateway_usage_daily
                WITH finals AS (SELECT request_id, min(time_ms) AS first_ms, bool_or(final_attempt AND NOT success) AS failed FROM usage_expired GROUP BY request_id),
                expired_rows AS (SELECT u.*, f.failed, (f.first_ms // 86400000) * 86400000 AS day_ms FROM usage_expired u JOIN finals f USING(request_id))
                SELECT day_ms, coalesce(provider_id,''), coalesce(agent_id,''), grouping(provider_id)=1, grouping(agent_id)=1, kind,
                  count(DISTINCT request_id), count(*), count(DISTINCT request_id) FILTER(WHERE failed),
                  coalesce(sum(input_tokens),0), coalesce(sum(output_tokens),0), coalesce(sum(cache_read_tokens),0),
                  coalesce(sum(cache_write_tokens),0), coalesce(sum(estimated_cost),0), count(*) FILTER(WHERE estimated_cost IS NULL)
                FROM expired_rows GROUP BY GROUPING SETS ((day_ms,kind),(day_ms,kind,provider_id),(day_ms,kind,agent_id),(day_ms,kind,provider_id,agent_id))
                ON CONFLICT(day_ms,provider_id,agent_id,provider_group,agent_group,kind) DO UPDATE SET
                  requests=gateway_usage_daily.requests+excluded.requests, attempts=gateway_usage_daily.attempts+excluded.attempts,
                  failures=gateway_usage_daily.failures+excluded.failures, input_tokens=gateway_usage_daily.input_tokens+excluded.input_tokens,
                  output_tokens=gateway_usage_daily.output_tokens+excluded.output_tokens,
                  cache_read_tokens=gateway_usage_daily.cache_read_tokens+excluded.cache_read_tokens,
                  cache_write_tokens=gateway_usage_daily.cache_write_tokens+excluded.cache_write_tokens,
                  estimated_cost=gateway_usage_daily.estimated_cost+excluded.estimated_cost,
                  unpriced_attempts=gateway_usage_daily.unpriced_attempts+excluded.unpriced_attempts;
                DELETE FROM gateway_usage WHERE id IN (SELECT id FROM usage_expired);
                DROP TABLE usage_expired;")?;
            Ok(())
        })
    }

    /// Whether any attempt is stored (the one-time file import already ran or nothing was recorded).
    pub fn is_empty(&self) -> StoreResult<bool> {
        self.store.read(|c| {
            Ok(c.query_row(
                "SELECT NOT EXISTS(SELECT 1 FROM gateway_usage) AND NOT EXISTS(SELECT 1 FROM gateway_usage_daily)",
                [],
                |r| r.get(0),
            )?)
        })
    }

    /// Totals and the newest `limit` records of the attempts matching `filter`.
    pub fn report(&self, filter: &UsageFilter, limit: usize) -> StoreResult<(UsageTotals, Vec<Json>)> {
        let mut clauses = Vec::new();
        let mut args: Vec<duckdb::types::Value> = Vec::new();
        if let Some(t) = filter.since_ms {
            clauses.push("time_ms >= ?");
            args.push(t.into());
        }
        if let Some(t) = filter.until_ms {
            clauses.push("time_ms <= ?");
            args.push(t.into());
        }
        if let Some(p) = filter.provider_id {
            clauses.push("provider_id = ?");
            args.push(p.to_owned().into());
        }
        if let Some(a) = filter.agent_id {
            clauses.push("agent_id = ?");
            args.push(a.to_owned().into());
        }
        let wheres = if clauses.is_empty() { "TRUE".to_owned() } else { clauses.join(" AND ") };
        self.store.read(|c| {
            // Aggregate matching attempts together without materializing their JSON records.
            // Only failed final attempts need deduplication; their lookup must stay unfiltered.
            let mut totals = c.query_row(
                &format!(
                    "WITH m AS (
                         SELECT request_id, input_tokens, output_tokens, cache_read_tokens,
                                cache_write_tokens, estimated_cost
                         FROM gateway_usage WHERE {wheres}
                     ), failed AS (
                         SELECT DISTINCT request_id FROM gateway_usage
                         WHERE final_attempt AND NOT success
                     )
                     SELECT count(DISTINCT m.request_id), count(*), count(DISTINCT f.request_id),
                            coalesce(sum(m.input_tokens), 0), coalesce(sum(m.output_tokens), 0),
                            coalesce(sum(m.cache_read_tokens), 0), coalesce(sum(m.cache_write_tokens), 0),
                            coalesce(sum(m.estimated_cost), 0),
                            count(*) FILTER (WHERE m.estimated_cost IS NULL)
                     FROM m LEFT JOIN failed f USING (request_id)"
                ),
                params_from_iter(args.iter()),
                |r| {
                    Ok(UsageTotals {
                        requests: r.get::<_, i64>(0)? as u64,
                        attempts: r.get::<_, i64>(1)? as u64,
                        failures: r.get::<_, i64>(2)? as u64,
                        input_tokens: r.get::<_, i128>(3)?.clamp(0, u64::MAX as i128) as u64,
                        output_tokens: r.get::<_, i128>(4)?.clamp(0, u64::MAX as i128) as u64,
                        cache_read_tokens: r.get::<_, i128>(5)?.clamp(0, u64::MAX as i128) as u64,
                        cache_write_tokens: r.get::<_, i128>(6)?.clamp(0, u64::MAX as i128) as u64,
                        estimated_cost: r.get(7)?,
                        unpriced_attempts: r.get::<_, i64>(8)? as u64,
                    })
                },
            )?;
            // Old records are intentionally day-granular; boundary days are included.
            let daily = c.query_row("SELECT coalesce(sum(requests),0), coalesce(sum(attempts),0), coalesce(sum(failures),0),
                    coalesce(sum(input_tokens),0), coalesce(sum(output_tokens),0), coalesce(sum(cache_read_tokens),0),
                    coalesce(sum(cache_write_tokens),0), coalesce(sum(estimated_cost),0), coalesce(sum(unpriced_attempts),0)
                FROM gateway_usage_daily WHERE provider_group=? AND agent_group=?
                  AND (? OR provider_id=?) AND (? OR agent_id=?)
                  AND day_ms>=? AND day_ms<=?",
                duckdb::params![filter.provider_id.is_none(), filter.agent_id.is_none(),
                    filter.provider_id.is_none(), filter.provider_id.unwrap_or(""), filter.agent_id.is_none(), filter.agent_id.unwrap_or(""),
                    filter.since_ms.unwrap_or(i64::MIN + 86_400_000).div_euclid(86_400_000) * 86_400_000,
                    filter.until_ms.unwrap_or(i64::MAX).div_euclid(86_400_000) * 86_400_000],
                |r| Ok(UsageTotals {
                    requests:r.get::<_,i128>(0)?.clamp(0,u64::MAX as i128) as u64,
                    attempts:r.get::<_,i128>(1)?.clamp(0,u64::MAX as i128) as u64,
                    failures:r.get::<_,i128>(2)?.clamp(0,u64::MAX as i128) as u64,
                    input_tokens:r.get::<_,i128>(3)?.clamp(0,u64::MAX as i128) as u64,
                    output_tokens:r.get::<_,i128>(4)?.clamp(0,u64::MAX as i128) as u64,
                    cache_read_tokens:r.get::<_,i128>(5)?.clamp(0,u64::MAX as i128) as u64,
                    cache_write_tokens:r.get::<_,i128>(6)?.clamp(0,u64::MAX as i128) as u64,
                    estimated_cost:r.get(7)?, unpriced_attempts:r.get::<_,i128>(8)?.clamp(0,u64::MAX as i128) as u64,
                }))?;
            totals.requests = totals.requests.saturating_add(daily.requests);
            totals.attempts = totals.attempts.saturating_add(daily.attempts);
            totals.failures = totals.failures.saturating_add(daily.failures);
            totals.input_tokens = totals.input_tokens.saturating_add(daily.input_tokens);
            totals.output_tokens = totals.output_tokens.saturating_add(daily.output_tokens);
            totals.cache_read_tokens = totals.cache_read_tokens.saturating_add(daily.cache_read_tokens);
            totals.cache_write_tokens = totals.cache_write_tokens.saturating_add(daily.cache_write_tokens);
            totals.estimated_cost += daily.estimated_cost;
            totals.unpriced_attempts = totals.unpriced_attempts.saturating_add(daily.unpriced_attempts);
            let mut records = Vec::new();
            if limit > 0 {
                let mut stmt = c.prepare(&format!(
                    "SELECT record::VARCHAR FROM gateway_usage WHERE {wheres} ORDER BY time_ms DESC, id DESC LIMIT {limit}"
                ))?;
                for text in stmt.query_map(params_from_iter(args.iter()), |r| r.get::<_, String>(0))? {
                    records.push(serde_json::from_str(&text?)?);
                }
            }
            Ok((totals, records))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row<'a>(
        id: &'a str,
        req: &'a str,
        t: i64,
        ok: bool,
        last: bool,
        cost: Option<f64>,
        rec: &'a Json,
    ) -> UsageRow<'a> {
        UsageRow {
            id,
            request_id: req,
            time_ms: t,
            agent_id: Some("claude"),
            provider_id: "p1",
            success: ok,
            final_attempt: last,
            input_tokens: Some(10),
            output_tokens: Some(5),
            cache_read_tokens: None,
            cache_write_tokens: None,
            estimated_cost: cost,
            record: rec,
        }
    }

    #[test]
    fn aggregates_attempts_and_counts_failed_requests_once() {
        let repo = UsageRepo::new(crate::memory_app());
        assert!(repo.is_empty().unwrap());
        let rec = json!({"x": 1});
        repo.append(&row("a1", "r1", 100, false, false, Some(0.5), &rec)).unwrap();
        repo.append(&row("a2", "r1", 200, true, true, Some(0.25), &rec)).unwrap();
        repo.append(&row("a3", "r2", 300, false, true, None, &rec)).unwrap();
        let (t, records) = repo.report(&UsageFilter::default(), 2).unwrap();
        assert_eq!((t.requests, t.attempts, t.failures, t.unpriced_attempts), (2, 3, 1, 1));
        assert_eq!((t.input_tokens, t.output_tokens), (30, 15));
        assert!((t.estimated_cost - 0.75).abs() < 1e-9);
        assert_eq!(records.len(), 2);
        let (t, _) = repo.report(&UsageFilter { since_ms: Some(250), ..Default::default() }, 0).unwrap();
        assert_eq!((t.requests, t.attempts, t.failures), (1, 1, 1));
    }

    #[test]
    fn filtered_report_uses_final_outcomes_outside_filters_without_multiplying_attempts() {
        let repo = UsageRepo::new(crate::memory_app());
        let a = json!({"id": "a"});
        let b = json!({"id": "b"});
        let other = json!({"id": "other"});
        repo.append(&row("a", "retried", 100, false, false, Some(0.5), &a)).unwrap();
        repo.append(&row("b", "retried", 100, false, false, None, &b)).unwrap();
        repo.append(&row("unfinished", "unfinished", 90, false, false, None, &other)).unwrap();
        for (id, time_ms) in [("final1", 200), ("final2", 300)] {
            let mut final_row = row(id, "retried", time_ms, false, true, None, &other);
            final_row.provider_id = "p2";
            final_row.agent_id = Some("other");
            repo.append(&final_row).unwrap();
        }
        repo.append(&row("unmatched", "unmatched", 400, false, true, None, &other)).unwrap();

        let filter =
            UsageFilter { since_ms: Some(90), until_ms: Some(100), provider_id: Some("p1"), agent_id: Some("claude") };
        let (totals, records) = repo.report(&filter, 2).unwrap();
        assert_eq!((totals.requests, totals.attempts, totals.failures, totals.unpriced_attempts), (2, 3, 1, 2));
        assert_eq!((totals.input_tokens, totals.output_tokens), (30, 15));
        assert_eq!(totals.estimated_cost, 0.5);
        assert_eq!(records, vec![b, a]);

        let empty = UsageFilter { provider_id: Some("absent"), ..filter };
        let (totals, records) = repo.report(&empty, 2).unwrap();
        assert_eq!(totals, UsageTotals::default());
        assert!(records.is_empty());
    }

    #[test]
    fn compaction_preserves_filters_and_is_idempotent() {
        let repo = UsageRepo::new(crate::memory_app());
        let rec = json!({"kind":"embedding"});
        repo.append(&row("first", "retried", 100, false, false, Some(0.1), &rec)).unwrap();
        let mut second = row("second", "retried", 200, true, true, Some(0.2), &rec);
        second.provider_id = "p2";
        repo.append(&second).unwrap();
        repo.append(&row("failure", "failed", 300, false, true, None, &rec)).unwrap();
        repo.append(&row("active", "unfinished", 400, false, false, None, &rec)).unwrap();
        let filters = [
            UsageFilter::default(),
            UsageFilter { provider_id: Some("p1"), ..Default::default() },
            UsageFilter { provider_id: Some("p2"), agent_id: Some("claude"), ..Default::default() },
            UsageFilter { agent_id: Some("claude"), ..Default::default() },
        ];
        let before: Vec<_> = filters.iter().map(|filter| repo.report(filter, 0).unwrap().0).collect();
        repo.compact(200 * 86_400_000).unwrap();
        repo.compact(200 * 86_400_000).unwrap();
        for (filter, expected) in filters.iter().zip(before) {
            assert_eq!(repo.report(filter, 0).unwrap().0, expected);
        }
        assert_eq!(repo.report(&UsageFilter::default(), 100).unwrap().1.len(), 1, "unfinished request stays detailed");
        assert!(!repo.is_empty().unwrap());
        let kind: String = repo
            .store
            .read(|c| Ok(c.query_row("SELECT DISTINCT kind FROM gateway_usage_daily", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(kind, "embedding");
    }
}
