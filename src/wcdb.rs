use crate::cache::{wc_db_uri, CacheManager};
use rusqlite::{params, Connection};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct WcInfo {
    pub wc_db: PathBuf,
    pub wc_root: PathBuf,
    pub wc_url: String,
    pub repos_root: String,
    pub base_rev: i64,
}

pub struct WcFileRow {
    pub local_relpath: String,
    pub repos_path: String,
    pub sha1_hex: String,
    pub size: i64,
    pub mtime_micros: i64,
}

pub struct LocalWcIndex {
    pub cache: Arc<CacheManager>,
    pub extra_roots: Vec<PathBuf>,
    pub wcs: Mutex<Vec<WcInfo>>,
    conns: Mutex<HashMap<PathBuf, Arc<Mutex<Connection>>>>,
}

impl LocalWcIndex {
    pub fn new(cache: Arc<CacheManager>) -> Self {
        let data_dir = cache.data_dir.clone();
        Self::with_extra_roots(cache, crate::config::load_config(&data_dir).wc_search_roots)
    }

    pub fn with_extra_roots(cache: Arc<CacheManager>, extra_roots: Vec<PathBuf>) -> Self {
        Self {
            cache,
            extra_roots,
            wcs: Mutex::new(Vec::new()),
            conns: Mutex::new(HashMap::new()),
        }
    }

    pub fn discover(&self, roots: &[PathBuf]) -> usize {
        let mut found: HashMap<String, WcInfo> = HashMap::new();

        let default_roots: Vec<PathBuf> = if roots.is_empty() {
            let mut v: Vec<PathBuf> = Vec::new();
            for r in &self.extra_roots {
                v.push(r.clone());
            }
            if let Ok(env_roots) = std::env::var("SVNAGENT_WC_ROOTS") {
                let sep = if cfg!(windows) { ';' } else { ':' };
                for p in env_roots.split([sep, ',']) {
                    let t = p.trim();
                    if !t.is_empty() {
                        v.push(PathBuf::from(t));
                    }
                }
            }
            if v.is_empty() {
                // Fallback: scan common dev roots (User home, drive root workspace dirs) shallowly for .svn/wc.db
                if let Some(home) = std::env::var("USERPROFILE").ok().or_else(|| std::env::var("HOME").ok()) {
                    let h = PathBuf::from(home);
                    for sub in ["work", "code", "projects", "svn", "src", "Desktop"] {
                        let cand = h.join(sub);
                        if cand.is_dir() {
                            v.push(cand);
                        }
                    }
                }
            }
            v
        } else {
            roots.to_vec()
        };

        let mut visited = HashSet::new();
        for r in &default_roots {
            self.inspect_candidate(r, &mut visited, &mut found);
        }

        let mut wcs_lock = self.wcs.lock().unwrap();
        wcs_lock.clear();
        wcs_lock.extend(found.into_values());
        wcs_lock.sort_by(|a, b| b.wc_url.len().cmp(&a.wc_url.len()));
        wcs_lock.len()
    }

    fn scan_shallow(&self, dir: &Path, depth_left: usize, visited: &mut HashSet<PathBuf>, found: &mut HashMap<String, WcInfo>) {
        if depth_left == 0 {
            return;
        }
        let rd = match std::fs::read_dir(dir) {
            Ok(r) => r,
            Err(_) => return,
        };
        for ent in rd.flatten() {
            let p = ent.path();
            if !p.is_dir() {
                continue;
            }
            let name = ent.file_name().to_string_lossy().to_string();
            if name == ".svn" {
                let wc_db = p.join("wc.db");
                if wc_db.is_file() && visited.insert(wc_db.clone()) {
                    if let Some(info) = self.read_wc_info(&wc_db, dir) {
                        found.entry(info.wc_url.clone()).or_insert(info);
                    }
                }
            } else if name != ".git" && name != "node_modules" && !name.ends_with(".local") {
                self.scan_shallow(&p, depth_left - 1, visited, found);
            }
        }
    }

    fn inspect_candidate(&self, dir: &Path, visited: &mut HashSet<PathBuf>, found: &mut HashMap<String, WcInfo>) {
        let mut cur = Some(dir);
        while let Some(d) = cur {
            let wc_db = d.join(".svn").join("wc.db");
            if wc_db.is_file() && visited.insert(wc_db.clone()) {
                if let Some(info) = self.read_wc_info(&wc_db, d) {
                    found.entry(info.wc_url.clone()).or_insert(info);
                }
            }
            cur = d.parent();
        }
        self.scan_shallow(dir, 4, visited, found);
    }

    fn read_wc_info(&self, wc_db: &Path, wc_root: &Path) -> Option<WcInfo> {
        let conn_arc = self.get_conn(wc_db).ok()?;
        let conn = conn_arc.lock().unwrap();
        let repos_path: String = conn
            .query_row("SELECT repos_path FROM NODES WHERE local_relpath='' AND op_depth=0 LIMIT 1", [], |r| r.get(0))
            .ok()?;
        let base_rev: i64 = conn
            .query_row("SELECT revision FROM NODES WHERE local_relpath='' AND op_depth=0 LIMIT 1", [], |r| r.get(0))
            .unwrap_or(0);
        let repo_root: String = conn
            .query_row("SELECT root FROM REPOSITORY LIMIT 1", [], |r| r.get(0))
            .ok()?;
        let wc_url = format!("{}/{}", repo_root.trim_end_matches('/'), repos_path.trim_start_matches('/'));
        Some(WcInfo {
            wc_db: wc_db.to_path_buf(),
            wc_root: wc_root.to_path_buf(),
            wc_url: wc_url.trim_end_matches('/').to_string(),
            repos_root: repo_root.trim_end_matches('/').to_string(),
            base_rev,
        })
    }

