use crate::cache::{default_data_dir, CacheManager};
use crate::ffi::{
    blame, diff_change, diff_strings, diff_summarize, diff_urls,
    CommitOp, RawSession, SvnContext,
};
use crate::wcdb::{LocalWcIndex, WcInfo};
use serde_json::{json, Value};
use sha1::{Digest, Sha1};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, TryLockError};
use std::time::Instant;

const POOL_SIZE_PER_ROOT: usize = 16;
const MAX_POOL_ROOTS: usize = 64;

pub struct SvnEngine {
    pub ctx: Arc<SvnContext>,
    pub cache: Arc<CacheManager>,
    pub wc_index: Arc<LocalWcIndex>,
    pub config: crate::config::AgentConfig,
    pub repo_root: String,
    pub sparse_wc_root: PathBuf,
    sessions: Mutex<HashMap<String, Vec<Arc<Mutex<RawSession>>>>>,
    pub roots_cache: Mutex<Vec<(String, String)>>,
    head_cache: Mutex<HashMap<String, (i64, Instant)>>,
    wc_change_filters: Mutex<HashMap<String, WcChangeFilter>>,
    pub stats: Mutex<EngineStats>,
}

pub struct WcChangeFilter {
    pub base_rev: i64,
    pub synced_head: i64,
    pub changed_paths: HashSet<String>,
    pub changed_dirs: HashSet<String>,
}

#[derive(Default, Clone, Debug)]
pub struct EngineStats {
    pub cat_requests: u64,
    pub cat_cache_hits: u64,
    pub cat_wc_hits: u64,
    pub cat_network_fetches: u64,
    pub dir_cache_hits: u64,
    pub dir_network_fetches: u64,
}

impl SvnEngine {
    pub fn new(repo_root: Option<String>, data_dir: Option<PathBuf>) -> Result<Arc<Self>, String> {
        let data_dir = data_dir.unwrap_or_else(default_data_dir);
        let cache = Arc::new(CacheManager::open(data_dir.clone())?);
        let sparse_wc_root = data_dir.join("sparse_wc");
        std::fs::create_dir_all(&sparse_wc_root).map_err(|e| e.to_string())?;
        let ctx = Arc::new(SvnContext::new()?);
        let wc_index = Arc::new(LocalWcIndex::new(cache.clone()));
        let cfg = crate::config::load_config(&data_dir);
        let root = repo_root.or_else(|| cfg.repo_root.clone()).unwrap_or_default();
        // Do NOT assume `--repo-root` equals the SVN repository root (`repos_root`).
        // `--repo-root` is only an anchor URL (it may be a deep subdirectory or a not-yet-created path).
        // Treating a subdirectory as `repos_root` corrupts `^/`-relative paths and authz ancestor probing.
        // `roots_cache` entries are only populated once `repos_root()` (svn_ra_get_repos_root2) is confirmed.
        let known_roots: Vec<(String, String)> = Vec::new();
        Ok(Arc::new(Self {
            ctx,
            cache,
            wc_index,
            config: cfg,
            repo_root: root.trim_end_matches('/').to_string(),
            sparse_wc_root,
            sessions: Mutex::new(HashMap::new()),
            roots_cache: Mutex::new(known_roots),
            head_cache: Mutex::new(HashMap::new()),
            wc_change_filters: Mutex::new(HashMap::new()),
            stats: Mutex::new(EngineStats::default()),
        }))
    }

    pub fn head_rev(&self, refresh: bool) -> Result<i64, String> {
        let anchor = if !self.repo_root.is_empty() { self.repo_root.clone() } else { self.config.default_url.clone().unwrap_or_default() };
        if anchor.is_empty() {
            return Err("no repository URL configured; pass a full SVN URL or set repo_root / SVNAGENT_REPO_ROOT".into());
        }
        self.head_rev_for(&anchor, refresh)
    }

    pub fn head_rev_for(&self, target_url: &str, refresh: bool) -> Result<i64, String> {
        let url = self.normalize_url(target_url);
        let anchor = if url.contains("://") { url.clone() } else { self.root_for_url(target_url) };
        let cache_key = self.root_for_url(&url);
        if !refresh {
            let hc = self.head_cache.lock().unwrap();
            if let Some((rev, ts)) = hc.get(&cache_key) {
                if ts.elapsed().as_secs() < 3 {
                    return Ok(*rev);
                }
            }
        }
        let rev = self.with_session_at(&anchor, |s| s.latest_rev())?;
        self.head_cache.lock().unwrap().insert(cache_key, (rev, Instant::now()));
        Ok(rev)
    }

    /// Find the longest known repository root URL that is a prefix of `url` (0 network).
    pub fn cached_root_for(&self, url: &str) -> Option<String> {
        let rc = self.roots_cache.lock().unwrap();
        let mut best: Option<String> = None;
        for (k, v) in rc.iter() {
            if url == k || url.starts_with(&format!("{}/", k.trim_end_matches('/'))) {
                if best.as_ref().map(|b| k.len() > b.len()).unwrap_or(true) {
                    best = Some(v.clone());
                }
            }
        }
        best
    }

    /// Resolve repository root URL for any remote URL, caching origin -> repos_root for fast subsequent lookups.
    pub fn root_for_url(&self, url: &str) -> String {
        if url.is_empty() {
            return self.repo_root.clone();
        }
        if url.contains("://") {
            if let Some(r) = self.cached_root_for(url) {
                return r;
            }
            if let Ok(s) = self.ctx.open_session(url) {
                if let Ok(root) = s.repos_root() {
                    let r = root.trim_end_matches('/').to_string();
                    if !r.is_empty() {
                        self.roots_cache.lock().unwrap().push((r.clone(), r.clone()));
                        return r;
                    }
                }
            }
        }
        if !self.repo_root.is_empty() {
            return self.repo_root.clone();
        }
        url.trim_end_matches('/').to_string()
    }

    pub fn normalize_url(&self, input: &str) -> String {
        let s = input.trim();
        if s.contains("://") {
            return crate::ffi::canonicalize_uri(s).trim_end_matches('/').to_string();
        }
        if !self.repo_root.is_empty() {
            if s.starts_with("^/") {
                return format!("{}{}", self.repo_root, &s[1..]).trim_end_matches('/').to_string();
            }
            if s.starts_with('/') {
                return format!("{}{}", self.repo_root, s).trim_end_matches('/').to_string();
            }
            return format!("{}/{}", self.repo_root, s).trim_end_matches('/').to_string();
        }
        s.to_string()
    }

    /// Run closure with a pooled RA session (parallel multi-slot pool keyed by repository root).
    /// Concurrent callers borrow distinct slots via `try_lock` so network round-trips overlap
    /// instead of serializing on a single session mutex.
    pub(crate) fn with_session_at<T, F>(&self, session_url: &str, f: F) -> Result<T, String>
    where
        F: FnOnce(&RawSession) -> Result<T, String>,
    {
        let full = self.normalize_url(session_url);
        let root = self.root_for_url(&full);
        let key = if root.is_empty() { full.clone() } else { root.clone() };
        let arc = self.borrow_session_slot(&key)?;
        let guard = arc.lock().unwrap();
        let want = if root.is_empty() { full.trim_end_matches('/') } else { root.trim_end_matches('/') };
        let cur = guard.get_url()?;
        if cur.trim_end_matches('/') != want && !want.is_empty() {
            guard.reparent(want)?;
        }
        f(&guard)
    }

