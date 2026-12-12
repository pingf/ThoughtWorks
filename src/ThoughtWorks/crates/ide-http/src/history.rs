//! Response metadata lives in DuckDB; response bodies remain content-addressed
//! files under the project's history directory. Legacy JSON imports are atomic.

use crate::exec::{HttpResponse, PreparedRequest};
use crate::script::HttpScriptResult;
use ide_core::{IdeError, IdeResult, IpcPath};
use ide_store::histories::{HttpHistory, HttpRecord};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use specta::Type;
use std::path::PathBuf;

pub const MAX_ENTRIES: usize = 100;
const INDEX: &str = "index.json";
// Body publication and garbage collection must also serialize across windows.
static HISTORY_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
#[serde(rename = "HttpHistoryEntry")]
pub struct HistoryEntry {
    pub id: String,
    /// Unix epoch, ms.
    pub time_ms: f64,
    pub name: Option<String>,
    pub method: String,
    pub url: String,
    /// `None` when the request failed.
    pub status: Option<u16>,
    pub total_ms: Option<f64>,
    /// The `.http` file the request came from.
    pub file: Option<IpcPath>,
    pub error: Option<String>,
}

/// One request with its outcome.
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct HttpExchange {
    pub entry: HistoryEntry,
    pub request: PreparedRequest,
    pub response: Option<HttpResponse>,
    /// Response-handler script outcome; absent when the request had no handlers
    /// or when reading history written before scripts existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<HttpScriptResult>,
}

const SCRIPT_KEY: &str = "script";

pub struct History {
    dir: PathBuf,
    repo: HttpHistory,
    project: String,
}

impl History {
    pub fn new(dir: PathBuf) -> Self {
        let parent = dir.parent().unwrap_or(&dir);
        let data = if parent.file_name().is_some_and(|n| n == "http-history") {
            parent.parent().unwrap_or(parent)
        } else {
            parent
        };
        let project = dir.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let repo = HttpHistory::new(ide_store::app_store(data));
        let history = Self { dir, repo, project };
        if let Err(e) = history.migrate() {
            tracing::warn!("HTTP history migration: {}", e.message);
        }
        history
    }

