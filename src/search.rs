use crate::engine::SvnEngine;
use regex::Regex;
use serde_json::{json, Value};

impl SvnEngine {
    /// High-speed hybrid grep on remote SVN URLs (zero checkout):
    /// 1. Uses local wc.db metadata index (when a local WC covers target URL) to enumerate candidate file paths instantly.
    /// 2. Reads files in parallel via cached RA session + CAS + local working-file pristine verification.
    pub fn grep(&self, target: &str, pattern: &str, max_files: usize, max_hits: usize, file_ext: Option<&str>, max_depth_dirs: usize) -> Result<Value, String> {
        let (url, rel) = self.rel_to_repo(target);
        let re = Regex::new(pattern).map_err(|e| format!("invalid regex '{}': {}", pattern, e))?;
        let _ = self.wc_index.ensure_loaded(&[]);
        let head = self.head_rev(false)?;

        let mut candidates: Vec<String> = Vec::new();
        let mut source_hint = "remote_bfs";

        if let Some(wc) = self.wc_index.find_covering_wc(&url) {
            if let Ok(conn_arc) = self.wc_index.get_conn(&wc.wc_db) {
                let conn = conn_arc.lock().unwrap();
                let rel_wc = url.strip_prefix(&(wc.wc_url.clone() + "/")).unwrap_or("");
                let prefix = if rel_wc.is_empty() { "%".to_string() } else { format!("{}/%", rel_wc) };
                if let Ok(mut stmt) = conn.prepare(
                    "SELECT local_relpath FROM NODES WHERE op_depth=0 AND presence='normal' AND kind='file' AND local_relpath LIKE ?1 LIMIT ?2"
                ) {
                    let limit_rows = (max_files * 20).max(20000) as i64;
                    if let Ok(rows) = stmt.query_map(rusqlite::params![prefix, limit_rows], |r| r.get::<_, String>(0)) {
                        for r in rows.flatten() {
                            if let Some(ext) = file_ext {
                                if !r.ends_with(ext) {
                                    continue;
                                }
                            }
                            candidates.push(format!("{}/{}", wc.wc_url, r));
                            if candidates.len() >= max_files {
                                break;
                            }
                        }
                    }
                };
            }
            if !candidates.is_empty() {
                source_hint = "wc_metadata_index_parallel_ra";
            }
        }

        if candidates.is_empty() {
            self.bfs_collect_files(&url, &rel, head, max_depth_dirs, file_ext, max_files, &mut candidates);
        }

        // Use local WC pristine-equivalent working files when we can verify (with ONE log on the target subtree) that candidates didn't change.
        let mut wc_prefill: Vec<Option<Value>> = (0..candidates.len()).map(|_| None).collect();
        if !candidates.is_empty() {
            if let Some(wc) = self.wc_index.find_covering_wc(&url) {
                if head > wc.base_rev {
                    // Pull changed paths ONLY for the target subtree URL (much smaller than whole WC root)
                    if let Ok(log_v) = self.with_session_at(&url, |s| s.log("", head, wc.base_rev + 1, 0, true)) {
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
                            if changed.contains(&cand_rel_repo) {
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
                                        wc_prefill[i] = Some(serde_json::json!({
                                            "target": cand_u, "ok": true, "rev": head, "content": String::from_utf8_lossy(&data),
                                            "source": "local_wc_verified"
                                        }));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        let need_net: Vec<(usize, String)> = candidates.iter().enumerate().filter(|(i, _)| wc_prefill[*i].is_none()).map(|(i, s)| (i, s.clone())).collect();
        if !need_net.is_empty() {
            let net_strs: Vec<String> = need_net.iter().map(|(_, s)| s.clone()).collect();
            let fetched = self.cat_many(&net_strs, -1, 16);
            for ((orig_idx, _), fv) in need_net.iter().zip(fetched.into_iter()) {
                if *orig_idx < wc_prefill.len() {
                    wc_prefill[*orig_idx] = Some(fv);
                }
            }
        }
        let results: Vec<Value> = wc_prefill.into_iter().flatten().collect();
        let mut hits = Vec::new();
        let mut files_scanned = 0usize;
        let mut cache_hits = 0u64;
        let mut network_reads = 0u64;
        for r in results {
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
                            break;
                        }
                    }
                }
                if hits.len() >= max_hits {
                    break;
                }
            }
        }

        Ok(json!({
            "target": url,
            "pattern": pattern,
            "rev": head,
            "source_hint": source_hint,
            "candidate_files": candidates.len(),
            "files_scanned": files_scanned,
            "local_cache_hits": cache_hits,
            "remote_ra_reads": network_reads,
            "hit_count": hits.len(),
            "hits": hits,
        }))
    }

    fn bfs_collect_files(&self, base_url: &str, base_rel: &str, rev: i64, max_depth_dirs: usize, file_ext: Option<&str>, max_files: usize, out: &mut Vec<String>) {
        let mut queue: Vec<(String, usize)> = vec![(base_rel.to_string(), 0)];
        while !queue.is_empty() && out.len() < max_files {
            let n = queue.len().min(12);
            let batch: Vec<(String, usize)> = queue.drain(..n).collect();
            let mut fetched = Vec::new();
            std::thread::scope(|scope| {
                let mut hs = Vec::new();
                for (drel, depth) in &batch {
                    hs.push(scope.spawn(move || {
                        let res = self.with_session_at(base_url, |s| s.get_dir(drel, rev));
                        (drel.clone(), *depth, res)
                    }));
                }
                for h in hs {
                    if let Ok(x) = h.join() {
                        fetched.push(x);
                    }
                }
            });
            for (drel, depth, res) in fetched {
                if let Ok(v) = res {
                    if let Some(entries) = v.get("entries").and_then(|e| e.as_object()) {
                        for (name, info) in entries {
                            let kind = info.get("kind").and_then(|k| k.as_i64()).unwrap_or(0);
                            let child_rel = if drel.is_empty() { name.clone() } else { format!("{}/{}", drel, name) };
                            if kind == 1 {
                                if let Some(ext) = file_ext {
                                    if !name.ends_with(ext) {
                                        continue;
                                    }
                                }
                                out.push(format!("{}/{}", base_url, child_rel));
                                if out.len() >= max_files {
                                    return;
                                }
                            } else if kind == 2 && (max_depth_dirs == 0 || depth < max_depth_dirs) {
                                queue.push((child_rel, depth + 1));
                            }
                        }
                    }
                }
            }
        }
    }
}