    /// Borrow a parallel pooled session reparented to `target_url` itself.
    /// Useful for `log` (pass `""` path) on servers where repository root is authz-restricted,
    /// while all sibling/descendant subtrees remain accessible relative to this anchor.
    pub(crate) fn with_session_anchored<T, F>(&self, target_url: &str, f: F) -> Result<T, String>
    where
        F: FnOnce(&RawSession) -> Result<T, String>,
    {
        let full = self.normalize_url(target_url);
        // Pool by the anchor URL itself, NOT by root_for_url(full):
        // `full` may be a not-yet-created directory (e.g. committing into a new subfolder) or
        // engine.repo_root may point to a directory that does not exist yet; borrowing from that
        // pool would try open_session on a non-existent URL and fail before probing real ancestors.
        let key = format!("{}|anchor", full);
        let arc = self.borrow_session_slot(&key)?;
        let guard = arc.lock().unwrap();
        let want = full.trim_end_matches('/');
        let cur = guard.get_url()?;
        if cur.trim_end_matches('/') != want && !want.is_empty() {
            guard.reparent(want)?;
        }
        f(&guard)
    }

    /// Borrow a parallel session slot exclusively (held by caller without locking again) and pass a fresh
    /// working `RawSession` to closure. Best for high-throughput worker loops that issue many sequential calls.
    pub(crate) fn with_pooled_raw_session<T, F>(&self, open_at: &str, f: F) -> Result<T, String>
    where
        F: FnOnce(&RawSession) -> Result<T, String>,
    {
        let key = format!("{}|stream", open_at.trim_end_matches('/'));
        let arc = self.borrow_session_slot(&key)?;
        let guard = arc.lock().unwrap();
        f(&guard)
    }

    /// Borrow a pooled session under a dedicated pool namespace (`pool_key`) anchored at `base_url`,
    /// so high-concurrency workers can reuse session-relative paths without interfering with root sessions
    /// or paying a reparent round-trip on every request.
    pub(crate) fn with_grep_pooled_session<T, F>(&self, pool_key: &str, base_url: &str, f: F) -> Result<T, String>
    where
        F: FnOnce(&RawSession) -> Result<T, String>,
    {
        let arc = self.borrow_session_slot(pool_key)?;
        let guard = arc.lock().unwrap();
        if guard.get_url().map(|u| u.trim_end_matches('/') != base_url.trim_end_matches('/')).unwrap_or(true) {
            guard.reparent(base_url)?;
        }
        f(&guard)
    }

    /// Borrow a dedicated pooled session slot held by the current thread for an entire batch loop
    /// (zero per-file mutex contention, zero URL re-check round-trips).
    pub(crate) fn with_exclusive_thread_session<T, F>(&self, pool_key: &str, base_url: &str, f: F) -> Result<T, String>
    where
        F: FnOnce(&RawSession) -> Result<T, String>,
    {
        let arc = self.borrow_session_slot(pool_key)?;
        let guard = arc.lock().unwrap();
        if guard.get_url().map(|u| u.trim_end_matches('/') != base_url.trim_end_matches('/')).unwrap_or(true) {
            guard.reparent(base_url)?;
        }
        f(&guard)
    }

    pub(crate) fn lease_pool_slot(&self, pool_key: &str) -> Result<std::sync::Arc<Mutex<RawSession>>, String> {
        self.borrow_session_slot(pool_key)
    }

