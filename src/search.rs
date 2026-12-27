use crate::engine::SvnEngine;
use crate::ffi::RawSession;
use crate::path_filter::PathFilter;
use crate::remote_tree::{collect_remote_files, is_binary_ext, RemoteFileEntry};
use regex::bytes::Regex as ByteRegex;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[derive(Clone, Debug)]
pub struct GrepOptions {
    pub max_files: usize,
    pub max_hits: usize,
    pub file_ext: Option<String>,
    pub max_depth_dirs: usize,
    pub path_pattern: Option<String>,
    pub case_insensitive: bool,
    pub rev: i64,
    pub max_file_size: i64,
    pub include_binary: bool,
    pub exclude_dirs: Vec<String>,
    pub enum_time_budget_ms: u64,
    pub use_local_wc: bool,
    pub concurrency: usize,
    /// Default false = pure per-file `get_file_raw` over thread-dedicated sessions (most predictable, zero extra bytes).
    /// When "stream" (opt-in), dense parent directories use single-connection svndiff streaming.
    pub read_mode: String,
    /// Explicit opt-in to skip well-known auto-generated table dump dirs (e.g. `data/` under `client`/`server`, `Lib`).
    /// Default false so nothing is excluded silently.
    pub code_only: bool,
}

impl Default for GrepOptions {
    fn default() -> Self {
        Self {
            max_files: 0,
            max_hits: 200,
            file_ext: None,
            max_depth_dirs: 0,
            path_pattern: None,
            case_insensitive: false,
            rev: -1,
            max_file_size: 2 * 1024 * 1024,
            include_binary: false,
            exclude_dirs: Vec::new(),
            enum_time_budget_ms: 25_000,
            use_local_wc: false,
            concurrency: 16,
            read_mode: "auto".to_string(),
            code_only: false,
        }
    }
}

struct ScanOutcome {
    url: String,
    error: Option<String>,
    source: &'static str,
    hits: Vec<Value>,
    skipped_binary_content: bool,
    crev: i64,
    bytes_for_cache: Option<Vec<u8>>,
}

fn scan_bytes(url: &str, rel: &str, bytes: &[u8], crev: i64, source: &'static str, cache_bytes: bool, re: &ByteRegex, include_binary: bool) -> ScanOutcome {
    if !include_binary {
        let probe_len = bytes.len().min(8192);
        if bytes[..probe_len].contains(&0u8) {
            return ScanOutcome {
                url: url.to_string(), error: None, source, hits: Vec::new(),
                skipped_binary_content: true, crev, bytes_for_cache: None,
            };
        }
    }
    let mut file_hits: Vec<Value> = Vec::new();
    for (lineno, raw_line) in bytes.split(|b| *b == b'\n').enumerate() {
        if re.is_match(raw_line) {
            let mut lb = raw_line;
            if lb.last() == Some(&b'\r') {
                lb = &lb[..lb.len() - 1];
            }
            file_hits.push(json!({
                "target": url,
                "path": rel,
                "line": lineno + 1,
                "text": String::from_utf8_lossy(trim_ascii(lb)).into_owned(),
            }));
            if file_hits.len() >= 64 {
                break;
            }
        }
    }
    ScanOutcome {
        url: url.to_string(),
        error: None,
        source,
        hits: file_hits,
        skipped_binary_content: false,
        crev,
        bytes_for_cache: if cache_bytes && source != "cas_cached" { Some(bytes.to_vec()) } else { None },
    }
}

impl SvnEngine {
    #[allow(clippy::too_many_arguments)]
    pub fn grep(
        &self,
        target: &str,
        pattern: &str,
        max_files: usize,
        max_hits: usize,
        file_ext: Option<&str>,
        max_depth_dirs: usize,
        path_pattern: Option<&str>,
        case_insensitive: bool,
    ) -> Result<Value, String> {
        let opts = GrepOptions {
            max_files,
            max_hits,
            file_ext: file_ext.map(|s| s.to_string()),
            max_depth_dirs,
            path_pattern: path_pattern.map(|s| s.to_string()),
            case_insensitive,
            ..GrepOptions::default()
        };
        self.grep_with_options(target, pattern, &opts)
    }