    fn file(&self, id: &str) -> IdeResult<PathBuf> {
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return Err(IdeError::invalid("invalid history id"));
        }
        Ok(self.dir.join(format!("{id}.json")))
    }

    fn body_file(&self, hash: &str) -> IdeResult<PathBuf> {
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(IdeError::invalid("invalid history body hash"));
        }
        Ok(self.dir.join("bodies").join(hash))
    }

    fn row(&self, exchange: &HttpExchange) -> IdeResult<HttpRecord> {
        let encode = |e: serde_json::Error| IdeError::internal(e.to_string());
        let body = exchange.response.as_ref().and_then(|r| r.body.as_deref());
        let body_ref = if let Some(body) = body {
            let hash = blake3::hash(body.as_bytes()).to_hex().to_string();
            let file = self.body_file(&hash)?;
            if !file.exists() {
                create_private_dir(file.parent().expect("body parent"))?;
                write_private(&file, body.as_bytes())?;
            }
            Some(hash)
        } else {
            None
        };
        let mut response_meta = exchange.response.as_ref().map(|r| {
            serde_json::json!({
                "status": r.status, "statusText": r.status_text, "version": r.version,
                "headers": r.headers, "contentType": r.content_type, "body": null,
                "size": r.size, "truncated": r.truncated, "ttfbMs": r.ttfb_ms, "totalMs": r.total_ms,
            })
        });
        // The response-handler outcome rides in the metadata column: no store schema change.
        if let Some(script) = &exchange.script {
            let script = serde_json::to_value(script).map_err(encode)?;
            response_meta.get_or_insert_with(|| serde_json::json!({}))[SCRIPT_KEY] = script;
        }
        Ok(HttpRecord {
            id: exchange.entry.id.clone(),
            method: exchange.entry.method.clone(),
            url: exchange.entry.url.clone(),
            status: exchange.entry.status,
            at: exchange.entry.time_ms,
            request: serde_json::to_value(&exchange.request).map_err(encode)?,
            response_meta,
            body_ref,
            entry: serde_json::to_value(&exchange.entry).map_err(encode)?,
        })
    }

    fn migrate(&self) -> IdeResult<()> {
        let _g = HISTORY_LOCK.lock();
        let index_path = self.dir.join(INDEX);
        let bytes = match std::fs::read(&index_path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        let index: Vec<HistoryEntry> = serde_json::from_slice(&bytes).map_err(|e| IdeError::internal(e.to_string()))?;
        let receipt = |p: &std::path::Path, bytes: &[u8]| {
            (p.to_string_lossy().into_owned(), blake3::hash(bytes).to_hex().to_string())
        };
        let mut sources = vec![receipt(&index_path, &bytes)];
        let mut retired = Vec::new();
        let mut rows = Vec::new();
        for entry in index.iter().rev() {
            let path = self.file(&entry.id)?;
            let bytes = std::fs::read(&path)?;
            let mut exchange: HttpExchange =
                serde_json::from_slice(&bytes).map_err(|e| IdeError::internal(e.to_string()))?;
            // The index defines the original order and visible metadata.
            exchange.entry = entry.clone();
            rows.push(self.row(&exchange)?);
            sources.push(receipt(&path, &bytes));
            retired.push(path);
        }
        self.repo.import(&self.project, sources, rows, MAX_ENTRIES)?;
        if self.repo.is_persistent() {
            // Retire the discovery index first: a crash between these renames cannot
            // make the next import depend on an exchange that was already moved.
            ide_store::legacy::retire(&index_path);
            if !index_path.exists() {
                for path in retired {
                    ide_store::legacy::retire(&path);
                }
            }
        }
        self.prune_bodies()
    }

    pub fn list(&self) -> Vec<HistoryEntry> {
        match self.repo.list(&self.project) {
            Ok(rows) => rows.into_iter().filter_map(|r| serde_json::from_value(r).ok()).collect(),
            Err(e) => {
                tracing::warn!("HTTP history: {e}");
                Vec::new()
            }
        }
    }

    pub fn get(&self, id: &str) -> IdeResult<HttpExchange> {
        let _g = HISTORY_LOCK.lock();
        self.file(id)?;
        let row = self.repo.get(&self.project, id)?.ok_or_else(|| IdeError::not_found("history entry not found"))?;
        let decode = |e: serde_json::Error| IdeError::internal(format!("corrupt history entry: {e}"));
        let mut meta = row.response_meta;
        let script = match meta.as_mut().and_then(|m| m.as_object_mut()).and_then(|m| m.remove(SCRIPT_KEY)) {
            Some(script) => Some(serde_json::from_value(script).map_err(decode)?),
            None => None,
        };
        // Metadata holding only a script (a request that got no response) has no response.
        let meta = meta.filter(|m| m.as_object().is_none_or(|o| !o.is_empty()));
        let mut response: Option<HttpResponse> = meta.map(serde_json::from_value).transpose().map_err(decode)?;
        if let (Some(response), Some(hash)) = (&mut response, row.body_ref) {
            response.body = Some(std::fs::read_to_string(self.body_file(&hash)?)?);
        }
        Ok(HttpExchange {
            entry: serde_json::from_value(row.entry).map_err(decode)?,
            request: serde_json::from_value(row.request).map_err(decode)?,
            response,
            script,
        })
    }

    /// Saves an exchange and drops the oldest metadata beyond the existing cap.
    pub fn add(&self, exchange: &HttpExchange) -> IdeResult<()> {
        let _g = HISTORY_LOCK.lock();
        self.file(&exchange.entry.id)?;
        self.repo.add(&self.project, self.row(exchange)?, MAX_ENTRIES)?;
        self.prune_bodies()
    }

    fn prune_bodies(&self) -> IdeResult<()> {
        if !self.repo.is_persistent() {
            return Ok(());
        }
        let references: std::collections::HashSet<_> = self.repo.body_refs(&self.project)?.into_iter().collect();
        match std::fs::read_dir(self.dir.join("bodies")) {
            Ok(files) => {
                for file in files {
                    let file = file?;
                    if !references.contains(file.file_name().to_string_lossy().as_ref()) && file.file_type()?.is_file()
                    {
                        std::fs::remove_file(file.path())?;
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        Ok(())
    }

    pub fn clear(&self) -> IdeResult<()> {
        let _g = HISTORY_LOCK.lock();
        self.repo.clear(&self.project)?;
        self.prune_bodies()
    }
}

/// History holds resolved `Authorization` headers and bodies: keep it owner-only.
fn create_private_dir(dir: &std::path::Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)
    }
}

use ide_core::private_temp::write_private;

#[cfg(test)]
mod tests {
    use super::*;

    fn exchange(id: &str) -> HttpExchange {
        HttpExchange {
            entry: HistoryEntry {
                id: id.into(),
                time_ms: 1.0,
                name: None,
                method: "GET".into(),
                url: "http://x".into(),
                status: Some(200),
                total_ms: Some(3.0),
                file: None,
                error: None,
            },
            request: PreparedRequest {
                name: None,
                method: "GET".into(),
                url: "http://x".into(),
                headers: vec![],
                body: None,
            },
            response: None,
            script: None,
        }
    }

    #[cfg(unix)]
    #[test]
    fn history_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("h");
        let mut ex = exchange("a");
        ex.response = Some(HttpResponse {
            status: 200,
            status_text: "OK".into(),
            version: "HTTP/1.1".into(),
            headers: vec![],
            content_type: None,
            body: Some("secret body".into()),
            size: 11.0,
            truncated: false,
            ttfb_ms: 1.0,
            total_ms: 3.0,
            redirects: vec![],
        });
        History::new(dir.clone()).add(&ex).unwrap();
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let bodies = dir.join("bodies");
        let hash = blake3::hash(b"secret body").to_hex().to_string();
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&bodies), 0o700);
        assert_eq!(mode(&bodies.join(hash)), 0o600);
    }

    #[test]
    fn response_handler_results_round_trip_with_and_without_a_response() {
        use crate::script::{HttpScriptResult, HttpScriptTest};
        let tmp = tempfile::tempdir().unwrap();
        let h = History::new(tmp.path().join("h"));
        let script = HttpScriptResult {
            tests: vec![HttpScriptTest {
                name: "status is 200".into(),
                passed: false,
                message: Some("got 500".into()),
            }],
            logs: vec!["token saved".into()],
            error: None,
        };
        let mut answered = exchange("answered");
        answered.response = Some(HttpResponse {
            status: 500,
            status_text: "Internal Server Error".into(),
            version: "HTTP/1.1".into(),
            headers: vec![],
            content_type: Some("text/plain".into()),
            body: Some("boom".into()),
            size: 4.0,
            truncated: false,
            ttfb_ms: 1.0,
            total_ms: 3.0,
            redirects: vec![],
        });
        answered.script = Some(script.clone());
        h.add(&answered).unwrap();
        let read = h.get("answered").unwrap();
        assert_eq!(read.script.as_ref(), Some(&script));
        let response = read.response.expect("the response survives next to the script");
        assert_eq!((response.status, response.body.as_deref()), (500, Some("boom")));

        // A request whose handlers ran but which got no response: the script alone comes back.
        let mut unanswered = exchange("unanswered");
        let failed = HttpScriptResult { error: Some("handler threw".into()), ..script };
        unanswered.script = Some(failed.clone());
        h.add(&unanswered).unwrap();
        let read = h.get("unanswered").unwrap();
        assert!(read.response.is_none(), "metadata holding only a script is no response");
        assert_eq!(read.script, Some(failed));

        h.add(&exchange("plain")).unwrap();
        let plain = h.get("plain").unwrap();
        assert!(plain.response.is_none() && plain.script.is_none());
    }

    #[test]
    fn stores_newest_first_and_caps() {
        let tmp = tempfile::tempdir().unwrap();
        let h = History::new(tmp.path().join("h"));
        for i in 0..MAX_ENTRIES + 3 {
            h.add(&exchange(&format!("e{i}"))).unwrap();
        }
        let list = h.list();
        assert_eq!(list.len(), MAX_ENTRIES);
        assert_eq!(list[0].id, format!("e{}", MAX_ENTRIES + 2));
        assert!(h.get("e0").is_err());
        assert_eq!(h.get("e5").unwrap().entry.id, "e5");
        assert!(h.get("../x").is_err());
        h.clear().unwrap();
        assert!(h.list().is_empty());
    }
}