    fn borrow_session_slot(&self, key: &str) -> Result<Arc<Mutex<RawSession>>, String> {
        let key = key.to_string();
        let mut picked: Option<Arc<Mutex<RawSession>>> = None;
        let (slots_len, slots_snapshot) = {
            let map = self.sessions.lock().unwrap();
            match map.get(&key) {
                Some(slots) => {
                    for s in slots {
                        if let Ok(g) = s.try_lock() {
                            drop(g);
                            picked = Some(s.clone());
                            break;
                        }
                    }
                    (slots.len(), slots.clone())
                }
                None => (0, Vec::new()),
            }
        };

        let arc = if let Some(a) = picked {
            a
        } else if slots_len < POOL_SIZE_PER_ROOT {
            let base_open_key = key.split('|').next().unwrap_or(&key);
            // Only treat the prefix as an open URL if it looks like a real URL (or non-empty path/relative target);
            // custom pool namespace keys must always contain `|` separating `<open_url>|<namespace>`.
            let open_at = if !base_open_key.is_empty() { base_open_key.to_string() } else { return Err(format!("invalid session pool key '{}'", key)); };
            match self.ctx.open_session(&open_at) {
                Ok(s) => {
                    let arc = Arc::new(Mutex::new(s));
                    let mut map = self.sessions.lock().unwrap();
                    if map.len() > MAX_POOL_ROOTS && !map.contains_key(&key) {
                        // Remove an unused pool namespace that has no active lock holders first.
                        let victim = map.iter()
                            .find(|(k, slots)| k.as_str() != key.as_str() && slots.iter().all(|s| s.try_lock().is_ok()))
                            .map(|(k, _)| k.clone());
                        if let Some(k0) = victim {
                            map.remove(&k0);
                        }
                    }
                    map.entry(key.clone()).or_default().push(arc.clone());
                    arc
                }
                Err(e) => {
                    if let Some(existing) = slots_snapshot.first() {
                        existing.clone()
                    } else {
                        return Err(e);
                    }
                }
            }
        } else {
            let mut got = None;
            for _ in 0..400 {
                for s in &slots_snapshot {
                    match s.try_lock() {
                        Ok(g) => {
                            drop(g);
                            got = Some(s.clone());
                            break;
                        }
                        Err(TryLockError::WouldBlock) => continue,
                        Err(TryLockError::Poisoned(_)) => break,
                    }
                }
                if got.is_some() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            match got.or_else(|| slots_snapshot.first().cloned()) {
                Some(s) => s,
                None => return Err(format!("no available session for {}", key)),
            }
        };
        Ok(arc)
    }

    fn with_read_session<T, F>(&self, target_url: &str, f: F) -> Result<T, String>
    where
        F: FnOnce(&RawSession) -> Result<T, String>,
    {
        self.with_session_at(target_url, f)
    }

    pub(crate) fn rel_to_repo(&self, target: &str) -> (String, String) {
        let url = self.normalize_url(target);
        let root = self.root_for_url(&url);
        let rel = if root.is_empty() || url == root {
            String::new()
        } else if let Some(stripped) = url.strip_prefix(&(root.trim_end_matches('/').to_string() + "/")) {
            stripped.to_string()
        } else {
            String::new()
        };
        (url, rel)
    }

    // ---------------- READ: info / ls / cat / log / proplist / diff / blame ----------------

    pub fn info(&self, target: &str, rev: i64) -> Result<Value, String> {
        let (url, _rel) = self.rel_to_repo(target);
        let r = self.with_read_session(&url, |s| s.stat(&url, rev))?;
        Ok(json!({
            "url": url,
            "repo_root": self.repo_root,
            "rev_requested": rev,
            "stat": r,
        }))
    }

    pub fn ls(&self, target: &str, rev: i64) -> Result<Value, String> {
        let (url, _rel) = self.rel_to_repo(target);
        // get_dir2 with rev=-1 (HEAD) returns fetched_rev directly in the same request — no separate HEAD RTT.
        self.stats.lock().unwrap().dir_network_fetches += 1;
        let resp = self.with_session_at(&url, |s| s.get_dir(&url, rev))?;
        Ok(Self::format_dir_response(&url, rev, &resp, "remote_ra"))
    }

    fn format_dir_response(url: &str, rev: i64, resp: &Value, source: &str) -> Value {
        let mut list = Vec::new();
        if let Some(entries) = resp.get("entries").and_then(|e| e.as_object()) {
            for (name, info) in entries {
                let kind = info.get("kind").and_then(|k| k.as_i64()).unwrap_or(0);
                list.push(json!({
                    "name": name,
                    "kind": if kind == 1 { "file" } else if kind == 2 { "dir" } else { "unknown" },
                    "size": info.get("size").and_then(|v| v.as_i64()).unwrap_or(-1),
                    "changed_rev": info.get("changed_rev").and_then(|v| v.as_i64()).unwrap_or(-1),
                    "author": info.get("author").and_then(|v| v.as_str()).unwrap_or(""),
                }));
            }
        }
        list.sort_by(|a, b| {
            let ka = a.get("kind").and_then(|v| v.as_str()).unwrap_or("");
            let kb = b.get("kind").and_then(|v| v.as_str()).unwrap_or("");
            if ka != kb {
                return if ka == "dir" { std::cmp::Ordering::Less } else { std::cmp::Ordering::Greater };
            }
            a.get("name").and_then(|v| v.as_str()).unwrap_or("").cmp(b.get("name").and_then(|v| v.as_str()).unwrap_or(""))
        });
        let fetched_rev = resp.get("fetched_rev").and_then(|v| v.as_i64()).unwrap_or(rev);
        json!({ "url": url, "rev": fetched_rev, "source": source, "count": list.len(), "entries": list })
    }

    fn ls_from_wc_with_filter(&self, wc: &WcInfo, target_url: &str, head_rev: i64) -> Result<Value, String> {
        self.ensure_wc_change_filter(wc, head_rev)?;
        let filters = self.wc_change_filters.lock().unwrap();
        let filt = filters.get(&wc.wc_url).ok_or("no filter")?;
        let rel_wc = target_url.strip_prefix(&(wc.wc_url.clone() + "/")).unwrap_or("").to_string();
        let wc_repo_prefix = wc.wc_url.trim_start_matches(&(self.repo_root.clone() + "/")).trim_end_matches('/').to_string();
        let target_repo_rel = if rel_wc.is_empty() {
            wc_repo_prefix.clone()
        } else if wc_repo_prefix.is_empty() {
            rel_wc.clone()
        } else {
            format!("{}/{}", wc_repo_prefix, rel_wc)
        };
        if filt.changed_dirs.contains(&target_repo_rel) {
            return Err("dir changed in delta".into());
        }
        let raw = self.wc_index.query_dir_entries(wc, &rel_wc)?;
        if raw.is_empty() {
            return Err("empty wc listing".into());
        }
        let mut list = Vec::new();
        for (name, kind_i, size, ch_rev) in raw {
            let child_repo_rel = if target_repo_rel.is_empty() { name.clone() } else { format!("{}/{}", target_repo_rel, name) };
            if filt.changed_paths.contains(&child_repo_rel) {
                return Err("child changed in delta".into());
            }
            list.push(json!({
                "name": name,
                "kind": if kind_i == 2 { "file" } else { "dir" }, // wcdb stores 2 for file, converted below
                "size": size,
                "changed_rev": ch_rev,
            }));
        }
        list.sort_by(|a, b| a.get("name").and_then(|v| v.as_str()).unwrap_or("").cmp(b.get("name").and_then(|v| v.as_str()).unwrap_or("")));
        Ok(json!({
            "url": target_url,
            "rev": head_rev,
            "source": "local_wc_plus_delta_filter",
            "count": list.len(),
            "entries": list
        }))
    }

    fn ensure_wc_change_filter(&self, wc: &WcInfo, head_rev: i64) -> Result<(), String> {
        {
            let filters = self.wc_change_filters.lock().unwrap();
            if let Some(f) = filters.get(&wc.wc_url) {
                if f.base_rev == wc.base_rev && f.synced_head >= head_rev && (head_rev - f.synced_head) < 2000 {
                    return Ok(());
                }
            }
        }
        let sess = self.ctx.open_session(&wc.wc_url)?;
        let entries = sess.log("", head_rev, wc.base_rev + 1, 0, true)?;
        let mut changed_paths = HashSet::new();
        let mut changed_dirs = HashSet::new();
        let wc_repo_prefix = wc.wc_url.trim_start_matches(&(self.repo_root.clone() + "/")).to_string();
        if let Some(arr) = entries.as_array() {
            for entry in arr {
                if let Some(paths) = entry.get("paths").and_then(|p| p.as_array()) {
                    for p in paths {
                        let purl_rel = p.get("path").and_then(|v| v.as_str()).unwrap_or("").trim_start_matches('/');
                        if purl_rel == wc_repo_prefix || purl_rel.starts_with(&(wc_repo_prefix.clone() + "/")) {
                            let kind = p.get("kind").and_then(|v| v.as_i64()).unwrap_or(0);
                            if kind == 2 {
                                changed_dirs.insert(purl_rel.to_string());
                            } else {
                                changed_paths.insert(purl_rel.to_string());
                            }
                        }
                    }
                }
            }
        }
        self.wc_change_filters.lock().unwrap().insert(
            wc.wc_url.clone(),
            WcChangeFilter { base_rev: wc.base_rev, synced_head: head_rev, changed_paths, changed_dirs },
        );
        Ok(())
    }

    pub fn cat(&self, target: &str, rev: i64) -> Result<(Vec<u8>, i64, Value, &'static str), String> {
        self.cat_inner(target, rev, true)
    }

    pub fn cat_inner(&self, target: &str, rev: i64, use_wc_cache: bool) -> Result<(Vec<u8>, i64, Value, &'static str), String> {
        self.stats.lock().unwrap().cat_requests += 1;
        let (url, _rel) = self.rel_to_repo(target);

        // 1. Explicit historical revision read: check local CAS cache first
        if rev >= 0 {
            if let Some((committed_rev, _kind, _size, blob_key)) = self.cache.lookup_path_blob(&url, rev) {
                if let Some(bytes) = self.cache.get_blob(&blob_key) {
                    self.stats.lock().unwrap().cat_cache_hits += 1;
                    return Ok((bytes, rev, json!({"cached": true, "committed_rev": committed_rev}), "cas_cached"));
                }
            }
        }

        // 2. Local WC exact base rev fast path (zero network if rev == wc.base_rev and sha1 verified)
        if use_wc_cache {
            if let Some(wc) = self.wc_index.find_covering_wc(&url) {
                let rel_wc = url.strip_prefix(&(wc.wc_url.clone() + "/")).unwrap_or("").to_string();
                if let Some(row) = self.wc_index.query_file(&wc, &rel_wc) {
                    let local_path = wc.wc_root.join(&row.local_relpath);
                    if let Ok(data) = std::fs::read(&local_path) {
                        let sha = format!("{:x}", Sha1::digest(&data));
                        if sha.eq_ignore_ascii_case(&row.sha1_hex) {
                            let bkey = self.cache.put_blob(&data);
                            // SHA1 matches pristine base checksum from wc.db -> this byte stream IS the exact pristine blob!
                            // Record under a synthetic negative key? No, record under wc.base_rev for URL!
                            self.cache.record_path_blob(&url, wc.base_rev, wc.base_rev, wc.base_rev, 2, data.len() as i64, &bkey);
                            if rev == wc.base_rev {
                                self.stats.lock().unwrap().cat_wc_hits += 1;
                                return Ok((data, rev, json!({"sha1": row.sha1_hex, "wc_base_rev": wc.base_rev}), "local_wc_verified"));
                            }
                        }
                    }
                }
            }
        }

        // 3. Remote RA: read file directly (svn_ra_get_file returns content + committed_rev in one request when rev is fixed,
        //    or when rev=-1 returns HEAD content with svn:entry:committed-rev header!). Zero extra round-trips.
        self.stats.lock().unwrap().cat_network_fetches += 1;
        let (bytes, meta) = self.with_session_at(&url, |s| s.get_file(&url, rev))?;
        let committed_rev = meta.get("committed_rev").and_then(|v| v.as_i64()).unwrap_or(rev);
        let fetched_rev = meta.get("fetched_rev").and_then(|v| v.as_i64()).unwrap_or(rev);
        let bkey = self.cache.put_blob(&bytes);
        // Store under committed_rev so any future read at rev=committed_rev hits local CAS without downloading bytes!
        self.cache.record_path_blob(&url, committed_rev, fetched_rev, committed_rev, 2, bytes.len() as i64, &bkey);
        self.cache.record_path_blob(&url, fetched_rev, fetched_rev, committed_rev, 2, bytes.len() as i64, &bkey);
        Ok((bytes, fetched_rev, meta, "remote_ra"))
    }

    pub fn cat_many(&self, targets: &[String], rev: i64, concurrency: usize) -> Vec<Value> {
        if targets.is_empty() {
            return Vec::new();
        }
        let _ = self.wc_index.ensure_loaded(&[]);
        let workers = concurrency.clamp(1, 32).min(targets.len());
        let mut pre_filled: Vec<Option<Value>> = (0..targets.len()).map(|_| None).collect();
        let mut network_tasks: Vec<(usize, &String)> = Vec::with_capacity(targets.len());

        for (i, t) in targets.iter().enumerate() {
            let (full_u, _rel) = self.rel_to_repo(t);
            // 1) CAS exact rev hit (for explicit rev queries or committed_rev queries)
            if rev >= 0 {
                if let Some((crev, _k, _sz, bkey)) = self.cache.lookup_path_blob(&full_u, rev) {
                    if let Some(bytes) = self.cache.get_blob(&bkey) {
                        pre_filled[i] = Some(json!({
                            "target": t, "ok": true, "rev": rev, "committed_rev": crev,
                            "size": bytes.len(), "source": "cas_cached", "ms": 0.0,
                            "content": String::from_utf8_lossy(&bytes),
                        }));
                        continue;
                    }
                }
            }
            // 2) Local WC verified working file when caller asks specifically for local WC base rev (zero network, 100% exact):
            if rev >= 0 {
                if let Some(wc) = self.wc_index.find_covering_wc(&full_u) {
                    if rev == wc.base_rev {
                        let rel_wc = full_u.strip_prefix(&(wc.wc_url.clone() + "/")).unwrap_or("");
                        if let Some(row) = self.wc_index.query_file(&wc, rel_wc) {
                            let local_p = wc.wc_root.join(&row.local_relpath);
                            if let Ok(data) = std::fs::read(&local_p) {
                                if format!("{:x}", Sha1::digest(&data)).eq_ignore_ascii_case(&row.sha1_hex) {
                                    pre_filled[i] = Some(json!({
                                        "target": t, "ok": true, "rev": rev, "committed_rev": rev,
                                        "size": data.len(), "source": "local_wc_verified", "ms": 0.0,
                                        "content": String::from_utf8_lossy(&data),
                                    }));
                                    continue;
                                }
                            }
                        }
                    }
                }
            }
            network_tasks.push((i, t));
        }

        if !network_tasks.is_empty() {
            std::thread::scope(|scope| {
                let mut handles = Vec::new();
                for w in 0..workers {
                    let my_tasks: Vec<(usize, String)> = network_tasks
                        .iter()
                        .enumerate()
                        .filter(|(pos, _)| pos % workers == w)
                        .map(|(_, (idx, s))| (*idx, (*s).clone()))
                        .collect();
                    handles.push(scope.spawn(move || {
                        let mut local = Vec::new();
                        for (idx, t) in my_tasks {
                            let t0 = Instant::now();
                            let full_u = self.normalize_url(&t);
                            let res: Result<(Vec<u8>, i64, Value, &'static str), String> =
                                self.with_session_at(&full_u, |s| s.get_file(&full_u, rev).map(|(b, m)| (b, rev, m, "remote_ra")));
                            match res {
                                Ok((bytes, eff_rev, meta, source)) => {
                                    let meta_fetched_rev = meta.get("fetched_rev").and_then(|v| v.as_i64()).unwrap_or(eff_rev);
                                    let committed_rev = meta.get("committed_rev").and_then(|v| v.as_i64()).unwrap_or(meta_fetched_rev);
                                    let bkey = self.cache.put_blob(&bytes);
                                    self.cache.record_path_blob(&full_u, committed_rev, meta_fetched_rev, committed_rev, 2, bytes.len() as i64, &bkey);
                                    self.cache.record_path_blob(&full_u, meta_fetched_rev, meta_fetched_rev, committed_rev, 2, bytes.len() as i64, &bkey);
                                    let text = String::from_utf8_lossy(&bytes).into_owned();
                                    local.push((idx, json!({
                                        "target": t, "ok": true, "rev": meta_fetched_rev,
                                        "committed_rev": committed_rev, "size": bytes.len(),
                                        "source": source,
                                        "ms": (t0.elapsed().as_secs_f64() * 100000.0).round() / 100.0,
                                        "content": text,
                                    })));
                                }
                                Err(e) => local.push((idx, json!({"target": t, "ok": false, "error": e}))),
                            }
                        }
                        local
                    }));
                }
                for h in handles {
                    if let Ok(l) = h.join() {
                        for (idx, v) in l {
                            if idx < pre_filled.len() {
                                pre_filled[idx] = Some(v);
                            }
                        }
                    }
                }
            });
        }
        pre_filled.into_iter().flatten().collect()
    }

    pub fn log(&self, target: &str, start_rev: i64, end_rev: i64, limit: i32, with_paths: bool) -> Result<Value, String> {
        let (url, _rel) = self.rel_to_repo(target);
        let start = if start_rev >= 0 { start_rev } else { self.head_rev_for(&url, false)? };
        let end = if end_rev >= 0 { end_rev } else { 1 };
        // Anchor session at target URL and pass "" (session root) — avoids E175013 on authz-restricted repo roots.
        self.with_session_anchored(&url, |s| s.log("", start, end, limit, with_paths))
    }

    pub fn log_messages(&self, target: &str, start_rev: i64, end_rev: i64, limit: i32) -> Result<Value, String> {
        let (url, _rel) = self.rel_to_repo(target);
        self.with_session_anchored(&url, |s| s.log_messages("", start_rev, end_rev, limit))
    }

    /// Resolve a local WC file/directory path to its corresponding remote URL by reading `wc.db` read-only.
    /// Used after `wc_local` / `sparse_wc` commits to anchor an RA session for `svn:log` verification.
    pub fn resolve_remote_url_for_local_path(&self, local_path: &std::path::Path) -> Option<String> {
        let abs = std::fs::canonicalize(local_path).unwrap_or_else(|_| local_path.to_path_buf());
        let mut cur = if abs.is_file() { abs.parent()?.to_path_buf() } else { abs.clone() };
        loop {
            let db_path = cur.join(".svn").join("wc.db");
            if db_path.is_file() {
                let conn_arc = self.wc_index.get_conn(&db_path).ok()?;
                let conn = conn_arc.lock().ok()?;
                let query_rel = abs.strip_prefix(&cur).ok()?.to_string_lossy().replace('\\', "/");
                let sql = "SELECT r.root, n.repos_path FROM NODES n JOIN REPOSITORY r ON n.repos_id = r.id WHERE n.local_relpath = ?1 AND n.op_depth = 0 LIMIT 1";
                let row: Result<(String, String), _> = conn.query_row(sql, rusqlite::params![query_rel], |r| Ok((r.get(0)?, r.get(1)?)));
                if let Ok((root, rpath)) = row {
                    let root_t = root.trim_end_matches('/');
                    let rpath_t = rpath.trim_start_matches('/');
                    return if rpath_t.is_empty() { Some(root_t.to_string()) } else { Some(format!("{}/{}", root_t, rpath_t)) };
                }
                // If `cur` itself is repo root dir or subdir and target wasn't committed at op_depth 0, try parent
                let parent_query = query_rel.rsplit_once('/').map(|x| x.0).unwrap_or("");
                let sql_dir = "SELECT r.root, n.repos_path FROM NODES n JOIN REPOSITORY r ON n.repos_id = r.id WHERE n.local_relpath = ?1 AND n.op_depth = 0 LIMIT 1";
                if let Ok((root, rpath)) = conn.query_row(sql_dir, rusqlite::params![parent_query], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))) {
                    let root_t = root.trim_end_matches('/');
                    let rpath_t = rpath.trim_start_matches('/');
                    return if rpath_t.is_empty() { Some(root_t.to_string()) } else { Some(format!("{}/{}", root_t, rpath_t)) };
                }
                return None;
            }
            if !cur.pop() {
                break;
            }
        }
        None
    }