    pub fn get_conn(&self, wc_db: &Path) -> Result<Arc<Mutex<Connection>>, String> {
        {
            let map = self.conns.lock().unwrap();
            if let Some(c) = map.get(wc_db) {
                return Ok(c.clone());
            }
        }
        let uri = wc_db_uri(wc_db);
        let conn = Connection::open_with_flags(
            &uri,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                | rusqlite::OpenFlags::SQLITE_OPEN_URI
                | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| format!("open wc.db read-only {} failed: {}", wc_db.display(), e))?;
        conn.busy_timeout(std::time::Duration::from_millis(100)).ok();
        let arc = Arc::new(Mutex::new(conn));
        self.conns.lock().unwrap().insert(wc_db.to_path_buf(), arc.clone());
        Ok(arc)
    }

    pub fn list_wcs(&self) -> Vec<WcInfo> {
        self.wcs.lock().unwrap().clone()
    }

    pub fn find_covering_wc(&self, target_url: &str) -> Option<WcInfo> {
        let t = target_url.trim_end_matches('/');
        let wcs = self.wcs.lock().unwrap();
        for wc in wcs.iter() {
            if t == wc.wc_url || t.starts_with(&(wc.wc_url.clone() + "/")) {
                return Some(wc.clone());
            }
        }
        None
    }

    pub fn query_file(&self, wc: &WcInfo, rel_to_wc: &str) -> Option<WcFileRow> {
        let conn_arc = self.get_conn(&wc.wc_db).ok()?;
        let conn = conn_arc.lock().unwrap();
        conn.query_row(
            "SELECT local_relpath, repos_path, checksum, translated_size, last_mod_time \
             FROM NODES WHERE local_relpath=?1 AND op_depth=0 AND presence='normal' AND kind='file' \
             AND NOT EXISTS (SELECT 1 FROM ACTUAL_NODE a WHERE a.local_relpath=?1) \
             AND NOT EXISTS (SELECT 1 FROM NODES x WHERE x.op_depth>0 AND x.local_relpath=?1) LIMIT 1",
            params![rel_to_wc],
            |r| {
                let sum: String = r.get::<_, Option<String>>(2)?.unwrap_or_default();
                Ok(WcFileRow {
                    local_relpath: r.get(0)?,
                    repos_path: r.get(1)?,
                    sha1_hex: sum.strip_prefix("$sha1$").unwrap_or(&sum).to_string(),
                    size: r.get::<_, Option<i64>>(3)?.unwrap_or(-1),
                    mtime_micros: r.get::<_, Option<i64>>(4)?.unwrap_or(0),
                })
            },
        )
        .ok()
    }

    pub fn query_dir_entries(&self, wc: &WcInfo, dir_rel_to_wc: &str) -> Result<Vec<(String, i32, i64, i64)>, String> {
        let conn_arc = self.get_conn(&wc.wc_db).map_err(|e| e.to_string())?;
        let conn = conn_arc.lock().unwrap();
        let parent = if dir_rel_to_wc.is_empty() { "" } else { dir_rel_to_wc };
        let mut stmt = conn
            .prepare(
                "SELECT local_relpath, kind, translated_size, changed_revision FROM NODES \
                 WHERE op_depth=0 AND presence='normal' AND (local_relpath=?1 OR local_relpath LIKE ?2) \
                 AND (length(local_relpath) - length(replace(local_relpath, '/', ''))) = ?3 \
                 AND local_relpath != ''",
            )
            .map_err(|e| e.to_string())?;
        let want_slashes = if parent.is_empty() { 0 } else { parent.matches('/').count() + 1 };
        let prefix = if parent.is_empty() { "%".to_string() } else { format!("{}/%", parent) };
        let rows = stmt
            .query_map(params![parent, prefix, want_slashes as i64], |r| {
                let rel: String = r.get(0)?;
                let kind_s: String = r.get(1)?;
                let size: i64 = r.get::<_, Option<i64>>(2)?.unwrap_or(-1);
                let rev: i64 = r.get(3)?;
                Ok((rel, kind_s, size, rev))
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for r in rows.flatten() {
            let (rel, ks, sz, rev) = r;
            let name = rel.rsplit('/').next().unwrap_or(&rel).to_string();
            let k = if ks == "file" { 1 } else { 2 };
            out.push((name, k, sz, rev));
        }
        Ok(out)
    }

    pub fn ensure_loaded(&self, roots: &[PathBuf]) -> usize {
        if !roots.is_empty() {
            return self.discover(roots);
        }
        // Already loaded in memory?
        {
            let w = self.wcs.lock().unwrap();
            if !w.is_empty() {
                return w.len();
            }
        }
        let cache_file = self.cache.data_dir.join("wcs_cache.json");
        if let Ok(meta) = std::fs::metadata(&cache_file) {
            if let Ok(mtime) = meta.modified() {
                let age = std::time::SystemTime::now().duration_since(mtime).map(|d| d.as_secs()).unwrap_or(999999);
                if age < 3600 {
                    if let Ok(txt) = std::fs::read_to_string(&cache_file) {
                        if let Ok(list) = serde_json::from_str::<Vec<WcInfo>>(&txt) {
                            let mut wl = self.wcs.lock().unwrap();
                            if wl.is_empty() {
                                *wl = list;
                            }
                            return wl.len();
                        }
                    }
                }
            }
        }
        let n = self.discover(&[]);
        let snapshot = self.wcs.lock().unwrap().clone();
        if let Ok(txt) = serde_json::to_string(&snapshot) {
            let _ = std::fs::write(&cache_file, txt);
        }
        n
    }
}