    pub fn grep_with_options(&self, target: &str, pattern: &str, opts: &GrepOptions) -> Result<Value, String> {
        let t0 = Instant::now();
        let (url, repo_rel_target) = self.rel_to_repo(target);
        let pat_owned = if opts.case_insensitive { format!("(?i){}", pattern) } else { pattern.to_string() };
        let re = ByteRegex::new(&pat_owned).map_err(|e| format!("invalid regex '{}': {}", pattern, e))?;
        let path_filter = match opts.path_pattern.as_deref() {
            Some(p) if !p.trim().is_empty() => PathFilter::new(p, opts.case_insensitive)?,
            _ => None,
        };
        let head = if opts.rev >= 0 { opts.rev } else { self.head_rev_for(&url, false)? };

        // Probe literal directory branches from `path_pattern` (e.g. ^(pkg_a|client/core)/ -> pkg_a, client/core)
        // in parallel so the user/Agent immediately knows if some branches don't exist on this branch (explains 0 hits in them).
        let mut path_branch_diagnostics: Vec<Value> = Vec::new();
        if let Some(pf) = &path_filter {
            let cands = pf.literal_branch_candidates();
            if cands.len() > 1 && cands.len() <= 32 {
                let base_for_stat = url.clone();
                let results = Arc::new(Mutex::new(vec![false; cands.len()]));
                let idx = AtomicUsize::new(0);
                let res_ref = &results;
                let cands_ref = &cands;
                run_path_probe_threads(self, &base_for_stat, cands_ref.len().min(8), |w, ws| {
                    loop {
                        let i = idx.fetch_add(1, Ordering::Relaxed);
                        if i >= cands_ref.len() {
                            break;
                        }
                        let rel = &cands_ref[i];
                        let exists = ws.stat(rel, head).ok()
                            .and_then(|v| v.get("exists").and_then(|b| b.as_bool()))
                            .unwrap_or(false);
                        res_ref.lock().unwrap()[i] = exists;
                    }
                    let _ = w;
                });
                let exists_vec = results.lock().unwrap().clone();
                for (c, ex) in cands.into_iter().zip(exists_vec.into_iter()) {
                    path_branch_diagnostics.push(json!({"branch": c, "exists_at_rev": ex, "url": format!("{}/{}", url, c)}));
                }
            }
        }

        let mut exclude_dirs_eff = opts.exclude_dirs.clone();
        if opts.code_only {
            for d in ["data", "Lib", "openspec", "Doc", "pycharm_debug"] {
                if !exclude_dirs_eff.iter().any(|e| e == d) {
                    exclude_dirs_eff.push(d.to_string());
                }
            }
        }
        let t_enum_start = Instant::now();
        let (candidates, _dp, tree_stats, files_cap_hit, enum_time_truncated, enum_err) = collect_remote_files(
            self, &url, head, opts.max_depth_dirs, opts.file_ext.as_deref(),
            path_filter.as_ref(), &exclude_dirs_eff, opts.max_files, opts.enum_time_budget_ms, t0,
        )?;
        let t_enum_ms = t_enum_start.elapsed().as_secs_f64() * 1000.0;

        let mut skipped_binary_ext = 0usize;
        let mut skipped_large_files = 0usize;
        let mut skipped_files_list: Vec<Value> = Vec::new();
        let mut cas_hits_now = 0u64;
        let mut tasks: Vec<(RemoteFileEntry, Option<Vec<u8>>)> = Vec::new();
        for entry in candidates {
            let name = entry.rel.rsplit('/').next().unwrap_or(&entry.rel);
            if !opts.include_binary && is_binary_ext(name) {
                skipped_binary_ext += 1;
                if skipped_files_list.len() < 20 {
                    skipped_files_list.push(json!({"target": entry.url, "reason": "binary_extension"}));
                }
                continue;
            }
            if opts.max_file_size > 0 && entry.size > opts.max_file_size {
                skipped_large_files += 1;
                if skipped_files_list.len() < 20 {
                    skipped_files_list.push(json!({"target": entry.url, "reason": "file_size_exceeds_limit", "size": entry.size}));
                }
                continue;
            }
            let mut cached_bytes: Option<Vec<u8>> = None;
            if entry.changed_rev > 0 {
                if let Some((crev, _k, _sz, bkey)) = self.cache.lookup_path_blob(&entry.url, entry.changed_rev) {
                    if crev == entry.changed_rev {
                        if let Some(b) = self.cache.get_blob(&bkey) {
                            cached_bytes = Some(b);
                        }
                    }
                }
            }
            if cached_bytes.is_some() {
                cas_hits_now += 1;
            }
            tasks.push((entry, cached_bytes));
        }

        let candidate_files_total = tasks.len();
        if opts.max_files > 0 && tasks.len() > opts.max_files {
            tasks.truncate(opts.max_files);
        }

        let mut outcomes: Vec<Option<ScanOutcome>> = Vec::with_capacity(tasks.len());
        for (entry, pre) in &tasks {
            if let Some(b) = pre {
                outcomes.push(Some(scan_bytes(&entry.url, &entry.rel, b, entry.changed_rev, "cas_cached", false, &re, opts.include_binary)));
            } else {
                outcomes.push(None);
            }
        }

        let need_net_indices: Vec<usize> = (0..tasks.len()).filter(|i| outcomes[*i].is_none()).collect();
        let t_net_start = Instant::now();
        let mut files_via_stream = 0usize;

        if !need_net_indices.is_empty() && opts.read_mode == "stream" {
            let groups = plan_stream_groups(&url, &need_net_indices, &tasks, opts);
            if !groups.is_empty() {
                let streamed_results: Arc<Mutex<HashMap<usize, ScanOutcome>>> = Arc::new(Mutex::new(HashMap::new()));
                let next_g = Arc::new(AtomicUsize::new(0));
                let workers_s = groups.len().min(8).max(1);
                let base_url = url.clone();
                let max_sz = opts.max_file_size;
                let inc_bin = opts.include_binary;
                std::thread::scope(|scope| {
                    for w in 0..workers_s {
                        let next_g = next_g.clone();
                        let sr = streamed_results.clone();
                        let gvec_ref = &groups;
                        let re_ref = &re;
                        let base_ref = &base_url;
                        scope.spawn(move || {
                            let pool_key = format!("{}|grep_stream_w{}", base_ref, w);
                            let _ = self.with_exclusive_thread_session(&pool_key, base_ref, |ws| {
                                loop {
                                    let gi = next_g.fetch_add(1, Ordering::Relaxed);
                                    if gi >= gvec_ref.len() {
                                        break;
                                    }
                                    let (dir_rel, dir_url, items) = &gvec_ref[gi];
                                    if ws.get_url().map(|u| u.trim_end_matches('/') != dir_url.trim_end_matches('/')).unwrap_or(true) {
                                        if ws.reparent(dir_url).is_err() {
                                            continue;
                                        }
                                    }
                                    let want_map: HashMap<String, usize> = items.iter()
                                        .map(|(idx, rel, _sz)| {
                                            let local_rel = rel.strip_prefix(&(dir_rel.clone() + "/")).unwrap_or(rel).to_string();
                                            (local_rel, *idx)
                                        })
                                        .collect();
                                    let res = stream_one_dir_raw(ws, head, max_sz, inc_bin, &want_map, re_ref, base_ref, dir_rel);
                                    if let Ok(map) = res {
                                        let mut guard = sr.lock().unwrap();
                                        for (k, v) in map {
                                            guard.insert(k, v);
                                        }
                                    }
                                }
                                Ok(())
                            });
                        });
                    }
                });
                let got = Arc::try_unwrap(streamed_results).ok().and_then(|m| m.into_inner().ok()).unwrap_or_default();
                files_via_stream = got.len();
                for (idx, out) in got {
                    outcomes[idx] = Some(out);
                }
            }
        }

        let mut remaining: Vec<usize> = Vec::new();
        for &i in &need_net_indices {
            if outcomes[i].is_none() {
                remaining.push(i);
            }
        }
        if !remaining.is_empty() {
            // Shared output slots via Arc<Mutex<Vec<Option<ScanOutcome>>>> with per-index assignment after join:
            let rem_results: Arc<Mutex<Vec<(usize, ScanOutcome)>>> = Arc::new(Mutex::new(Vec::with_capacity(remaining.len())));
            let next_idx = AtomicUsize::new(0);
            let workers = opts.concurrency.clamp(1, 16).min(remaining.len());
            let url_ref = &url;
            let re_ref = &re;
            let tasks_ref = &tasks;
            let opts_ref = opts;
            let rem_ref = &rem_results;
            std::thread::scope(|scope| {
                for w in 0..workers {
                    let next_ref = &next_idx;
                    let rem_ref = rem_ref;
                    let remaining_ref = &remaining;
                    scope.spawn(move || {
                        let pool_key = format!("{}|grep_get_w{}", url_ref, w);
                        let res = self.with_exclusive_thread_session(&pool_key, url_ref, |ws| {
                            loop {
                            let pos = next_ref.fetch_add(1, Ordering::Relaxed);
                            if pos >= remaining_ref.len() {
                                break;
                            }
                            let t_idx = remaining_ref[pos];
                            let entry = &tasks_ref[t_idx].0;
                            let rel_for_ra = if entry.url.trim_end_matches('/') == url_ref.trim_end_matches('/') {
                                ".".to_string()
                            } else {
                                entry.rel.clone()
                            };
                            let out = match ws.get_file_raw(&rel_for_ra, head) {
                                Ok((bytes, crev)) => {
                                    let c = if crev > 0 { crev } else { head };
                                    scan_bytes(&entry.url, &entry.rel, &bytes, c, "remote_ra", true, re_ref, opts_ref.include_binary)
                                }
                                Err(e) => ScanOutcome {
                                    url: entry.url.clone(), error: Some(e), source: "remote_ra",
                                    hits: Vec::new(), skipped_binary_content: false, crev: 0, bytes_for_cache: None,
                                },
                            };
                            rem_ref.lock().unwrap().push((pos, out));
                            }
                            Ok(())
                        });
                        let _ = res;
                    });
                }
            });
            let mut got = Arc::try_unwrap(rem_results).ok().and_then(|m| m.into_inner().ok()).unwrap_or_default();
            for (pos, out) in got.drain(..) {
                outcomes[remaining[pos]] = Some(out);
            }
        }

        let mut batch_cas = Vec::<(String, i64, i64, i64, i32, i64, String)>::new();
        for o in outcomes.iter().flatten() {
            if let Some(b) = &o.bytes_for_cache {
                let bkey = self.cache.put_blob(b);
                batch_cas.push((o.url.clone(), o.crev, head, o.crev, 1i32, b.len() as i64, bkey));
            }
        }
        if !batch_cas.is_empty() {
            self.cache.record_paths_batch(&batch_cas);
        }

        let mut hits: Vec<Value> = Vec::new();
        let mut files_scanned = 0usize;
        let mut network_reads = 0u64;
        let mut errors_count = 0usize;
        let mut sample_errors: Vec<Value> = Vec::new();
        let mut skipped_binary_content = 0usize;

        for o in outcomes.into_iter().flatten() {
            if let Some(err) = o.error {
                errors_count += 1;
                if sample_errors.len() < 5 {
                    sample_errors.push(json!({"target": o.url, "error": err}));
                }
                continue;
            }
            if o.skipped_binary_content {
                skipped_binary_content += 1;
                continue;
            }
            files_scanned += 1;
            if o.source == "remote_ra" {
                network_reads += 1;
            }
            for h in o.hits {
                if opts.max_hits > 0 && hits.len() >= opts.max_hits {
                    break;
                }
                hits.push(h);
            }
        }
        let cache_hits = files_scanned as u64 - network_reads;
        let hits_truncated = opts.max_hits > 0 && hits.len() >= opts.max_hits;
        let complete = !files_cap_hit && !enum_time_truncated && !hits_truncated && skipped_large_files == 0 && skipped_binary_ext == 0 && skipped_binary_content == 0 && errors_count == 0;
        let t_scan_ms = t_net_start.elapsed().as_secs_f64() * 1000.0;
        let source_hint = if files_via_stream > 0 {
            "pure_remote_hybrid_stream_and_ra"
        } else if tree_stats.dir_cache_subtrees_reused > 0 {
            "pure_remote_ra_with_tree_cache"
        } else {
            "pure_remote_ra_incremental_tree"
        };
        let _ = cas_hits_now;

        // Aggregate coverage by top-level segment relative to `url` so callers can immediately see
        // which directories were scanned and where hits came from (prevents blind cross-directory guessing).
        let mut top_agg: HashMap<String, (usize, usize)> = HashMap::new();
        for (e, _) in &tasks {
            let seg = e.rel.split('/').next().unwrap_or("").to_string();
            top_agg.entry(seg).or_insert((0, 0)).0 += 1;
        }
        for h in &hits {
            if let Some(p) = h.get("path").and_then(|x| x.as_str()) {
                let seg = p.split('/').next().unwrap_or("").to_string();
                top_agg.entry(seg).or_insert((0, 0)).1 += 1;
            }
        }
        let mut top_dirs_vec: Vec<Value> = top_agg.into_iter()
            .map(|(k, (c, h))| json!({"dir": k, "candidate_files": c, "hits_in_returned": h}))
            .collect();
        top_dirs_vec.sort_by(|a, b| {
            b.get("hits_in_returned").and_then(|x| x.as_u64()).unwrap_or(0)
                .cmp(&a.get("hits_in_returned").and_then(|x| x.as_u64()).unwrap_or(0))
        });

        Ok(json!({
            "target": url,
            "repo_rel_target": repo_rel_target,
            "pattern": pattern,
            "path_pattern": opts.path_pattern,
            "path_pattern_base": "relative_to_target_url",
            "path_pattern_branch_exists": path_branch_diagnostics,
            "rev": head,
            "use_local_wc": false,
            "read_mode": if files_via_stream > 0 { "stream" } else { "parallel_ra" },
            "code_only": opts.code_only,
            "excluded_dirs_applied": exclude_dirs_eff,
            "top_level_summary": top_dirs_vec,
            "source_hint": source_hint,
            "candidate_files": tasks.len(),
            "candidate_files_matched_before_caps": candidate_files_total,
            "files_cap_hit": files_cap_hit || candidate_files_total > tasks.len(),
            "time_budget_exceeded": enum_time_truncated && !files_cap_hit,
            "complete": complete,
            "dirs_visited": tree_stats.dir_network_fetches + tree_stats.dir_cache_subtrees_reused,
            "dirs_fetched_network": tree_stats.dir_network_fetches,
            "dirs_reused_from_cache": tree_stats.dir_cache_subtrees_reused,
            "files_scanned": files_scanned,
            "files_via_stream": files_via_stream,
            "skipped_binary_extension_files": skipped_binary_ext,
            "skipped_large_files": skipped_large_files,
            "skipped_binary_content_files": skipped_binary_content,
            "skipped_samples": skipped_files_list,
            "max_file_size": opts.max_file_size,
            "errors_count": errors_count,
            "sample_errors": sample_errors,
            "local_cache_hits": cache_hits,
            "remote_ra_reads": network_reads,
            "enumeration_error": enum_err,
            "hit_count": hits.len(),
            "truncated_hits": hits_truncated,
            "timing_ms": {
                "total": round1(t0.elapsed().as_secs_f64() * 1000.0),
                "enumerate_candidates": round1(t_enum_ms),
                "wc_prefill": 0.0,
                "read_and_scan": round1(t_scan_ms),
            },
            "hits": hits,
        }))
    }
}

