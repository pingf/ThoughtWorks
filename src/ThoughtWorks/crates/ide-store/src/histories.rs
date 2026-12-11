//! Query and HTTP history metadata. Bodies remain content-addressed files; imports and
//! their source hashes commit together so a restart cannot replay retired records.
use crate::{Store, StoreResult};
use duckdb::{Connection, OptionalExt, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, path::Path};

pub const MIGRATIONS: &[(i64, &str)] = &[(
    1,
    r#"
CREATE TABLE search_history(tab VARCHAR NOT NULL, query VARCHAR NOT NULL, scope VARCHAR NOT NULL,
 recorded_at DOUBLE NOT NULL, PRIMARY KEY(tab,scope,query));
CREATE TABLE db_query_history(project_key VARCHAR NOT NULL, source VARCHAR NOT NULL, sql VARCHAR NOT NULL,
 recorded_at DOUBLE NOT NULL, duration_ms DOUBLE, "rows" UBIGINT, ord BIGINT NOT NULL, PRIMARY KEY(project_key, source, sql));
CREATE TABLE http_history(project_key VARCHAR NOT NULL, id VARCHAR NOT NULL, method VARCHAR NOT NULL,
 url VARCHAR NOT NULL, status INTEGER, recorded_at DOUBLE NOT NULL, request JSON NOT NULL, response_meta JSON,
 body_ref VARCHAR, entry JSON NOT NULL, ord BIGINT NOT NULL, PRIMARY KEY(project_key,id));
CREATE TABLE history_import(source VARCHAR PRIMARY KEY, hash VARCHAR NOT NULL);
"#,
)];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct QueryRecord {
    pub text: String,
    pub time: f64,
}
#[derive(Clone)]
pub struct QueryHistory {
    store: Store,
}
impl QueryHistory {
    pub fn new(store: Store) -> Self {
        Self { store }
    }
    pub fn import(&self, path: &Path) -> StoreResult<()> {
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        let all: BTreeMap<String, BTreeMap<String, Vec<QueryRecord>>> = serde_json::from_slice(&bytes)?;
        let source = path.to_string_lossy().into_owned();
        let hash = blake3::hash(&bytes).to_hex().to_string();
        self.store.transaction(move |c| {
            if imported(c, &source, &hash)? { return Ok(()); }
            for (root, sources) in all {
                let project = crate::project_key(Path::new(&root));
                for (source, entries) in sources {
                    let oldest: i64 = c.query_row("SELECT coalesce(min(ord),0) FROM db_query_history WHERE project_key=? AND source=?", params![project, source], |r| r.get(0))?;
                    let mut ord = oldest - entries.len().min(500) as i64 - 1;
                    for e in entries.into_iter().take(500).rev() {
                        ord += 1;
                        c.execute("INSERT INTO db_query_history VALUES (?, ?, ?, ?, NULL, NULL, ?) ON CONFLICT DO NOTHING", params![project, source, e.text, e.time, ord])?;
                    }
                    c.execute("DELETE FROM db_query_history WHERE project_key=? AND source=? AND sql NOT IN (SELECT sql FROM db_query_history WHERE project_key=? AND source=? ORDER BY ord DESC LIMIT 500)",params![project,source,project,source])?;
                }
            }
            mark(c, &source, &hash)
        })?;
        if self.store.is_persistent() {
            crate::legacy::retire(path);
        }
        Ok(())
    }
    pub fn list(&self, project: &str, source: &str) -> StoreResult<Vec<QueryRecord>> {
        self.store.read(|c| {
            let mut s = c.prepare(
                "SELECT sql,recorded_at FROM db_query_history WHERE project_key=? AND source=? ORDER BY ord DESC",
            )?;
            Ok(s.query_map(params![project, source], |r| Ok(QueryRecord { text: r.get(0)?, time: r.get(1)? }))?
                .collect::<Result<_, _>>()?)
        })
    }
    pub fn add(&self, project: &str, source: &str, text: &str, at: f64, limit: usize) -> StoreResult<()> {
        self.store.transaction(move |c| {
            let ord: i64 = c.query_row("SELECT coalesce(max(ord),0)+1 FROM db_query_history WHERE project_key=? AND source=?", params![project,source], |r|r.get(0))?;
            c.execute("INSERT INTO db_query_history VALUES (?, ?, ?, ?, NULL, NULL, ?) ON CONFLICT(project_key,source,sql) DO UPDATE SET recorded_at=excluded.recorded_at,ord=excluded.ord",params![project,source,text,at,ord])?;
            c.execute("DELETE FROM db_query_history WHERE project_key=? AND source=? AND sql NOT IN (SELECT sql FROM db_query_history WHERE project_key=? AND source=? ORDER BY ord DESC LIMIT ?)",params![project,source,project,source,limit as i64])?;
            Ok(())
        })
    }
    pub fn remove(&self, project: &str, source: &str, texts: Option<&[String]>) -> StoreResult<()> {
        self.store.transaction(move |c| {
            match texts {
                Some(texts) => {
                    for text in texts {
                        c.execute(
                            "DELETE FROM db_query_history WHERE project_key=? AND source=? AND sql=?",
                            params![project, source, text],
                        )?;
                    }
                }
                None => {
                    c.execute(
                        "DELETE FROM db_query_history WHERE project_key=? AND source=?",
                        params![project, source],
                    )?;
                }
            }
            Ok(())
        })
    }
}

