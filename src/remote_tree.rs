use crate::engine::SvnEngine;
use crate::path_filter::PathFilter;
use serde_json::{json, Value};
use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct RemoteFileEntry {
    pub rel: String,
    pub url: String,
    pub size: i64,
    pub changed_rev: i64,
}

#[derive(Default, Clone, Debug)]
pub struct TreeStats {
    pub dir_cache_subtrees_reused: usize,
    pub dir_network_fetches: usize,
    pub cache_dirs_written: usize,
}

struct CachedDir {
    fetched_rev: i64,
    entries: Vec<(String, i64, i64, i64)>,
}

fn parse_cached_entries(v: &Value) -> Option<Vec<(String, i64, i64, i64)>> {
    let arr = v.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for e in arr {
        let a = e.as_array()?;
        if a.len() < 4 {
            return None;
        }
        out.push((
            a[0].as_str()?.to_string(),
            a[1].as_i64().unwrap_or(0),
            a[2].as_i64().unwrap_or(-1),
            a[3].as_i64().unwrap_or(0),
        ));
    }
    Some(out)
}

fn load_cached_dir(engine: &SvnEngine, dir_url: &str, max_rev: i64) -> Option<CachedDir> {
    let (fetched_rev, v) = engine.cache.get_dir_cache_latest(dir_url, max_rev)?;
    let entries = parse_cached_entries(&v)?;
    Some(CachedDir { fetched_rev, entries })
}

fn to_cache_json(entries: &[(String, i64, i64, i64)]) -> Value {
    Value::Array(entries.iter().map(|(n, k, s, r)| json!([n, k, s, r])).collect())
}

fn norm_ext(ext: Option<&str>) -> Option<String> {
    ext.map(|e| e.trim()).and_then(|e| {
        if e.is_empty() {
            None
        } else if e.starts_with('.') {
            Some(e.to_ascii_lowercase())
        } else {
            Some(format!(".{}", e.to_ascii_lowercase()))
        }
    })
}

pub const DEFAULT_BINARY_EXTS: &[&str] = &[
    ".exe", ".dll", ".pdb", ".lib", ".exp", ".ilk", ".obj", ".o", ".a", ".so", ".dylib", ".pyc", ".pyd", ".pyo",
    ".class", ".jar", ".apk", ".ipa", ".png", ".jpg", ".jpeg", ".gif", ".bmp", ".tga", ".dds", ".ico", ".webp",
    ".psd", ".tif", ".tiff", ".zip", ".7z", ".rar", ".gz", ".bz2", ".xz", ".zst", ".lz4", ".tar", ".gzip",
    ".mp3", ".wav", ".ogg", ".wma", ".mp4", ".mov", ".avi", ".mkv", ".flv", ".webm", ".pdf", ".fbx",
    ".pak", ".bundle", ".asset", ".skeleton", ".mesh", ".model", ".material", ".hmat", ".anim", ".uasset",
    ".xlsx", ".xls", ".docx", ".doc", ".pptx", ".ttf", ".otf", ".woff", ".woff2", ".dat",
];

pub fn is_binary_ext(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if let Some(dot) = lower.rfind('.') {
        let e = &lower[dot..];
        return DEFAULT_BINARY_EXTS.contains(&e);
    }
    false
}

pub(crate) fn with_tree_session<T, F>(engine: &SvnEngine, base_url: &str, f: F) -> Result<T, String>
where
    F: FnOnce(&crate::ffi::RawSession) -> Result<T, String>,
{
    let pool_key = format!("{}|grep_tree", base_url.trim_end_matches('/'));
    engine.with_exclusive_thread_session(&pool_key, base_url, f)
}