fn plan_stream_groups(
    base_url: &str,
    need_net_indices: &[usize],
    tasks: &[(RemoteFileEntry, Option<Vec<u8>>)],
    _opts: &GrepOptions,
) -> Vec<(String, String, Vec<(usize, String, i64)>)> {
    let mut by_dir: HashMap<String, Vec<(usize, String, i64)>> = HashMap::new();
    for &i in need_net_indices {
        let e = &tasks[i].0;
        let parent = e.rel.rfind('/').map(|p| &e.rel[..p]).unwrap_or("").to_string();
        by_dir.entry(parent).or_default().push((i, e.rel.clone(), e.size));
    }
    let mut out = Vec::new();
    for (parent_rel, items) in by_dir {
        if items.len() < 32 {
            continue;
        }
        let bytes_sum: i64 = items.iter().map(|x| x.2.max(0)).sum();
        if bytes_sum > 25 * 1024 * 1024 {
            continue;
        }
        let dir_url = if parent_rel.is_empty() {
            base_url.to_string()
        } else {
            format!("{}/{}", base_url, parent_rel)
        };
        out.push((parent_rel, dir_url, items));
    }
    out.sort_by(|a, b| b.2.len().cmp(&a.2.len()));
    out.truncate(32);
    out
}

fn run_path_probe_threads<F>(engine: &SvnEngine, base_url: &str, workers: usize, worker_fn: F)
where
    F: Fn(usize, &RawSession) + Sync,
{
    let base = base_url.trim_end_matches('/').to_string();
    std::thread::scope(|scope| {
        for w in 0..workers.clamp(1, 8) {
            let b = &base;
            let wf = &worker_fn;
            scope.spawn(move || {
                let pk = format!("{}|path_probe_{}", b, w);
                let _ = engine.with_exclusive_thread_session(&pk, b, |ws| {
                    wf(w, ws);
                    Ok(())
                });
            });
        }
    });
}