    /// Read exact raw bytes of `svn:log` revprop for a revision (UTF-8, locale-independent).
    pub fn get_rev_log_bytes(&self, target_url: &str, rev: i64) -> Result<Option<Vec<u8>>, String> {
        if rev < 0 {
            return Err("revision (-r) must be >= 0".into());
        }
        let (url, _rel) = self.rel_to_repo(target_url);
        let anchor = if !url.is_empty() { url } else { self.resolve_repos_root_for(target_url) };
        self.with_session_anchored(&anchor, |s| s.rev_prop_get(rev, "svn:log"))
    }

    pub fn set_rev_log_bytes(&self, target_url: &str, rev: i64, new_log: &str, expected_old: Option<&[u8]>) -> Result<(), String> {
        if rev < 0 {
            return Err("revision (-r) must be >= 0".into());
        }
        crate::log_guard::validate_log_text(new_log)?;
        let norm = crate::log_guard::normalize_log_newlines(new_log);
        let (url, _rel) = self.rel_to_repo(target_url);
        let anchor = if !url.is_empty() { url } else { self.resolve_repos_root_for(target_url) };
        self.with_session_anchored(&anchor, |s| s.rev_prop_set(rev, "svn:log", Some(norm.as_bytes()), expected_old.map(Some)))
    }

