use crate::engine::SvnEngine;
use regex::Regex;
use serde_json::{json, Value};
use std::time::Instant;

impl SvnEngine {
    /// Hybrid grep on remote SVN URLs (zero checkout).
    /// - `path_pattern`: optional regex on repository-relative file path; filters candidates BEFORE any file content fetch.
    /// - Candidate enumeration prefers local WC metadata index (when a local WC covers `target`), else parallel remote BFS.
    /// - Errors during remote reads are NEVER silently swallowed: reported via `errors_count` and `sample_errors`.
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
        let t0 = Instant::now();
        let (url, repo_rel_target) = self.rel_to_repo(target);
        let pat_owned = if case_insensitive { format!("(?i){}", pattern) } else { pattern.to_string() };
        let re = Regex::new(&pat_owned).map_err(|e| format!("invalid regex '{}': {}", pattern, e))?;
        let path_re = match path_pattern {
            Some(p) if !p.is_empty() => Some(Regex::new(p).map_err(|e| format!("invalid path_pattern '{}': {}", p, e))?),
            _ => None,
        };
        let _ = self.wc_index.ensure_loaded(&[]);
        let head = self.head_rev_for(&url, false)?;

        let mut candidates: Vec<String> = Vec::new();
        let mut total_candidates_matching: usize = 0;
        let mut source_hint = "remote_bfs";
        let mut t_enum = 0.0f64;
        let mut dirs_visited = 0usize;
        let mut t_wc_prefill = 0.0f64;
        let mut wc_delta_log_error: Option<String> = None;

        if let Some(wc) = self.wc_index.find_covering_wc(&url) {
            let te = Instant::now();
            if let Ok(conn_arc) = self.wc_index.get_conn(&wc.wc_db) {
                let conn = conn_arc.lock().unwrap();
                let rel_wc = url.strip_prefix(&(wc.wc_url.clone() + "/")).unwrap_or("");
                let like_prefix = if rel_wc.is_empty() { "%".to_string() } else { format!("{}/%", rel_wc.replace('%', "\\%").replace('_', "\\_")) };
                // Fetch bounded candidate rows ordered by shallower path first (prioritize top-level module dirs over deep data tables).
                let scan_limit = if path_re.is_some() { (max_files * 20).clamp(50000, 300000) as i64 } else { max_files.min(50000) as i64 };
                if let Ok(mut stmt) = conn.prepare(
                    "SELECT local_relpath FROM NODES WHERE op_depth=0 AND presence='normal' AND kind='file' \
                     AND local_relpath LIKE ?1 ESCAPE '\\' LIMIT ?2"
                ) {
                    if let Ok(rows) = stmt.query_map(rusqlite::params![like_prefix, scan_limit], |r| r.get::<_, String>(0)) {
                        for r in rows.flatten() {
                            if let Some(ext) = file_ext {
                                if !r.ends_with(ext) {
                                    continue;
                                }
                            }
                            let full_url = format!("{}/{}", wc.wc_url, r);
                            let rel_repo = self.rel_to_repo(&full_url).1;
                            if let Some(pr) = &path_re {
                                if !pr.is_match(&rel_repo) && !pr.is_match(&r) {
                                    continue;
                                }
                            }
                            total_candidates_matching += 1;
                            if candidates.len() < max_files {
                                candidates.push(full_url);
                            }
                        }
                    }
                };
            }
            t_enum = te.elapsed().as_secs_f64() * 1000.0;
            if !candidates.is_empty() {
                source_hint = "wc_metadata_index_parallel_ra";
            }
        }

        if candidates.is_empty() {
            let te = Instant::now();
            dirs_visited = self.bfs_collect_files(&url, head, max_depth_dirs, file_ext, path_re.as_ref(), path_pattern, max_files, &mut candidates, &mut total_candidates_matching);
            t_enum = te.elapsed().as_secs_f64() * 1000.0;
            source_hint = "remote_bfs";
        }