#[derive(Clone, Debug)]
pub struct HttpRecord {
    pub id: String,
    pub method: String,
    pub url: String,
    pub status: Option<u16>,
    pub at: f64,
    pub request: Value,
    pub response_meta: Option<Value>,
    pub body_ref: Option<String>,
    pub entry: Value,
}
#[derive(Clone)]
pub struct HttpHistory {
    store: Store,
}
impl HttpHistory {
    pub fn new(store: Store) -> Self {
        Self { store }
    }
    pub fn is_persistent(&self) -> bool {
        self.store.is_persistent()
    }
    /// Rows are oldest first; every source receipt commits atomically with the complete index.
    pub fn import(
        &self,
        project: &str,
        sources: Vec<(String, String)>,
        rows: Vec<HttpRecord>,
        limit: usize,
    ) -> StoreResult<()> {
        let project = project.to_owned();
        self.store.transaction(move |c| {
            let mut complete = true;
            for (source, hash) in &sources {
                complete &= imported(c, source, hash)?;
            }
            if complete {
                return Ok(());
            }
            for row in rows {
                insert_http(c, &project, &row, false)?;
            }
            prune_http(c, &project, limit)?;
            for (s, h) in sources {
                mark(c, &s, &h)?;
            }
            Ok(())
        })
    }
    pub fn list(&self, project: &str) -> StoreResult<Vec<Value>> {
        self.store.read(|c| {
            let mut s = c.prepare("SELECT entry::VARCHAR FROM http_history WHERE project_key=? ORDER BY ord DESC")?;
            let rows = s.query_map([project], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
            rows.into_iter().map(|s| Ok(serde_json::from_str(&s)?)).collect()
        })
    }
    pub fn get(&self, project: &str, id: &str) -> StoreResult<Option<HttpRecord>> {
        self.store.read(|c| {
            let row=c.query_row("SELECT method,url,status,recorded_at,request::VARCHAR,response_meta::VARCHAR,body_ref,entry::VARCHAR FROM http_history WHERE project_key=? AND id=?",params![project,id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,Option<u16>>(2)?,r.get::<_,f64>(3)?,r.get::<_,String>(4)?,r.get::<_,Option<String>>(5)?,r.get::<_,Option<String>>(6)?,r.get::<_,String>(7)?))).optional()?;
            row.map(|(method,url,status,at,request,response,body_ref,entry)|Ok(HttpRecord{id:id.to_owned(),method,url,status,at,request:serde_json::from_str(&request)?,response_meta:response.map(|s|serde_json::from_str(&s)).transpose()?,body_ref,entry:serde_json::from_str(&entry)?})).transpose()
        })
    }
    pub fn add(&self, project: &str, row: HttpRecord, limit: usize) -> StoreResult<()> {
        self.store.transaction(move |c| {
            insert_http(c, project, &row, true)?;
            prune_http(c, project, limit)
        })
    }
    pub fn clear(&self, project: &str) -> StoreResult<()> {
        self.store.transaction(move |c| {
            c.execute("DELETE FROM http_history WHERE project_key=?", [project])?;
            Ok(())
        })
    }
    pub fn body_refs(&self, project: &str) -> StoreResult<Vec<String>> {
        self.store.read(|c| {
            let mut s = c.prepare("SELECT body_ref FROM http_history WHERE project_key=? AND body_ref IS NOT NULL")?;
            Ok(s.query_map([project], |r| r.get(0))?.collect::<Result<_, _>>()?)
        })
    }
}
fn insert_http(c: &Connection, project: &str, row: &HttpRecord, replace: bool) -> StoreResult<()> {
    if !replace
        && c.query_row(
            "SELECT count(*) FROM http_history WHERE project_key=? AND id=?",
            params![project, row.id],
            |r| r.get::<_, i64>(0),
        )? != 0
    {
        return Ok(());
    }
    let ord: i64 =
        c.query_row("SELECT coalesce(max(ord),0)+1 FROM http_history WHERE project_key=?", [project], |r| r.get(0))?;
    c.execute("INSERT INTO http_history VALUES (?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(project_key,id) DO UPDATE SET method=excluded.method,url=excluded.url,status=excluded.status,recorded_at=excluded.recorded_at,request=excluded.request,response_meta=excluded.response_meta,body_ref=excluded.body_ref,entry=excluded.entry,ord=excluded.ord",params![project,row.id,row.method,row.url,row.status,row.at,serde_json::to_string(&row.request)?,row.response_meta.as_ref().map(serde_json::to_string).transpose()?,row.body_ref,serde_json::to_string(&row.entry)?,ord])?;
    Ok(())
}
fn prune_http(c: &Connection, project: &str, limit: usize) -> StoreResult<()> {
    c.execute("DELETE FROM http_history WHERE project_key=? AND id NOT IN (SELECT id FROM http_history WHERE project_key=? ORDER BY ord DESC LIMIT ?)",params![project,project,limit as i64])?;
    Ok(())
}
fn imported(c: &Connection, source: &str, hash: &str) -> StoreResult<bool> {
    Ok(c.query_row("SELECT hash FROM history_import WHERE source=?", [source], |r| r.get::<_, String>(0))
        .optional()?
        .as_deref()
        == Some(hash))
}
fn mark(c: &Connection, source: &str, hash: &str) -> StoreResult<()> {
    c.execute(
        "INSERT INTO history_import VALUES (?,?) ON CONFLICT(source) DO UPDATE SET hash=excluded.hash",
        params![source, hash],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn committed_import_receipt_prevents_deleted_query_resurrection() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("db-history.json");
        let bytes = br#"{"/p":{"s":[{"text":"new","time":2.0},{"text":"old","time":1.0}]}}"#;
        std::fs::write(&source, bytes).unwrap();
        let repo = QueryHistory::new(Store::memory(MIGRATIONS, false).unwrap());
        repo.import(&source).unwrap();
        let p = crate::project_key(Path::new("/p"));
        assert_eq!(repo.list(&p, "s").unwrap()[0].text, "new");
        repo.remove(&p, "s", None).unwrap();
        repo.import(&source).unwrap();
        assert!(repo.list(&p, "s").unwrap().is_empty());
        assert!(source.exists()); // an in-memory import never retires the only durable copy
    }
    #[test]
    fn invalid_import_keeps_source_and_can_retry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db-history.json");
        std::fs::write(&path, b"{").unwrap();
        let repo = QueryHistory::new(Store::memory(MIGRATIONS, false).unwrap());
        assert!(repo.import(&path).is_err());
        assert!(path.exists());
        std::fs::write(&path, br#"{"/p":{"s":[{"text":"ok","time":42.0}]}}"#).unwrap();
        repo.import(&path).unwrap();
        assert_eq!(repo.list(&crate::project_key(Path::new("/p")), "s").unwrap()[0].time, 42.0);
    }
}