    pub fn file_fingerprint(&self, target: &str, rev: i64) -> Result<Value, String> {
        let (url, _rel) = self.rel_to_repo(target);
        self.with_session_at(&url, |s| s.file_fingerprint(&url, rev))
    }

    pub fn proplist(&self, target: &str, rev: i64) -> Result<Value, String> {
        let (url, _rel) = self.rel_to_repo(target);
        self.with_session_at(&url, |s| s.proplist(&url, rev))
    }

    pub fn diff(&self, url1: &str, rev1: i64, url2: Option<&str>, rev2: i64, depth: i32, git: bool, ignore_props: bool) -> Result<String, String> {
        let u1 = self.normalize_url(url1);
        let u2 = url2.map(|u| self.normalize_url(u)).unwrap_or_else(|| u1.clone());

        let kind1 = self.file_kind_at(&u1, rev1)?;
        let kind2 = if url2.is_some() { self.file_kind_at(&u2, rev2)? } else { kind1 };
        let is_file1 = kind1 == Some(1);
        let is_file2 = kind2 == Some(1);

        if is_file1 || is_file2 {
            if !(is_file1 && is_file2) {
                let desc1 = match kind1 { None => "指定 revision 下不存在".to_string(), Some(1) => "文件".to_string(), _ => "目录".to_string() };
                let desc2 = match kind2 { None => "指定 revision 下不存在".to_string(), Some(1) => "文件".to_string(), _ => "目录".to_string() };
                return Err(format!(
                    "diff 两端节点类型不一致或某端不存在：{} ({}) vs {} ({})",
                    u1, desc1, u2, desc2
                ));
            }
            let b1 = if rev1 >= 0 { self.with_session_at(&u1, |s| s.get_file(&u1, rev1).map(|(b, _)| b)) } else { self.cat(&u1, -1).map(|(b, _, _, _)| b) }?;
            let b2 = if url2.is_some() {
                if rev2 >= 0 { self.with_session_at(&u2, |s| s.get_file(&u2, rev2).map(|(b, _)| b)) } else { self.cat(&u2, -1).map(|(b, _, _, _)| b) }?
            } else if rev2 >= 0 {
                self.with_session_at(&u2, |s| s.get_file(&u2, rev2).map(|(b, _)| b))?
            } else {
                self.cat(&u2, -1).map(|(b, _, _, _)| b)?
            };
            let la = format!("{}\t(revision {})", self.diff_label(&u1), if rev1 >= 0 { rev1.to_string() } else { "HEAD".into() });
            let lb = format!("{}\t(revision {})", self.diff_label(&u2), if rev2 >= 0 { rev2.to_string() } else { "HEAD".into() });
            let _ = git;
            return diff_strings(&b1, &b2, &la, &lb);
        }

        // Directory diff:
        // 1) libsvn `ignore_ancestry` MUST be TRUE when comparing two distinct URLs (different branches/dirs),
        //    otherwise cross-branch diffs degenerate into full-tree delete+add noise.
        // 2) libsvn `git_format=TRUE` combined with `ignore_ancestry=TRUE` has an upstream labeling/ancestry
        //    quirk that produces delete+add blocks for unchanged files; unified format (git=false) is exact.
        let ignore_anc = if u1 != u2 { Some(true) } else { Some(false) };
        let use_git = git && u1 == u2;
        diff_urls(&self.ctx, &u1, rev1, &u2, rev2, depth, use_git, ignore_props, ignore_anc)
    }