fn stream_one_dir_raw(
    ws: &RawSession,
    head_rev: i64,
    max_file_size: i64,
    include_binary: bool,
    want_map: &HashMap<String, usize>,
    re: &ByteRegex,
    base_url: &str,
    dir_rel: &str,
) -> Result<HashMap<usize, ScanOutcome>, String> {
    let mut results: HashMap<usize, ScanOutcome> = HashMap::new();
    ws.stream_files(head_rev, &[], max_file_size, |rel, bytes, crev| {
        if let Some(idx) = want_map.get(rel) {
            let full_url = if dir_rel.is_empty() {
                format!("{}/{}", base_url.trim_end_matches('/'), rel)
            } else {
                format!("{}/{}/{}", base_url.trim_end_matches('/'), dir_rel, rel)
            };
            let rel_full = if dir_rel.is_empty() { rel.to_string() } else { format!("{}/{}", dir_rel, rel) };
            let c = if crev > 0 { crev } else { head_rev };
            let out = scan_bytes(&full_url, &rel_full, bytes, c, "remote_stream", true, re, include_binary);
            results.insert(*idx, out);
        }
        false
    })?;
    Ok(results)
}

fn trim_ascii(mut s: &[u8]) -> &[u8] {
    while let Some((first, rest)) = s.split_first() {
        if first.is_ascii_whitespace() { s = rest; } else { break; }
    }
    while let Some((last, rest)) = s.split_last() {
        if last.is_ascii_whitespace() { s = rest; } else { break; }
    }
    s
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}
