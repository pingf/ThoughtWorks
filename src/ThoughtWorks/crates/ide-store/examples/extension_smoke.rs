//! Release gate: require the packaged, signed FTS/VSS extensions and exercise them offline.
use ide_store::{DUCKDB_VERSION, Store, set_extension_dir};
use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::args_os().nth(1).ok_or("usage: extension_smoke <duckdb/extensions directory>")?;
    set_extension_dir(Some(PathBuf::from(root).canonicalize()?));
    let store = Store::memory(&[], true)?;
    assert_eq!(store.info()?.version, DUCKDB_VERSION);
    assert!(store.extensions().fts, "packaged FTS extension must load with signature verification");
    assert!(store.extensions().vss, "packaged VSS extension must load with signature verification");
    store.with(|conn| {
        for setting in [
            "autoinstall_known_extensions",
            "autoload_known_extensions",
            "allow_unsigned_extensions",
            "enable_external_access",
        ] {
            let enabled: bool = conn.query_row(&format!("SELECT current_setting('{setting}')"), [], |r| r.get(0))?;
            assert!(!enabled, "{setting} must remain disabled");
        }
        conn.execute_batch(
            "CREATE TABLE release_docs(id INTEGER, body VARCHAR);
             INSERT INTO release_docs VALUES (1, 'offline knowledge search'), (2, 'other document');
             PRAGMA create_fts_index('release_docs', 'id', 'body', overwrite=1);
             CREATE TABLE release_vectors(id INTEGER, vec FLOAT[3]);
             INSERT INTO release_vectors VALUES (1, [1,0,0]), (2, [0,1,0]);
             CREATE INDEX release_hnsw ON release_vectors USING HNSW(vec) WITH(metric='cosine');",
        )?;
        let found: i32 = conn.query_row(
            "SELECT id FROM release_docs WHERE fts_main_release_docs.match_bm25(id, 'knowledge') IS NOT NULL",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(found, 1);
        let nearest: i32 = conn.query_row(
            "SELECT id FROM release_vectors ORDER BY array_cosine_distance(vec, [1,0,0]::FLOAT[3]) LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(nearest, 1);
        assert!(conn.execute_batch("SET enable_external_access = true").is_err());
        Ok(())
    })?;
    println!("DuckDB {DUCKDB_VERSION}: signed FTS/VSS, BM25, HNSW and locked offline configuration passed");
    Ok(())
}