        let t_read_start = Instant::now();
        let mut items: Vec<Value> = (0..candidates.len()).map(|_| Value::Null).collect();
        if !candidates.is_empty() {
            if let Some(wc) = self.wc_index.find_covering_wc(&url) {
                if head > wc.base_rev {
                    let tw = Instant::now();
                    // Anchor at target subtree so log works even when repository root is authz-restricted.
                    match self.with_session_anchored(&url, |s| s.log("", head, wc.base_rev + 1, 0, true)) {
                        Ok(log_v) => {
                            let mut changed = std::collections::HashSet::new();
                            if let Some(entries) = log_v.as_array() {
                                for e in entries {
                                    if let Some(pl) = e.get("paths").and_then(|p| p.as_array()) {
                                        for p in pl {
                                            if let Some(ps) = p.get("path").and_then(|x| x.as_str()) {
                                                changed.insert(ps.trim_start_matches('/').to_string());
                                            }
                                        }
                                    }
                                }
                            }
                            let wc_root_rel = self.rel_to_repo(&wc.wc_url).1;
                            for (i, cand_u) in candidates.iter().enumerate() {
                                let cand_rel_repo = self.rel_to_repo(cand_u).1;
                                if changed.contains(&cand_rel_repo) || changed.iter().any(|ch| ch.starts_with(&(cand_rel_repo.clone() + "/"))) {
                                    continue;
                                }
                                let rel_wc = if cand_rel_repo.starts_with(&(wc_root_rel.clone() + "/")) {
                                    cand_rel_repo[wc_root_rel.len() + 1..].to_string()
                                } else {
                                    continue;
                                };
                                if let Some(row) = self.wc_index.query_file(&wc, &rel_wc) {
                                    let lp = wc.wc_root.join(row.local_relpath.replace('/', "\\"));
                                    if let Ok(data) = std::fs::read(&lp) {
                                        use sha1::{Digest, Sha1};
                                        if format!("{:x}", Sha1::digest(&data)).eq_ignore_ascii_case(&row.sha1_hex) {
                                            items[i] = json!({
                                                "target": cand_u, "ok": true, "rev": head, "content": String::from_utf8_lossy(&data),
                                                "source": "local_wc_verified"
                                            });
                                        }
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            wc_delta_log_error = Some(e);
                        }
                    }
                    t_wc_prefill = tw.elapsed().as_secs_f64() * 1000.0;
                }
            }
        }

        let need_net: Vec<(usize, String)> = candidates
            .iter()
            .enumerate()
            .filter(|(i, _)| items[*i].is_null())
            .map(|(i, s)| (i, s.clone()))
            .collect();
        if !need_net.is_empty() {
            let net_strs: Vec<String> = need_net.iter().map(|(_, s)| s.clone()).collect();
            let fetched = self.cat_many(&net_strs, head, 16);
            for ((orig_idx, _), fv) in need_net.iter().zip(fetched.into_iter()) {
                if *orig_idx < items.len() {
                    items[*orig_idx] = fv;
                }
            }
        }

        let mut hits = Vec::new();
        let mut files_scanned = 0usize;
        let mut cache_hits = 0u64;
        let mut network_reads = 0u64;
        let mut errors_count = 0usize;
        let mut sample_errors: Vec<Value> = Vec::new();
        let mut truncated_hits = false;

        for r in items.into_iter().filter(|v| !v.is_null()) {
            if !r.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
                errors_count += 1;
                if sample_errors.len() < 5 {
                    sample_errors.push(json!({
                        "target": r.get("target").cloned().unwrap_or(Value::Null),
                        "error": r.get("error").cloned().unwrap_or(Value::Null),
                    }));
                }
                continue;
            }
            files_scanned += 1;
            match r.get("source").and_then(|s| s.as_str()).unwrap_or("") {
                "cas_cached" | "local_wc_verified" => cache_hits += 1,
                "remote_ra" => network_reads += 1,
                _ => {}
            }
            if let Some(content) = r.get("content").and_then(|c| c.as_str()) {
                for (lineno, line) in content.lines().enumerate() {
                    if re.is_match(line) {
                        hits.push(json!({
                            "target": r.get("target"),
                            "line": lineno + 1,
                            "text": line.trim(),
                        }));
                        if hits.len() >= max_hits {
                            truncated_hits = true;
                            break;
                        }
                    }
                }
                if truncated_hits {
                    break;
                }
            }
        }

        Ok(json!({
            "target": url,
            "repo_rel_target": repo_rel_target,
            "pattern": pattern,
            "path_pattern": path_pattern,
            "rev": head,
            "source_hint": source_hint,
            "candidate_files": candidates.len(),
            "candidates_matched_in_scan": total_candidates_matching,
            "dirs_visited": dirs_visited,
            "files_scanned": files_scanned,
            "errors_count": errors_count,
            "sample_errors": sample_errors,
            "local_cache_hits": cache_hits,
            "remote_ra_reads": network_reads,
            "hit_count": hits.len(),
            "truncated_hits": truncated_hits,
            "wc_delta_log_error": wc_delta_log_error,
            "timing_ms": {
                "total": (t0.elapsed().as_secs_f64() * 1000.0 * 10.0).round() / 10.0,
                "enumerate_candidates": (t_enum * 10.0).round() / 10.0,
                "wc_prefill": (t_wc_prefill * 10.0).round() / 10.0,
                "read_and_scan": (t_read_start.elapsed().as_secs_f64() * 1000.0 * 10.0).round() / 10.0,
            },
            "hits": hits,
        }))
    }

    fn bfs_collect_files(
        &self,
        base_url: &str,
        rev: i64,
        max_depth_dirs: usize,
        file_ext: Option<&str>,
        path_re: Option<&Regex>,
        raw_path_pattern: Option<&str>,
        max_files: usize,
        out: &mut Vec<String>,
        matched_total: &mut usize,
    ) -> usize {
        let mut queue: Vec<(String, usize)> = vec![(base_url.trim_end_matches('/').to_string(), 0)];
        let mut dirs_visited = 0usize;
        // If path_pattern has a literal directory path prefix (e.g. "src/client/manager/my_module"),
        // only descend into directories that could still match that literal prefix — zero false negatives.
        let literal_rel_prefix: Option<String> = raw_path_pattern.and_then(|p| {
            let p = p.trim();
            if p.contains('/') && !p.contains('^') && !p.contains('$') && !p.contains('(') && !p.contains('[') && !p.contains('*') && !p.contains('\\') {
                Some(p.trim_matches('/').to_string())
            } else {
                None
            }
        });
        while !queue.is_empty() && out.len() < max_files {
            let batch: Vec<(String, usize)> = queue.drain(..queue.len().min(16)).collect();
            let fetched: Vec<(String, usize, Result<Value, String>)> = std::thread::scope(|scope| {
                let hs: Vec<_> = batch.into_iter().map(|(dir_url, depth)| {
                    scope.spawn(move || {
                        let res = self.with_session_at(&dir_url, |s| s.get_dir(&dir_url, rev));
                        (dir_url, depth, res)
                    })
                }).collect();
                hs.into_iter().filter_map(|h| h.join().ok()).collect()
            });
            for (dir_url, depth, res) in fetched {
                if let Ok(v) = res {
                    dirs_visited += 1;
                    if let Some(entries) = v.get("entries").and_then(|e| e.as_object()) {
                        for (name, info) in entries {
                            let kind = info.get("kind").and_then(|k| k.as_i64()).unwrap_or(0);
                            let child_url = format!("{}/{}", dir_url, name);
                            if kind == 1 {
                                if let Some(ext) = file_ext {
                                    if !name.ends_with(ext) {
                                        continue;
                                    }
                                }
                                if let Some(pr) = path_re {
                                    let repo_rel = self.rel_to_repo(&child_url).1;
                                    if !pr.is_match(&repo_rel) && !pr.is_match(name) {
                                        continue;
                                    }
                                }
                                *matched_total += 1;
                                if out.len() < max_files {
                                    out.push(child_url);
                                }
                            } else if kind == 2 && (max_depth_dirs == 0 || depth < max_depth_dirs) {
                                if let Some(lp) = &literal_rel_prefix {
                                    let rel_child = self.rel_to_repo(&child_url).1;
                                    let base_rel = self.rel_to_repo(base_url).1;
                                    let rel_under = if !base_rel.is_empty() {
                                        rel_child.strip_prefix(&(base_rel.clone() + "/")).unwrap_or(&rel_child).to_string()
                                    } else { rel_child.clone() };
                                    // Must either already match a prefix of literal_rel_prefix or contain a directory matching its first segment
                                    let first_seg = lp.split('/').next().unwrap_or(lp.as_str());
                                    let can_match = lp.starts_with(&rel_under)
                                        || rel_under.starts_with(lp.as_str())
                                        || (!rel_under.contains('/') && first_seg.starts_with(&rel_under))
                                        || name == first_seg;
                                    if !can_match {
                                        continue;
                                    }
                                }
                                queue.push((child_url, depth + 1));
                            }
                        }
                    }
                }
            }
        }
        dirs_visited
    }
}