/// Run `worker_fn` on N persistent threads, each holding its own exclusive pooled RA session
/// pinned at `base_url` for the whole batch (zero per-file lock / URL lookups).
pub(crate) fn run_parallel_on_sessions<F>(engine: &SvnEngine, base_url: &str, workers: usize, worker_fn: F) -> Result<(), String>
where
    F: Fn(usize, &crate::ffi::RawSession) + Sync,
{
    let base = base_url.trim_end_matches('/').to_string();
    let workers = workers.clamp(1, 16);
    std::thread::scope(|scope| {
        for w in 0..workers {
            let base_ref = &base;
            let wf_ref = &worker_fn;
            scope.spawn(move || {
                let pool_key = format!("{}|grep_scan_w{}", base_ref, w);
                let _ = engine.with_exclusive_thread_session(&pool_key, base_ref, |ws| {
                    wf_ref(w, ws);
                    Ok(())
                });
            });
        }
    });
    Ok(())
}

/// Pure-remote directory enumerator at a pinned `head_rev` (zero local WC usage).
///
/// Incremental cache invariant (proven by induction on subtree depth):
/// - Every cached entry for directory `D` at `fetched_rev = F` comes from a real remote `get_dir(D, F)`.
/// - Given `D`'s parent listing which is exact at `head_rev = H`, we know `D`'s `last_changed_rev` at `H` is `C`.
/// - SVN's `last_changed_rev` of a directory is the maximum `changed_rev` of `D` itself and ALL its descendants
///   up to `H`. Therefore, if `C <= F`, nothing inside `D` changed in `(F, H]`, so `get_dir(D, H)` is identical
///   to the cached listing at `F`. We can recurse without any network call.
/// - Otherwise (`C > F` or `D` not cached), fetch `get_dir(D, H)` over network and apply the same rule recursively.
#[allow(clippy::too_many_arguments)]
pub fn collect_remote_files(
    engine: &SvnEngine,
    base_url: &str,
    head_rev: i64,
    max_depth_dirs: usize,
    file_ext: Option<&str>,
    path_filter: Option<&PathFilter>,
    exclude_dirs: &[String],
    max_files: usize,
    time_budget_ms: u64,
    t0: Instant,
) -> Result<(Vec<RemoteFileEntry>, usize, TreeStats, bool, bool, Option<String>), String> {
    let ext = norm_ext(file_ext);
    let excludes: HashSet<String> = exclude_dirs
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let base = base_url.trim_end_matches('/').to_string();

    let root_entries: Vec<(String, i64, i64, i64)> = if let Some(v) = engine.cache.get_dir_cache_exact(&base, head_rev) {
        if let Some(ents) = parse_cached_entries(&v) {
            ents
        } else {
            with_tree_session(engine, &base, |ws| ws.get_dir_fast("", head_rev))?.1
        }
    } else {
        match with_tree_session(engine, &base, |ws| ws.get_dir_fast("", head_rev)) {
            Ok((_, ents)) => ents,
            Err(e) => {
                let st = engine.with_session_at(&base, |s| s.stat(&base, head_rev)).map_err(|_| e.clone())?;
                if st.get("kind").and_then(|k| k.as_i64()).unwrap_or(0) == 1 {
                    let name = base.rsplit('/').next().unwrap_or("file").to_string();
                    let size = st.get("size").and_then(|v| v.as_i64()).unwrap_or(-1);
                    let crev = st.get("created_rev").and_then(|v| v.as_i64()).unwrap_or(head_rev);
                    vec![(name, 1, size, crev)]
                } else {
                    return Err(format!("target is neither a readable directory nor a file: {}", e));
                }
            }
        }
    };

    let mut initial_files = Vec::new();
    let mut to_check_dirs: Vec<(String, String, usize, i64)> = Vec::new();
    for (name, kind, size, crev) in &root_entries {
        if *kind == 2 {
            if is_excluded_dir(name, &excludes) {
                continue;
            }
            let rel_child = name.clone();
            if max_depth_dirs == 0 || 1 <= max_depth_dirs {
                if path_filter.map(|p| p.can_match_under_dir(&rel_child)).unwrap_or(true) {
                    to_check_dirs.push((format!("{}/{}", base, name), rel_child, 1, *crev));
                }
            }
        } else if *kind == 1 {
            let rel = name.clone();
            if keep_file(&rel, name, ext.as_deref(), path_filter) {
                initial_files.push(RemoteFileEntry {
                    rel,
                    url: format!("{}/{}", base, name),
                    size: *size,
                    changed_rev: *crev,
                });
            }
        }
    }

    let out: Arc<Mutex<Vec<RemoteFileEntry>>> = Arc::new(Mutex::new(initial_files));
    let stats = Arc::new(Mutex::new(TreeStats::default()));
    let net_queue: Arc<Mutex<VecDeque<(String, String, usize)>>> = Arc::new(Mutex::new(VecDeque::new()));
    let in_flight = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let files_cap_hit = Arc::new(AtomicBool::new(false));
    let time_cap_hit = Arc::new(AtomicBool::new(false));
    let err_note: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

    if !root_entries.is_empty() {
        engine.cache.put_dir_cache_batch(&[(base.clone(), head_rev, to_cache_json(&root_entries))]);
    }

    {
        let mut q: VecDeque<(String, String, usize, i64)> = VecDeque::from(to_check_dirs);
        while let Some((dir_url, rel_dir, depth, last_crev_at_head)) = q.pop_front() {
            if time_budget_ms > 0 && t0.elapsed().as_millis() as u64 > time_budget_ms {
                time_cap_hit.store(true, Ordering::Relaxed);
                stop.store(true, Ordering::Relaxed);
                break;
            }
            let cached = load_cached_dir(engine, &dir_url, head_rev);
            let reusable = cached.as_ref().map(|c| c.fetched_rev >= last_crev_at_head).unwrap_or(false);
            if let Some(c) = cached.filter(|_| reusable) {
                stats.lock().unwrap().dir_cache_subtrees_reused += 1;
                for (name, kind, size, crev) in &c.entries {
                    if *kind == 2 {
                        if is_excluded_dir(name, &excludes) {
                            continue;
                        }
                        let rel_child = format!("{}/{}", rel_dir, name);
                        if max_depth_dirs == 0 || depth + 1 <= max_depth_dirs {
                            if path_filter.map(|p| p.can_match_under_dir(&rel_child)).unwrap_or(true) {
                                q.push_back((format!("{}/{}", dir_url, name), rel_child, depth + 1, *crev));
                            }
                        }
                    } else if *kind == 1 {
                        let rel = format!("{}/{}", rel_dir, name);
                        if keep_file(&rel, name, ext.as_deref(), path_filter) {
                            out.lock().unwrap().push(RemoteFileEntry {
                                rel,
                                url: format!("{}/{}", dir_url, name),
                                size: *size,
                                changed_rev: *crev,
                            });
                        }
                    }
                }
            } else {
                net_queue.lock().unwrap().push_back((dir_url, rel_dir, depth));
                in_flight.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    if in_flight.load(Ordering::Relaxed) > 0 {
        let dirty: Arc<Mutex<Vec<(String, i64, Value)>>> = Arc::new(Mutex::new(Vec::new()));
        std::thread::scope(|scope| {
            for _ in 0..16 {
                let queue = net_queue.clone();
                let out = out.clone();
                let stats = stats.clone();
                let dirty = dirty.clone();
                let in_flight = in_flight.clone();
                let stop = stop.clone();
                let files_cap_hit = files_cap_hit.clone();
                let time_cap_hit = time_cap_hit.clone();
                let err_note = err_note.clone();
                let excludes_ref = &excludes;
                let ext_ref = ext.as_deref();
                let base_ref = &base;
                scope.spawn(move || loop {
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    if time_budget_ms > 0 && t0.elapsed().as_millis() as u64 > time_budget_ms {
                        time_cap_hit.store(true, Ordering::Relaxed);
                        stop.store(true, Ordering::Relaxed);
                        break;
                    }
                    let task = { queue.lock().unwrap().pop_front() };
                    let Some((dir_url, rel_dir, depth)) = task else {
                        if in_flight.load(Ordering::Relaxed) == 0 {
                            break;
                        }
                        std::thread::sleep(Duration::from_micros(200));
                        continue;
                    };
                    let res = with_tree_session(engine, base_ref, |ws| ws.get_dir_fast(&rel_dir, head_rev));
                    match res {
                        Ok((fetched_rev, ents)) => {
                            stats.lock().unwrap().dir_network_fetches += 1;
                            dirty.lock().unwrap().push((dir_url.clone(), fetched_rev, to_cache_json(&ents)));
                            let mut files = Vec::new();
                            let mut new_dirs = Vec::new();
                            for (name, kind, size, crev) in ents {
                                if kind == 2 {
                                    if is_excluded_dir(&name, excludes_ref) {
                                        continue;
                                    }
                                    let rel_child = format!("{}/{}", rel_dir, name);
                                    let depth_ok = max_depth_dirs == 0 || depth + 1 <= max_depth_dirs;
                                    let pf_ok = path_filter.map(|p| p.can_match_under_dir(&rel_child)).unwrap_or(true);
                                    if depth_ok && pf_ok {
                                        new_dirs.push((format!("{}/{}", dir_url, name), rel_child, depth + 1));
                                    }
                                } else if kind == 1 {
                                    let rel = format!("{}/{}", rel_dir, name);
                                    if keep_file(&rel, &name, ext_ref, path_filter) {
                                        files.push(RemoteFileEntry {
                                            rel,
                                            url: format!("{}/{}", dir_url, name),
                                            size,
                                            changed_rev: crev,
                                        });
                                    }
                                }
                            }
                            {
                                let mut guard = out.lock().unwrap();
                                if max_files > 0 && guard.len() + files.len() > max_files {
                                    let remain = max_files.saturating_sub(guard.len());
                                    guard.extend(files.into_iter().take(remain));
                                    files_cap_hit.store(true, Ordering::Relaxed);
                                } else {
                                    guard.extend(files);
                                }
                            }
                            in_flight.fetch_add(new_dirs.len(), Ordering::Relaxed);
                            if !new_dirs.is_empty() {
                                queue.lock().unwrap().extend(new_dirs);
                            }
                        }
                        Err(e) => {
                            let mut en = err_note.lock().unwrap();
                            if en.is_none() {
                                *en = Some(format!("dir {}: {}", dir_url, e));
                            }
                        }
                    }
                    in_flight.fetch_sub(1, Ordering::Relaxed);
                });
            }
        });
        let mut b = dirty.lock().unwrap();
        if !b.is_empty() {
            stats.lock().unwrap().cache_dirs_written += b.len();
            engine.cache.put_dir_cache_batch(&b);
            b.clear();
        }
    }

    let mut result = Arc::try_unwrap(out).map(|m| m.into_inner().unwrap()).unwrap_or_else(|arc| arc.lock().unwrap().clone());
    result.sort_by(|a, b| a.rel.cmp(&b.rel));
    let s = Arc::try_unwrap(stats).map(|m| m.into_inner().unwrap()).unwrap_or_else(|arc| arc.lock().unwrap().clone());
    let truncated = files_cap_hit.load(Ordering::Relaxed) || time_cap_hit.load(Ordering::Relaxed) || stop.load(Ordering::Relaxed);
    let err = err_note.lock().unwrap().clone();
    Ok((result, s.dir_network_fetches, s, files_cap_hit.load(Ordering::Relaxed), truncated, err))
}

fn is_excluded_dir(name: &str, excludes: &HashSet<String>) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == ".svn" || lower == ".git" || lower == ".hg" || excludes.contains(&lower)
}

fn keep_file(rel: &str, name: &str, ext: Option<&str>, pf: Option<&PathFilter>) -> bool {
    if let Some(e) = ext {
        if !name.to_ascii_lowercase().ends_with(e) {
            return false;
        }
    }
    if let Some(p) = pf {
        if !p.is_match(rel) {
            return false;
        }
    }
    true
}