    pub(crate) fn file_kind_at(&self, url: &str, rev: i64) -> Result<Option<i64>, String> {
        self.with_session_at(url, |s| s.stat(url, rev)).map(|v| {
            let exists = v.get("exists").and_then(|x| x.as_bool()).unwrap_or(false);
            if exists {
                v.get("kind").and_then(|k| k.as_i64())
            } else {
                None
            }
        })
    }

    pub(crate) fn is_file_url(&self, url: &str, rev: i64) -> bool {
        self.file_kind_at(url, rev).ok().flatten() == Some(1)
    }

    fn diff_label(&self, url: &str) -> String {
        let root = self.root_for_url(url);
        if !root.is_empty() {
            if let Some(rel) = url.strip_prefix(&(root.trim_end_matches('/').to_string() + "/")) {
                return rel.to_string();
            }
        }
        url.to_string()
    }

    pub fn diff_c(&self, target: &str, rev: i64, depth: i32, git: bool) -> Result<String, String> {
        let url = self.normalize_url(target);
        diff_change(&self.ctx, &url, rev, depth, git)
    }

    pub fn blame(&self, target: &str, peg_rev: i64, start_rev: i64, end_rev: i64) -> Result<Value, String> {
        let url = self.normalize_url(target);
        blame(&self.ctx, &url, peg_rev, start_rev, end_rev)
    }

    // ---------------- EDIT: zero-checkout file modifications & atomic commits ----------------

    #[allow(clippy::too_many_arguments)]
    pub fn edit_remote(
        &self,
        target: &str,
        old_text: Option<&str>,
        new_text: &str,
        regex_pattern: Option<&str>,
        write_full: Option<&[u8]>,
        expected_rev: i64,
        dry_run: bool,
        log_msg: &str,
    ) -> Result<Value, String> {
        let (url, _rel) = self.rel_to_repo(target);
        let (current_bytes, eff_rev, meta, src) = self.cat_inner(&url, -1, false)?;
        let committed_rev = meta.get("committed_rev").and_then(|v| v.as_i64()).unwrap_or(eff_rev);
        let base_for_lock = if expected_rev >= 0 { expected_rev } else { committed_rev };
        if expected_rev >= 0 && committed_rev > expected_rev {
            return Err(format!(
                "Out-of-date conflict on {}: current committed_rev={} > your expected base rev={}. Re-read file before editing.",
                url, committed_rev, expected_rev
            ));
        }

        let new_bytes = if let Some(full) = write_full {
            full.to_vec()
        } else {
            let text = String::from_utf8(current_bytes.clone())
                .map_err(|_| format!("File {} is not valid UTF-8; provide base64 full content for binary files", url))?;
            if let Some(pat) = regex_pattern {
                let re = regex::Regex::new(pat).map_err(|e| format!("invalid regex '{}': {}", pat, e))?;
                if re.find_iter(&text).count() == 0 {
                    return Err(format!("regex '{}' matched 0 occurrences in {}", pat, url));
                }
                re.replace_all(&text, new_text).into_owned().into_bytes()
            } else if let Some(old) = old_text {
                if old.is_empty() {
                    return Err("old_text cannot be empty (use full write or regex)".into());
                }
                let matches = text.matches(old).count();
                if matches != 1 {
                    return Err(format!("expected exactly 1 occurrence of old_text in {}, found {} (increase context)", url, matches));
                }
                text.replacen(old, new_text, 1).into_bytes()
            } else {
                return Err("one of old_text, regex, or full content must be provided".into());
            }
        };

        let diff_text = diff_strings(&current_bytes, &new_bytes, &format!("{}/old", url), &format!("{}/new", url)).unwrap_or_default();
        if dry_run {
            return Ok(json!({
                "dry_run": true,
                "committed": false,
                "url": url,
                "current_rev": eff_rev,
                "committed_rev": committed_rev,
                "base_rev_for_lock": base_for_lock,
                "old_size": current_bytes.len(),
                "new_size": new_bytes.len(),
                "source": src,
                "diff": diff_text,
            }));
        }
        self.commit_files(&[(url.clone(), new_bytes)], log_msg, base_for_lock, false)
            .map(|mut v| {
                v["diff"] = json!(diff_text);
                v
            })
    }

    pub fn commit_files(&self, files: &[(String, Vec<u8>)], log_msg: &str, base_rev: i64, dry_run: bool) -> Result<Value, String> {
        if files.is_empty() {
            return Err("no files to commit".into());
        }
        let ops: Vec<Value> = files.iter().map(|(u, content)| {
            use base64::Engine;
            json!({
                "action": "put",
                "path": self.normalize_url(u),
                "content_base64": base64::engine::general_purpose::STANDARD.encode(content),
                "base_rev": base_rev,
            })
        }).collect();
        let anchor = crate::commit_plan::common_ancestor_of_dirs(&files.iter().map(|(u, _)| crate::commit_plan::url_parent(&self.normalize_url(u))).collect::<Vec<_>>());
        self.commit_ops(&anchor, ops, log_msg, dry_run)
    }

    pub fn commit_ops(&self, base_url: &str, ops: Vec<Value>, log_msg: &str, dry_run: bool) -> Result<Value, String> {
        self.commit_ops_opts(base_url, ops, log_msg, dry_run, false)
    }

    pub fn commit_ops_preflighted(&self, base_url: &str, ops: Vec<Value>, log_msg: &str, dry_run: bool) -> Result<Value, String> {
        self.commit_ops_opts(base_url, ops, log_msg, dry_run, true)
    }