#[cfg(test)]
mod migration_tests {
    use super::*;

    fn legacy(id: &str, time: f64) -> HttpExchange {
        HttpExchange {
            entry: HistoryEntry {
                id: id.into(),
                time_ms: time,
                name: None,
                method: "GET".into(),
                url: "http://example.test".into(),
                status: Some(200),
                total_ms: Some(3.0),
                file: None,
                error: None,
            },
            request: PreparedRequest {
                name: None,
                method: "GET".into(),
                url: "http://example.test".into(),
                headers: vec![],
                body: None,
            },
            response: Some(HttpResponse {
                status: 200,
                status_text: "OK".into(),
                version: "HTTP/1.1".into(),
                headers: vec![],
                content_type: None,
                body: Some(format!("body {id}")),
                size: 6.0,
                truncated: false,
                ttfb_ms: 1.0,
                total_ms: 3.0,
                redirects: vec![],
            }),
            script: None,
        }
    }

    #[test]
    fn imports_metadata_and_bodies_then_survives_reopen_and_clear() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("http-history/project");
        std::fs::create_dir_all(&dir).unwrap();
        let newer = legacy("new", 42.0);
        let older = legacy("old", 12.0);
        for exchange in [&newer, &older] {
            std::fs::write(dir.join(format!("{}.json", exchange.entry.id)), serde_json::to_vec(exchange).unwrap())
                .unwrap();
        }
        let index = serde_json::to_vec(&vec![&newer.entry, &older.entry]).unwrap();
        std::fs::write(dir.join(INDEX), &index).unwrap();
        {
            let h = History::new(dir.clone());
            assert_eq!(h.list().iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), ["new", "old"]);
            assert_eq!(h.get("new").unwrap().entry.time_ms, 42.0);
            assert_eq!(h.get("old").unwrap().response.unwrap().body.as_deref(), Some("body old"));
            assert!(!dir.join(INDEX).exists());
        }
        let h = History::new(dir.clone());
        assert_eq!(h.get("new").unwrap().response.unwrap().body.as_deref(), Some("body new"));
        h.clear().unwrap();
        assert_eq!(std::fs::read_dir(dir.join("bodies")).unwrap().count(), 0);
        // Simulate a crash after COMMIT but before any original was retired.
        for exchange in [&newer, &older] {
            std::fs::write(dir.join(format!("{}.json", exchange.entry.id)), serde_json::to_vec(exchange).unwrap())
                .unwrap();
        }
        std::fs::write(dir.join(INDEX), index).unwrap();
        let reopened = History::new(dir);
        assert!(reopened.list().is_empty());
    }

    #[test]
    fn incomplete_legacy_exchange_keeps_index_and_commits_no_partial_rows() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("h");
        std::fs::create_dir(&dir).unwrap();
        let missing = legacy("missing", 2.0);
        let present = legacy("present", 1.0);
        std::fs::write(dir.join(INDEX), serde_json::to_vec(&vec![&missing.entry, &present.entry]).unwrap()).unwrap();
        std::fs::write(dir.join("present.json"), serde_json::to_vec(&present).unwrap()).unwrap();
        let h = History::new(dir.clone());
        assert!(h.list().is_empty());
        assert!(dir.join(INDEX).exists());
        assert!(dir.join("present.json").exists());
        std::fs::write(dir.join("missing.json"), serde_json::to_vec(&missing).unwrap()).unwrap();
        h.migrate().unwrap();
        assert_eq!(h.list().len(), 2);
    }
}
