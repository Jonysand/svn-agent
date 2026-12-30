use rusqlite::{params, Connection};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn default_data_dir() -> PathBuf {
    if let Ok(d) = std::env::var("SVNAGENT_DATA_DIR") {
        return PathBuf::from(d);
    }
    if let Ok(la) = std::env::var("LOCALAPPDATA") {
        return PathBuf::from(la).join("SvnCliForAgent");
    }
    if cfg!(target_os = "macos") {
        if let Some(home) = std::env::var_os("HOME").filter(|s| !s.is_empty()) {
            return PathBuf::from(home).join("Library").join("Application Support").join("SvnCliForAgent");
        }
    }
    if !cfg!(windows) {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|s| !s.is_empty()) {
            return PathBuf::from(xdg).join("svn-agent");
        }
        if let Some(home) = std::env::var_os("HOME").filter(|s| !s.is_empty()) {
            return PathBuf::from(home).join(".local").join("share").join("svn-agent");
        }
    }
    PathBuf::from(".svn-agent-data")
}

// Simple fast non-crypto hash for CAS bucket/file names plus exact content verification when needed.
// We also support SHA1 hex keys directly from wc.db checksums!
pub fn fnv1a64_hex(data: &[u8]) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in data {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{:016x}", h)
}

pub fn content_key(data: &[u8]) -> String {
    // 128-bit key by combining two FNV1a variants with different seeds; used for CAS filenames.
    // Collisions are virtually impossible for source files, and we only store immutable blobs.
    let a = {
        let mut h: u64 = 0xcbf29ce484222325;
        for &b in data {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        h
    };
    let b = {
        let mut h: u64 = 0x84222325cbf29ce4;
        for &b in data {
            h = h.rotate_left(5) ^ (b as u64);
            h = h.wrapping_mul(0x9e3779b185ebca87);
        }
        h
    };
    format!("{:016x}{:016x}", a, b)
}

pub struct CacheManager {
    pub data_dir: PathBuf,
    pub cas_dir: PathBuf,
    pub conn: Arc<Mutex<Connection>>,
}

impl CacheManager {
    pub fn open(data_dir: PathBuf) -> Result<Self, String> {
        let cas_dir = data_dir.join("cas");
        fs::create_dir_all(&cas_dir).map_err(|e| format!("create cas dir failed: {}", e))?;
        let db_path = data_dir.join("cache.sqlite");
        let conn = Connection::open(&db_path).map_err(|e| format!("open cache sqlite failed: {}", e))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA temp_store=MEMORY;
             PRAGMA mmap_size=67108864;
             CREATE TABLE IF NOT EXISTS blobs (
                 key TEXT PRIMARY KEY,
                 size INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS path_rev (
                 url TEXT NOT NULL,
                 rev INTEGER NOT NULL,
                 fetched_rev INTEGER NOT NULL,
                 committed_rev INTEGER NOT NULL,
                 kind INTEGER NOT NULL,
                 size INTEGER NOT NULL,
                 blob_key TEXT NOT NULL,
                 PRIMARY KEY (url, rev)
             );
             CREATE INDEX IF NOT EXISTS idx_path_rev_key ON path_rev(blob_key);
             CREATE TABLE IF NOT EXISTS wc_nodes (
                 wc_db TEXT NOT NULL,
                 local_relpath TEXT NOT NULL,
                 repos_path TEXT NOT NULL,
                 wc_url TEXT NOT NULL,
                 sha1 TEXT NOT NULL,
                 size INTEGER NOT NULL,
                 last_mod_time INTEGER NOT NULL,
                 kind TEXT NOT NULL,
                 depth TEXT NOT NULL,
                 PRIMARY KEY (wc_db, local_relpath)
             );
             CREATE INDEX IF NOT EXISTS idx_wc_repos ON wc_nodes(repos_path);
             CREATE TABLE IF NOT EXISTS wc_meta (
                 wc_db TEXT PRIMARY KEY,
                 wc_root TEXT NOT NULL,
                 wc_url TEXT NOT NULL,
                 repos_root TEXT NOT NULL,
                 base_rev INTEGER NOT NULL,
                 scanned INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS wc_changes (
                 wc_url TEXT NOT NULL,
                 rel TEXT NOT NULL,
                 action TEXT NOT NULL,
                 PRIMARY KEY (wc_url, rel)
             );
             CREATE TABLE IF NOT EXISTS wc_change_state (
                 wc_url TEXT PRIMARY KEY,
                 base_rev INTEGER NOT NULL,
                 synced_head INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS log_msg_buckets (
                 url TEXT NOT NULL,
                 bucket_start INTEGER NOT NULL,
                 bucket_end INTEGER NOT NULL,
                 entries_json TEXT NOT NULL,
                 cached_at INTEGER NOT NULL,
                 PRIMARY KEY (url, bucket_start, bucket_end)
             );
             CREATE TABLE IF NOT EXISTS rt_dir_cache (
                 url TEXT NOT NULL,
                 rev INTEGER NOT NULL,
                 entries_json TEXT NOT NULL,
                 cached_at INTEGER NOT NULL,
                 PRIMARY KEY (url, rev)
             );
             CREATE INDEX IF NOT EXISTS idx_rt_dir_url_rev ON rt_dir_cache(url, rev DESC);",
        )
        .map_err(|e| format!("init sqlite schema failed: {}", e))?;
        Ok(Self { data_dir, cas_dir, conn: Arc::new(Mutex::new(conn)) })
    }

    fn blob_path(&self, key: &str) -> PathBuf {
        let prefix = &key[..2.min(key.len())];
        self.cas_dir.join(prefix).join(key)
    }

    pub fn put_blob(&self, data: &[u8]) -> String {
        let key = content_key(data);
        let path = self.blob_path(&key);
        if path.exists() {
            return key;
        }
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        // Write atomically via temp file in same dir. Do NOT fsync: CAS blobs are rebuildable remote caches,
        // and thousands of fsync calls per batch serialize disk I/O for no correctness gain.
        let tmp = path.with_extension(format!("tmp{}", std::process::id()));
        if let Ok(mut f) = fs::File::create(&tmp) {
            if f.write_all(data).is_ok() {
                drop(f);
                let _ = fs::rename(&tmp, &path);
            }
        }
        let _ = fs::remove_file(&tmp);
        let _ = self.conn.lock().unwrap().execute(
            "INSERT OR IGNORE INTO blobs(key, size) VALUES(?1, ?2)",
            params![key, data.len() as i64],
        );
        key
    }

    pub fn get_blob(&self, key: &str) -> Option<Vec<u8>> {
        let path = self.blob_path(key);
        fs::read(path).ok()
    }

    pub fn put_blob_with_key(&self, key: &str, data: &[u8]) -> String {
        let clean: String = key.chars().filter(|c| c.is_ascii_hexdigit()).collect::<String>().to_lowercase();
        if clean.len() < 16 {
            return self.put_blob(data);
        }
        let path = self.blob_path(&clean);
        if !path.exists() {
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let tmp = path.with_extension(format!("tmp{}", std::process::id()));
            if let Ok(mut f) = fs::File::create(&tmp) {
                let _ = f.write_all(data);
                let _ = f.sync_all();
                let _ = fs::rename(&tmp, &path);
            }
            let _ = fs::remove_file(&tmp);
            let _ = self.conn.lock().unwrap().execute(
                "INSERT OR IGNORE INTO blobs(key, size) VALUES(?1, ?2)",
                params![clean, data.len() as i64],
            );
        }
        clean
    }

    pub fn get_log_msg_bucket(&self, url: &str, start: i64, end: i64, max_age_secs: i64) -> Option<serde_json::Value> {
        let now = now_secs();
        let c = self.conn.lock().unwrap();
        let res: rusqlite::Result<String> = c.query_row(
            "SELECT entries_json FROM log_msg_buckets WHERE url=?1 AND bucket_start=?2 AND bucket_end=?3 AND cached_at>=?4",
            params![url, start, end, now - max_age_secs],
            |r| r.get(0),
        );
        res.ok().and_then(|s| serde_json::from_str(&s).ok())
    }

    pub fn put_log_msg_bucket(&self, url: &str, start: i64, end: i64, entries: &serde_json::Value) {
        if let Ok(txt) = serde_json::to_string(entries) {
            let c = self.conn.lock().unwrap();
            let _ = c.execute(
                "INSERT OR REPLACE INTO log_msg_buckets(url, bucket_start, bucket_end, entries_json, cached_at) VALUES(?1,?2,?3,?4,?5)",
                params![url, start, end, txt, now_secs()],
            );
        }
    }

    pub fn record_path_blob(&self, url: &str, rev: i64, fetched_rev: i64, committed_rev: i64, kind: i32, size: i64, blob_key: &str) {
        let c = self.conn.lock().unwrap();
        let _ = c.execute(
            "INSERT OR REPLACE INTO path_rev(url, rev, fetched_rev, committed_rev, kind, size, blob_key) VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![url, rev, fetched_rev, committed_rev, kind, size, blob_key],
        );
    }

    /// Batch-record downloaded blobs in `path_rev` inside a single SQLite transaction.
    pub fn record_paths_batch(&self, rows: &[(String, i64, i64, i64, i32, i64, String)]) {
        if rows.is_empty() {
            return;
        }
        let mut c = self.conn.lock().unwrap();
        let run = |c: &mut Connection| -> rusqlite::Result<()> {
            let tx = c.transaction()?;
            {
                let mut stmt = tx.prepare_cached(
                    "INSERT OR REPLACE INTO path_rev(url, rev, fetched_rev, committed_rev, kind, size, blob_key) VALUES(?1,?2,?3,?4,?5,?6,?7)",
                )?;
                for r in rows {
                    stmt.execute(params![&r.0, r.1, r.2, r.3, r.4, r.5, &r.6])?;
                }
            }
            tx.commit()
        };
        let _ = run(&mut c);
    }

    pub fn get_dir_cache_exact(&self, url: &str, rev: i64) -> Option<serde_json::Value> {
        let c = self.conn.lock().unwrap();
        let s: rusqlite::Result<String> = c.query_row(
            "SELECT entries_json FROM rt_dir_cache WHERE url=?1 AND rev=?2",
            params![url, rev],
            |r| r.get(0),
        );
        s.ok().and_then(|txt| serde_json::from_str(&txt).ok())
    }

    pub fn get_dir_cache_latest(&self, url: &str, max_rev: i64) -> Option<(i64, serde_json::Value)> {
        let c = self.conn.lock().unwrap();
        let r: rusqlite::Result<(i64, String)> = c.query_row(
            "SELECT rev, entries_json FROM rt_dir_cache WHERE url=?1 AND rev<=?2 ORDER BY rev DESC LIMIT 1",
            params![url, max_rev],
            |r| Ok((r.get(0)?, r.get(1)?)),
        );
        r.ok().and_then(|(rev, txt)| serde_json::from_str(&txt).ok().map(|v| (rev, v)))
    }

    pub fn put_dir_cache_batch(&self, items: &[(String, i64, serde_json::Value)]) {
        if items.is_empty() {
            return;
        }
        let mut c = self.conn.lock().unwrap();
        let run = |c: &mut Connection| -> rusqlite::Result<()> {
            let tx = c.transaction()?;
            {
                let mut stmt = tx.prepare_cached(
                    "INSERT OR REPLACE INTO rt_dir_cache(url, rev, entries_json, cached_at) VALUES(?1,?2,?3,?4)",
                )?;
                let now = now_secs();
                for (u, rev, v) in items {
                    if let Ok(s) = serde_json::to_string(v) {
                        stmt.execute(params![u, rev, s, now])?;
                    }
                }
            }
            tx.commit()
        };
        let _ = run(&mut c);
    }

    pub fn lookup_path_blob(&self, url: &str, rev: i64) -> Option<(i64, i64, i64, String)> {
        let c = self.conn.lock().unwrap();
        let mut stmt = c.prepare_cached("SELECT committed_rev, kind, size, blob_key FROM path_rev WHERE url=?1 AND rev=?2").ok()?;
        stmt.query_row(params![url, rev], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
            ))
        })
        .ok()
    }

    pub fn clear_caches(&self) -> Result<(), String> {
        {
            let c = self.conn.lock().unwrap();
            c.execute("DELETE FROM path_rev", []).map_err(|e| e.to_string())?;
            c.execute("DELETE FROM wc_changes", []).map_err(|e| e.to_string())?;
            c.execute("DELETE FROM wc_change_state", []).map_err(|e| e.to_string())?;
            c.execute("DELETE FROM wc_nodes", []).map_err(|e| e.to_string())?;
            c.execute("DELETE FROM wc_meta", []).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}

pub fn wc_db_uri(wc_db: &Path) -> String {
    crate::review::path_to_file_url(wc_db) + "?mode=ro&immutable=1"
}