    fn commit_ops_opts(&self, base_url: &str, ops: Vec<Value>, log_msg: &str, dry_run: bool, preflight_already_done: bool) -> Result<Value, String> {
        use base64::Engine;
        let bu = self.normalize_url(base_url);
        if ops.is_empty() {
            return Err("commit_ops called with 0 operations".into());
        }
        // Resolve root_url from repository root cache or a session; never require reading root contents.
        let root_url = self.resolve_repos_root_for(&bu);

        let mut native_ops: Vec<CommitOp> = Vec::with_capacity(ops.len());
        let mut target_urls: Vec<String> = Vec::with_capacity(ops.len());

        for op in &ops {
            let action = op.get("action").and_then(|v| v.as_str()).unwrap_or("");
            let path_raw = op.get("path").and_then(|v| v.as_str()).unwrap_or("");
            let full_norm = crate::commit_plan::resolve_op_url(self, &bu, &root_url, path_raw);
            target_urls.push(full_norm.clone());
            // Keep absolute URLs in CommitOp so session rel resolution works from any authorized root.
            let rel = full_norm.clone();
            let base_rev = op.get("base_rev").and_then(|v| v.as_i64()).unwrap_or(-1);
            match action {
                "put" => {
                    let is_binary_md5 = op.get("binary_md5").and_then(|v| v.as_str()).is_some();
                    let bytes = if let Some(bmd5) = op.get("binary_md5").and_then(|v| v.as_str()) {
                        let b = self.cache.get_blob(bmd5).ok_or_else(|| format!("binary_md5 '{}' not found in local CAS for '{}'", bmd5, path_raw))?;
                        if crate::review::store::md5_hex_of(&b) != bmd5 {
                            return Err(format!("CAS binary checksum mismatch for '{}'", path_raw));
                        }
                        if let Some(exp_sz) = op.get("expected_size").and_then(|v| v.as_u64()) {
                            if b.len() as u64 != exp_sz {
                                return Err(format!("CAS binary size mismatch for '{}'", path_raw));
                            }
                        }
                        b
                    } else if let Some(b64) = op.get("content_base64").and_then(|v| v.as_str()) {
                        use base64::Engine;
                        base64::engine::general_purpose::STANDARD.decode(b64).map_err(|e| format!("bad base64: {}", e))?
                    } else if let Some(text) = op.get("content").and_then(|v| v.as_str()) {
                        text.as_bytes().to_vec()
                    } else {
                        return Err(format!("put op on '{}' missing content", path_raw));
                    };
                    let mut put_op = CommitOp::put(&rel, bytes, base_rev);
                    if is_binary_md5 {
                        put_op.skip_eol_normalize = true;
                    }
                    native_ops.push(put_op);
                }
                "rm" => native_ops.push(CommitOp::rm(&rel, base_rev)),
                "mkdir" => native_ops.push(CommitOp::mkdir(&rel)),
                "cp" => {
                    let src_raw = op.get("src_path").or_else(|| op.get("src_url")).and_then(|v| v.as_str()).unwrap_or("");
                    let src_url = crate::commit_plan::resolve_op_url(self, &bu, &root_url, src_raw);
                    let src_rev = op.get("src_rev").and_then(|v| v.as_i64()).unwrap_or(-1);
                    let eff_src_rev = if src_rev >= 0 {
                        src_rev
                    } else {
                        self.with_read_session_pub(&src_url, |s| s.stat(&src_url, -1))
                            .ok()
                            .and_then(|v| v.get("created_rev").and_then(|x| x.as_i64()))
                            .filter(|r| *r >= 0)
                            .or_else(|| self.with_read_session_pub(&src_url, |s| s.latest_rev()).ok())
                            .unwrap_or(-1)
                    };
                    native_ops.push(CommitOp::cp(&rel, &src_url, eff_src_rev));
                }
                "propset" => {
                    let name = op.get("name").and_then(|v| v.as_str()).unwrap_or("");
                    let value = op.get("value").and_then(|v| v.as_str()).unwrap_or("");
                    let is_dir = op.get("is_dir").and_then(|v| v.as_bool()).unwrap_or(false);
                    native_ops.push(CommitOp::prop_set(&rel, name, value, is_dir));
                }
                "propdel" => {
                    let name = op.get("name").and_then(|v| v.as_str()).unwrap_or("");
                    let is_dir = op.get("is_dir").and_then(|v| v.as_bool()).unwrap_or(false);
                    native_ops.push(CommitOp::prop_del(&rel, name, is_dir));
                }
                _ => return Err(format!("unsupported commit action '{}' on '{}'", action, path_raw)),
            }
        }

        self.commit_native_ops_with_authz_plan_opts(&bu, &native_ops, &target_urls, log_msg, dry_run, preflight_already_done)
    }

    pub(crate) fn resolve_repos_root_for(&self, sample_url: &str) -> String {
        if let Some(r) = self.cached_root_for(sample_url) {
            return r;
        }
        // Walk from sample_url up through its ancestors until a session opens and reports `repos_root`.
        // Handles sample_url being a not-yet-created directory: `open_session` fails with E160013 on it,
        // so fall back to its closest readable ancestor to obtain the real repository root.
        let mut cur = crate::commit_plan::trim_url(sample_url);
        loop {
            if let Ok(rr) = self.ctx.open_session(&cur).and_then(|s| s.repos_root()) {
                if !rr.trim().is_empty() {
                    let r = rr.trim_end_matches('/').to_string();
                    self.roots_cache.lock().unwrap().push((cur.clone(), r.clone()));
                    self.roots_cache.lock().unwrap().push((crate::commit_plan::trim_url(sample_url), r.clone()));
                    return r;
                }
            }
            let p = crate::commit_plan::url_parent(&cur);
            if p == cur || p.len() <= 8 || p.len() >= cur.len() || !cur.contains("://") { break; }
            cur = p;
        }
        if !self.repo_root.is_empty() {
            let anchor = crate::commit_plan::trim_url(&self.repo_root);
            if let Ok(rr) = self.ctx.open_session(&anchor).and_then(|s| s.repos_root()) {
                if !rr.is_empty() {
                    let r = rr.trim_end_matches('/').to_string();
                    self.roots_cache.lock().unwrap().push((anchor, r.clone()));
                    self.roots_cache.lock().unwrap().push((crate::commit_plan::trim_url(sample_url), r.clone()));
                    return r;
                }
            }
        }
        self.repo_root.clone()
    }

    pub(crate) fn commit_native_ops_with_authz_plan(&self, base_url: &str, native_ops: &[CommitOp], target_urls: &[String], log_msg: &str, dry_run: bool) -> Result<Value, String> {
        self.commit_native_ops_with_authz_plan_opts(base_url, native_ops, target_urls, log_msg, dry_run, false)
    }

    pub(crate) fn commit_native_ops_with_authz_plan_opts(&self, base_url: &str, native_ops: &[CommitOp], target_urls: &[String], log_msg: &str, dry_run: bool, preflight_already_done: bool) -> Result<Value, String> {
        crate::log_guard::validate_log_text(log_msg)?;
        let norm_log_msg = crate::log_guard::normalize_log_newlines(log_msg);
        let log_msg = norm_log_msg.as_str();
        let (native_ops_guarded, eol_normalized_files) = crate::eol_guard::apply_eol_guard(self, native_ops, target_urls)?;
        let native_ops = &native_ops_guarded;
        let groups = crate::commit_plan::plan_groups(self, base_url, target_urls)?;
        if groups.is_empty() {
            return Err("没有可提交的变更操作".into());
        }
        // Fast path: single group (most common — no behavior change, one atomic revision).
        if groups.len() == 1 {
            let g = &groups[0];
            let sess = self.ctx.open_session(&g.root_url).map_err(|e| {
                if crate::commit_plan::is_authz_error(&e) {
                    format!("无法在事务根 '{}' 建立会话（权限受限）：{}", g.root_url, e)
                } else { e }
            })?;
            let sub_ops: Vec<CommitOp> = g.indices.iter().map(|&i| rebase_commit_op_for_root(&native_ops[i], &g.root_url)).collect();
            let mut res = sess.commit_ops(log_msg, &sub_ops, dry_run).map_err(|e| {
                if crate::commit_plan::is_authz_error(&e) {
                    format!("服务端事务权限拒绝（事务根 '{}'，可能缺少部分目录/文件写权限或 pre-commit 钩子限制）：{}", g.root_url, e)
                } else { e }
            })?;
            if let Some(obj) = res.as_object_mut() {
                obj.insert("commit_base_url".into(), json!(g.root_url));
                obj.insert("split_by_authz".into(), json!(false));
                obj.insert("total_ops".into(), json!(native_ops.len()));
                obj.insert("eol_normalized_files".into(), json!(eol_normalized_files));
                if !dry_run {
                    let revs: Vec<i64> = res.get("revision").and_then(|v| v.as_i64()).into_iter().collect();
                    let lv = crate::log_guard::verify_and_repair_committed_logs(self, &g.root_url, &revs, log_msg, true);
                    res["log_verification"] = lv;
                }
            }
            return Ok(res);
        }

        // Multi-group plan: all groups are pre-planned against authorized roots.
        // In dry_run mode: run ALL groups' dry-run preflights first; only if every group passes do we return success.
        let mut succeeded_results: Vec<Value> = Vec::new();
        let mut committed_urls_by_group: HashMap<usize, Vec<String>> = HashMap::new();
        let target_urls_by_index: HashMap<usize, String> = target_urls.iter().enumerate().map(|(i, u)| (i, u.clone())).collect();

        // All preflights are performed up-front with abort_edit (0 writes, 0 partial commits).
        // Only after EVERY group passes server-side preflight do we execute real commits.
        let preflight_results: Vec<Result<Value, String>> = if preflight_already_done { Vec::new() } else { groups.iter().map(|g| {
            let sub_ops: Vec<CommitOp> = g.indices.iter().map(|&i| rebase_commit_op_for_root(&native_ops[i], &g.root_url)).collect();
            self.ctx.open_session(&g.root_url).and_then(|sess| sess.commit_ops(log_msg, &sub_ops, true))
        }).collect() };
        let mut preflight_ok_results: Vec<Value> = Vec::new();
        for (pos, r) in preflight_results.into_iter().enumerate() {
            match r {
                Ok(mut v) => {
                    if let Some(obj) = v.as_object_mut() { obj.insert("commit_base_url".into(), json!(groups[pos].root_url)); }
                    preflight_ok_results.push(v);
                }
                Err(e) => {
                    let msg = crate::commit_plan::format_group_failure_message(&preflight_ok_results, &groups, &groups[pos], &e, true);
                    return Err(format!("多子组提交前置预检未通过（所有分组均未写入远端，0 提交）：\n{}", msg));
                }
            }
        }
        if dry_run {
            let revisions: Vec<i64> = preflight_ok_results.iter().map(|r| r.get("revision").and_then(|v| v.as_i64()).unwrap_or(-1)).collect();
            let committed_urls_flat: Vec<String> = target_urls.to_vec();
            return Ok(json!({
                "committed": false, "aborted": true, "dry_run": true,
                "split_by_authz": true, "authz_group_count": groups.len(), "total_ops": native_ops.len(),
                "eol_normalized_files": eol_normalized_files,
                "revisions": revisions, "commits": preflight_ok_results,
                "commit_base_urls": groups.iter().map(|g| g.root_url.clone()).collect::<Vec<_>>(),
                "committed_file_urls": committed_urls_flat,
            }));
        }

        for (pos, g) in groups.iter().enumerate() {
            let sub_ops: Vec<CommitOp> = g.indices.iter().map(|&i| rebase_commit_op_for_root(&native_ops[i], &g.root_url)).collect();
            let sub_urls: Vec<String> = g.indices.iter().map(|&i| target_urls[i].clone()).collect();
            let r = self.ctx.open_session(&g.root_url).and_then(|sess| sess.commit_ops(log_msg, &sub_ops, dry_run));
            match r {
                Ok(mut v) => {
                    if let Some(obj) = v.as_object_mut() {
                        obj.insert("commit_base_url".into(), json!(g.root_url));
                        obj.insert("ops_count".into(), json!(g.indices.len()));
                    }
                    committed_urls_by_group.insert(pos, sub_urls);
                    succeeded_results.push(v);
                }
                Err(e) => {
                    let msg = crate::commit_plan::format_group_failure_message(&succeeded_results, &groups, g, &e, dry_run);
                    if !dry_run && !succeeded_results.is_empty() {
                        let marker = crate::commit_plan::partial_commit_json_marker(&succeeded_results, g, &groups, pos, &committed_urls_by_group, &target_urls_by_index);
                        return Err(format!("__PARTIAL_COMMIT__{}\n{}", marker, msg));
                    }
                    return Err(msg);
                }
            }
        }

        let revisions: Vec<i64> = succeeded_results.iter().map(|r| r.get("revision").and_then(|v| v.as_i64()).unwrap_or(-1)).collect();
        let committed_urls_flat: Vec<String> = committed_urls_by_group.values().flatten().cloned().collect();
        let max_rev = revisions.iter().copied().max().unwrap_or(-1);
        let log_verification = if !dry_run {
            let mut per_group = Vec::new();
            for (idx, g) in groups.iter().enumerate() {
                let rv = succeeded_results.get(idx).and_then(|r| r.get("revision").and_then(|v| v.as_i64())).into_iter().collect::<Vec<_>>();
                per_group.push(crate::log_guard::verify_and_repair_committed_logs(self, &g.root_url, &rv, log_msg, true));
            }
            json!({
                "all_match_expected": per_group.iter().all(|x| x.get("all_match_expected").and_then(|v| v.as_bool()).unwrap_or(false)),
                "encoding": "UTF-8 (native libsvn revprop, locale-independent)",
                "groups": per_group,
            })
        } else {
            Value::Null
        };
        Ok(json!({
            "committed": !dry_run,
            "aborted": dry_run,
            "dry_run": dry_run,
            "split_by_authz": true,
            "authz_group_count": groups.len(),
            "total_ops": native_ops.len(),
            "eol_normalized_files": eol_normalized_files,
            "revision": if revisions.len() == 1 { json!(revisions[0]) } else { Value::Null },
            "max_revision": max_rev,
            "revisions": revisions,
            "commit_base_urls": groups.iter().map(|g| g.root_url.clone()).collect::<Vec<_>>(),
            "commits": succeeded_results,
            "committed_file_urls": committed_urls_flat,
            "log_verification": log_verification,
            "note": format!("因服务端目录权限限制，本次改动自动按 {} 个授权子树根分别事务处理（每个子树根内部仍为原子 revision）。", groups.len()),
        }))
    }

    pub fn stats_snapshot(&self) -> Value {
        let s = self.stats.lock().unwrap();
        let cas_blobs: i64 = self.cache.conn.lock().unwrap().query_row("SELECT COUNT(*) FROM blobs", [], |r| r.get(0)).unwrap_or(0);
        json!({
            "cat_requests": s.cat_requests,
            "cat_cache_hits": s.cat_cache_hits,
            "cat_wc_hits": s.cat_wc_hits,
            "cat_network_fetches": s.cat_network_fetches,
            "dir_cache_hits": s.dir_cache_hits,
            "dir_network_fetches": s.dir_network_fetches,
            "cas_blobs": cas_blobs,
            "data_dir": self.cache.data_dir,
            "sparse_wc_dir": self.sparse_wc_root,
        })
    }

    pub fn scan_local_wcs(&self, roots: &[PathBuf]) -> usize {
        self.wc_index.discover(roots)
    }
}


fn rel_to_url(repo_root: &str, rel: &str) -> String {
    if rel.is_empty() { repo_root.to_string() } else { format!("{}/{}", repo_root.trim_end_matches('/'), rel) }
}

fn origin_of(url: &str) -> Option<String> {
    let i = url.find("://")?;
    let rest = &url[i + 3..];
    let slash = rest.find('/').unwrap_or(rest.len());
    Some(url[..i + 3 + slash].to_string())
}

fn rebase_commit_op_for_root(op: &CommitOp, root_url: &str) -> CommitOp {
    let mut c = op.clone();
    let root = root_url.trim_end_matches('/');
    let p = c.path.trim_end_matches('/');
    if p == root {
        c.path = String::new();
    } else if let Some(rest) = p.strip_prefix(&(root.to_string() + "/")) {
        c.path = rest.to_string();
    }
    c
}
