use crate::engine::SvnEngine;
use crate::ffi::{
    merge3, mergeinfo_add_revs, mergeinfo_filter_eligible, wc_checkout, wc_commit,
    wc_merge_ranges, wc_status, wc_update, CommitOp,
};
use serde_json::{json, Value};
use sha1::Digest;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

fn parent_dir_rel(rel: &str) -> String {
    match rel.rfind('/') {
        Some(p) => rel[..p].to_string(),
        None => String::new(),
    }
}

fn is_binary_bytes(bytes: &[u8]) -> bool {
    crate::review::diff::is_probably_binary(bytes)
}

impl SvnEngine {
    fn get_existing_mergeinfo_str(&self, dst_full: &str) -> String {
        // Read the actual svn:mergeinfo property (explicit property on dst_full) via remote proplist.
        // If it is empty, return "" (meaning no explicit property set on this node -> we will set explicit on merge).
        let rel = self.rel_to_repo(dst_full).1;
        if let Ok(v) = self.proplist(dst_full, -1) {
            if let Some(s) = v.get("svn:mergeinfo").and_then(|x| x.as_str()) {
                return s.to_string();
            }
        }
        let _ = rel;
        String::new()
    }

    pub fn with_read_session_pub<T, F>(&self, target_url: &str, f: F) -> Result<T, String>
    where
        F: FnOnce(&crate::ffi::RawSession) -> Result<T, String>,
    {
        let anchor = if target_url.is_empty() { &self.repo_root } else { target_url };
        self.with_session_at(anchor, f)
    }

    fn with_repo_rel_file_at(&self, full_url: &str, rev: i64) -> Option<(Vec<u8>, i64)> {
        let (u, _repo_rel) = self.rel_to_repo(full_url);
        self.with_read_session_pub(&u, |s| s.get_file(&u, rev))
            .ok()
            .map(|(bytes, meta)| {
                let crev = meta.get("committed_rev").and_then(|v| v.as_i64()).unwrap_or(rev);
                (bytes, crev)
            })
    }

    fn remote_node_exists(&self, full_url: &str) -> bool {
        let (u, _rel) = self.rel_to_repo(full_url);
        self.with_read_session_pub(&u, |s| s.stat(&u, -1))
            .ok()
            .and_then(|v| v.get("exists").and_then(|x| x.as_bool()))
            .unwrap_or(false)
    }

    /// Pure zero-WC remote cherry-pick merge using in-memory libsvn_diff three-way merge.
    /// - Text files: 3-way merge against (r-1, r) source revisions with target HEAD bytes.
    /// - Binary files: never text-merged; conflicts preserve target bytes and are reported via
    ///   conflict_details (pass resolve_policy="source"/"theirs" to take source binary).
    /// - Missing target modified on source (M with target absent): missing-target conflict;
    ///   never silently create it unless resolve_policy="source"/"theirs" or action is "A".
    #[allow(clippy::too_many_arguments)]
    pub fn merge_remote(
        &self,
        src_url: &str,
        dst_url: &str,
        revs: &[i64],
        commit: bool,
        dry_run: bool,
        resolve_policy: &str,
        record_mergeinfo: bool,
        resolved_overrides: &HashMap<String, String>,
        log_msg: &str,
        include_prefixes: &[String],
        exclude_regexes: &[String],
    ) -> Result<Value, String> {
        if revs.is_empty() {
            return Err("merge requires non-empty explicit revisions".into());
        }
        let src_full = self.normalize_url(src_url);
        let dst_full = self.normalize_url(dst_url);
        let mut sorted_revs: Vec<i64> = revs.to_vec();
        sorted_revs.sort();
        sorted_revs.dedup();

        let src_rel = self.rel_to_repo(&src_full).1;
        let ex_res: Vec<regex::Regex> = exclude_regexes
            .iter()
            .filter_map(|pat| regex::Regex::new(pat).ok())
            .collect();
        let passes_filter = |rel: &str| -> bool {
            if rel.is_empty() {
                return true;
            }
            if !include_prefixes.is_empty() {
                let matched = include_prefixes.iter().any(|pfx| {
                    let p = pfx.trim_matches('/');
                    rel == p || rel.starts_with(&(p.to_string() + "/"))
                });
                if !matched {
                    return false;
                }
            }
            for re in &ex_res {
                if re.is_match(rel) {
                    return false;
                }
            }
            true
        };

        let existing_mi = self.get_existing_mergeinfo_str(&dst_full);
        let eligible_revs = mergeinfo_filter_eligible(&existing_mi, &src_rel, &sorted_revs).unwrap_or_else(|_| sorted_revs.clone());

        let want_source = matches!(resolve_policy, "source" | "theirs");
        let want_target = matches!(resolve_policy, "target" | "mine");

        let mut work_files: HashMap<String, Option<Vec<u8>>> = HashMap::new();
        let mut base_revs: HashMap<String, i64> = HashMap::new();
        let mut clean_files: HashSet<String> = HashSet::new();
        let mut conflict_files: HashMap<String, Value> = HashMap::new();
        let mut touch_meta: HashMap<String, Value> = HashMap::new();
        let mut dir_deletes: Vec<String> = Vec::new();
        let mut applied_revs = Vec::new();
        let mut skipped_revs = Vec::new();
        let mut errors = Vec::new();
        let mut dir_prop_maps: HashMap<String, HashMap<String, Option<String>>> = HashMap::new();
        let mut dir_prop_base_maps: HashMap<String, HashMap<String, String>> = HashMap::new();

        // Fetch per-revision log entries concurrently using the pooled RA sessions.
        let mut rev_entries: Vec<(i64, Option<Value>, Option<String>)> = Vec::new();
        for chunk in eligible_revs.chunks(8) {
            let mut out_chunk: Vec<(i64, Option<Value>, Option<String>)> = std::thread::scope(|scope| {
                let handles: Vec<_> = chunk
                    .iter()
                    .map(|&r| {
                        let src_full = src_full.clone();
                        scope.spawn(move || match self.log(&src_full, r, r, 1, true) {
                            Ok(v) => {
                                if let Some(arr) = v.as_array() {
                                    if let Some(first) = arr.first() {
                                        return (r, Some(first.clone()), None);
                                    }
                                }
                                (r, None, None)
                            }
                            Err(e) => (r, None, Some(e)),
                        })
                    })
                    .collect();
                handles.into_iter().map(|h| h.join().unwrap_or((0, None, Some("log worker panicked".into())))).collect()
            });
            rev_entries.append(&mut out_chunk);
        }
        rev_entries.sort_by_key(|x| x.0);

        for (r, entry_opt, log_err) in rev_entries {
            if let Some(e) = log_err {
                errors.push(json!({"rev": r, "error": e}));
                continue;
            }
            let entry = match entry_opt {
                Some(v) => v,
                None => {
                    skipped_revs.push(json!({"rev": r, "reason": "revision not found on src_url"}));
                    continue;
                }
            };

            let mut changed_under_src: Vec<(String, String, i64, Value)> = Vec::new();
            let mut has_any_inside = false;
            if let Some(paths) = entry.get("paths").and_then(|p| p.as_array()) {
                for p in paths {
                    let p_abs = p.get("path").and_then(|v| v.as_str()).unwrap_or("").trim_start_matches('/');
                    let inside = if src_rel.is_empty() || p_abs == src_rel { true } else { p_abs.starts_with(&(src_rel.clone() + "/")) };
                    if !inside {
                        continue;
                    }
                    has_any_inside = true;
                    let rel_sub = if src_rel.is_empty() { p_abs.to_string() } else if p_abs == src_rel { String::new() } else { p_abs[src_rel.len() + 1..].to_string() };
                    if rel_sub.is_empty() {
                        continue;
                    }
                    let action = p.get("action").and_then(|v| v.as_str()).unwrap_or("M").to_string();
                    let kind = p.get("kind").and_then(|v| v.as_i64()).unwrap_or(0);
                    changed_under_src.push((rel_sub, action, kind, p.clone()));
                }
            }

            if !has_any_inside {
                skipped_revs.push(json!({"rev": r, "reason": "revision has no changes inside src_url"}));
                continue;
            }

            let mut file_jobs: Vec<(String, String)> = Vec::new();
            let mut dir_only_changes: Vec<(String, String)> = Vec::new();
            let mut dir_prop_candidates: Vec<String> = Vec::new();
            for (rel_sub, action, kind, info) in &changed_under_src {
                if !passes_filter(rel_sub) {
                    continue;
                }
                if *kind == 2 || info.get("kind").and_then(|v| v.as_i64()) == Some(2) {
                    if action == "D" || action == "R" {
                        dir_only_changes.push((rel_sub.clone(), "D".to_string()));
                    } else if action == "M" {
                        dir_prop_candidates.push(rel_sub.clone());
                    }
                    continue;
                }
                file_jobs.push((rel_sub.clone(), action.clone()));
            }

            // Pre-fetch source (r-1, r) and target HEAD bytes concurrently.
            // dst_tuple = (bytes, committed_rev); dst committed_rev must be the file's last-changed rev
            // (from stat) to match our commit editor's optimistic lock check (dent->created_rev > base_rev).
            let fetched: HashMap<String, (Option<Vec<u8>>, Option<Vec<u8>>, Option<Vec<u8>>, i64)> = std::thread::scope(|scope| {
                let handles: Vec<_> = file_jobs
                    .iter()
                    .map(|(rel_sub, action)| {
                        let src_full = src_full.clone();
                        let dst_full = dst_full.clone();
                        scope.spawn(move || {
                            let s_url = format!("{}/{}", src_full, rel_sub);
                            let d_url = format!("{}/{}", dst_full, rel_sub);
                            let prev = if action == "A" { None } else { self.with_repo_rel_file_at(&s_url, r - 1).map(|x| x.0) };
                            let cur = if action == "D" { None } else { self.with_repo_rel_file_at(&s_url, r).map(|x| x.0) };
                            let dst_stat = self.info(&d_url, -1).ok().and_then(|v| v.get("stat").cloned());
                            let dst_exists = dst_stat.as_ref().and_then(|v| v.get("exists")).and_then(|x| x.as_bool()).unwrap_or(false);
                            let dst = if dst_exists { self.with_repo_rel_file_at(&d_url, -1).map(|x| x.0) } else { None };
                            let dst_crev = dst_stat.as_ref().and_then(|v| v.get("created_rev")).and_then(|x| x.as_i64()).unwrap_or(-1);
                            (rel_sub.clone(), (prev, cur, dst, if dst_exists { dst_crev } else { -1 }))
                        })
                    })
                    .collect();
                handles.into_iter().filter_map(|h| h.join().ok()).collect()
            });

            let mut touched_any = false;
            file_jobs.sort_by(|a, b| {
                let ad = if a.1 == "D" { 0 } else { 1 };
                let bd = if b.1 == "D" { 0 } else { 1 };
                ad.cmp(&bd).then(a.0.cmp(&b.0))
            });

            for (rel_sub, action) in &file_jobs {
                touched_any = true;
                let (src_prev_opt, src_cur_opt, dst_initial_bytes, dst_crev) =
                    fetched.get(rel_sub).cloned().unwrap_or((None, None, None, -1));
                if !work_files.contains_key(rel_sub) {
                    base_revs.insert(rel_sub.clone(), dst_crev);
                    work_files.insert(rel_sub.clone(), dst_initial_bytes);
                }

                touch_meta.insert(
                    rel_sub.clone(),
                    json!({
                        "last_rev": r,
                        "action": action,
                        "src_base_rev": r - 1,
                        "src_prev_size": src_prev_opt.as_ref().map(|b| b.len()),
                        "src_cur_size": src_cur_opt.as_ref().map(|b| b.len()),
                    }),
                );

                if action == "D" {
                    if work_files.get(rel_sub).and_then(|v| v.as_ref()).is_some() {
                        work_files.insert(rel_sub.clone(), None);
                    }
                    clean_files.insert(rel_sub.clone());
                    conflict_files.remove(rel_sub);
                    continue;
                }

                let source = src_cur_opt.clone().unwrap_or_default();
                let ancestor = src_prev_opt.clone().unwrap_or_default();
                let local_opt = work_files.get(rel_sub).cloned().flatten();

                if action != "A" && !ancestor.is_empty() && source == ancestor {
                    continue;
                }

                let binary_involved = is_binary_bytes(&source)
                    || is_binary_bytes(&ancestor)
                    || local_opt.as_ref().map(|b| is_binary_bytes(b)).unwrap_or(false);

                if binary_involved {
                    let bconf: Option<&str> = match &local_opt {
                        None => if action == "M" { Some("binary_target_missing") } else { None },
                        Some(lb) => {
                            if lb == &source || lb == &ancestor {
                                None
                            } else if action == "A" {
                                Some("binary_add_add_conflict")
                            } else {
                                Some("binary_both_modified")
                            }
                        }
                    };
                    if let Some(bk) = bconf {
                        if want_source {
                            work_files.insert(rel_sub.clone(), Some(source.clone()));
                            clean_files.insert(rel_sub.clone());
                            conflict_files.remove(rel_sub);
                        } else if want_target {
                            work_files.insert(rel_sub.clone(), local_opt.clone());
                            conflict_files.remove(rel_sub);
                        } else {
                            work_files.insert(rel_sub.clone(), local_opt.clone());
                            clean_files.remove(rel_sub);
                            let src_key = self.cache.put_blob(&source);
                            conflict_files.insert(
                                rel_sub.clone(),
                                json!({
                                    "kind": bk,
                                    "is_binary": true,
                                    "source_cache_key": src_key,
                                    "source_size": source.len(),
                                    "src_base_size": ancestor.len(),
                                    "base_rev": base_revs.get(rel_sub).copied().unwrap_or(-1),
                                    "note": format!("二进制文件冲突（{}）：目标分支二进制与源基版本不同，禁止自动行合并/写入冲突标记。已保留目标分支当前二进制；源 r{} 二进制（{} 字节）可通过 cache key 恢复，确认采用源二进制时传 resolve_policy=source 或在审阅单中处理。", bk, r, source.len()),
                                }),
                            );
                        }
                    } else {
                        work_files.insert(rel_sub.clone(), Some(source.clone()));
                        clean_files.insert(rel_sub.clone());
                        conflict_files.remove(rel_sub);
                    }
                    continue;
                }

                match local_opt {
                    None => {
                        if action == "M" && !ancestor.is_empty() && source != ancestor {
                            if want_source {
                                work_files.insert(rel_sub.clone(), Some(source.clone()));
                                clean_files.insert(rel_sub.clone());
                            } else if want_target {
                                work_files.insert(rel_sub.clone(), None);
                            } else {
                                work_files.insert(rel_sub.clone(), None);
                                clean_files.remove(rel_sub);
                                conflict_files.insert(
                                    rel_sub.clone(),
                                    json!({
                                        "kind": "target_missing_modified_on_source",
                                        "is_binary": false,
                                        "missing_target": true,
                                        "source_text": String::from_utf8_lossy(&source).into_owned(),
                                        "content_with_markers": String::from_utf8_lossy(&source).into_owned(),
                                        "base_rev": -1,
                                        "note": format!("源 r{} 修改了目标分支不存在的文件（缺失目标/树冲突）。已附上源 r{} 内容供审阅对比；默认不自动新建到目标分支，也不会自动提交此项。", r, r),
                                    }),
                                );
                            }
                        } else {
                            let merged = merge3(&ancestor, &[], &source, false).map(|x| x.0).unwrap_or(source);
                            work_files.insert(rel_sub.clone(), Some(merged));
                            clean_files.insert(rel_sub.clone());
                            conflict_files.remove(rel_sub);
                        }
                    }
                    Some(local_bytes) => {
                        if local_bytes == ancestor || local_bytes == source {
                            clean_files.insert(rel_sub.clone());
                            conflict_files.remove(rel_sub);
                            if local_bytes == ancestor {
                                work_files.insert(rel_sub.clone(), Some(source));
                            }
                            continue;
                        }
                        let (merged, has_c) = merge3(&ancestor, &local_bytes, &source, false)?;
                        if has_c {
                            if want_source {
                                work_files.insert(rel_sub.clone(), Some(source));
                                conflict_files.remove(rel_sub);
                            } else if want_target {
                                work_files.insert(rel_sub.clone(), Some(local_bytes));
                                conflict_files.remove(rel_sub);
                            } else {
                                let content_str = String::from_utf8_lossy(&merged).into_owned();
                                conflict_files.insert(
                                    rel_sub.clone(),
                                    json!({
                                        "kind": "text_conflict_markers",
                                        "is_binary": false,
                                        "content_with_markers": content_str,
                                        "source_text": String::from_utf8_lossy(&source).into_owned(),
                                        "last_rev": r,
                                        "note": "合并产生文本冲突，已附标准冲突标记（<<<<<<< TARGET / >>>>>>> SOURCE），请编辑解决后再提交。",
                                    }),
                                );
                                work_files.insert(rel_sub.clone(), Some(merged));
                                clean_files.remove(rel_sub);
                            }
                        } else {
                            clean_files.insert(rel_sub.clone());
                            conflict_files.remove(rel_sub);
                            work_files.insert(rel_sub.clone(), Some(merged));
                        }
                    }
                }
            }

            // Directory property changes (excluding svn:mergeinfo which is managed on dst root).
            for drel in &dir_prop_candidates {
                if !passes_filter(drel) {
                    continue;
                }
                let s_url = format!("{}/{}", src_full, drel);
                let d_url = format!("{}/{}", dst_full, drel);
                let fetch_p = |url: &str, rev: i64, eng: &SvnEngine| -> HashMap<String, String> {
                    let u = url.to_string();
                    eng.with_read_session_pub(&u, |s| s.proplist(&u, rev))
                        .ok()
                        .and_then(|v| v.as_object().map(|o| o.iter().filter_map(|(k, val)| val.as_str().map(|s| (k.clone(), s.to_string()))).collect()))
                        .unwrap_or_default()
                };
                let base_p = fetch_p(&s_url, r - 1, self);
                let src_p = fetch_p(&s_url, r, self);
                let dst_p = fetch_p(&d_url, -1, self);
                dir_prop_base_maps.entry(drel.clone()).or_insert(dst_p.clone());
                let mut delta = dir_prop_maps.get(drel).cloned().unwrap_or_default();
                let mut keys: Vec<&String> = base_p.keys().chain(src_p.keys()).collect();
                keys.sort();
                keys.dedup();
                for k in keys {
                    if k == "svn:mergeinfo" {
                        continue;
                    }
                    let b = base_p.get(k);
                    let s = src_p.get(k);
                    if b != s {
                        let cur_target = dst_p.get(k);
                        if cur_target != s {
                            delta.insert(k.clone(), s.cloned());
                        }
                    }
                }
                dir_prop_maps.insert(drel.clone(), delta);
                touched_any = true;
            }
            for (drel, _) in &dir_only_changes {
                touched_any = true;
                // Directory deletion: record explicit rm on directory so editor deletes subtree.
                if self.remote_node_exists(&format!("{}/{}", dst_full, drel)) {
                    if !dir_deletes.contains(drel) {
                        dir_deletes.push(drel.clone());
                    }
                }
            }

            if touched_any || changed_under_src.iter().any(|(rel, _, _, _)| passes_filter(rel)) {
                applied_revs.push(r);
            } else {
                skipped_revs.push(json!({"rev": r, "reason": "revision changes filtered out"}));
            }
        }

        for (rel, resolved_content) in resolved_overrides {
            work_files.insert(rel.clone(), Some(resolved_content.as_bytes().to_vec()));
            conflict_files.remove(rel);
            clean_files.insert(rel.clone());
        }

        let mut changed_outputs = Vec::new();
        let mut ops: Vec<CommitOp> = Vec::new();
        let mut sorted_work_rels: Vec<String> = work_files.keys().cloned().collect();
        sorted_work_rels.sort();

        // Fetch current dst bytes for touched files concurrently once to compute accurate diff/change type.
        let remote_now: HashMap<String, Option<(Vec<u8>, i64)>> = std::thread::scope(|scope| {
            let handles: Vec<_> = sorted_work_rels
                .iter()
                .map(|rel| {
                    let dst_full = dst_full.clone();
                    scope.spawn(move || {
                        let u = format!("{}/{}", dst_full, rel);
                        (rel.clone(), self.with_repo_rel_file_at(&u, -1))
                    })
                })
                .collect();
            handles.into_iter().filter_map(|h| h.join().ok()).collect()
        });

        for rel in &sorted_work_rels {
            if conflict_files.contains_key(rel) {
                continue;
            }
            let w = &work_files[rel];
            let crev = base_revs.get(rel).copied().unwrap_or(-1);
            let dst_file_url = format!("{}/{}", dst_full, rel);
            let meta_info = touch_meta.get(rel).cloned().unwrap_or(json!({}));
            match w {
                Some(new_bytes) => {
                    let remote_pair = remote_now.get(rel).and_then(|x| x.clone());
                    let remote_cur = remote_pair.as_ref().map(|x| x.0.clone());
                    let changed = match &remote_cur {
                        Some(old) => old != new_bytes,
                        None => true,
                    };
                    if changed {
                        let binary = is_binary_bytes(new_bytes) || remote_cur.as_ref().map(|b| is_binary_bytes(b)).unwrap_or(false);
                        let eff_base_rev = if remote_pair.is_some() {
                            if base_revs.get(rel).copied().unwrap_or(-1) >= 0 { crev } else { -1 }
                        } else {
                            -1
                        };
                        let change_str = if remote_pair.is_none() { "added" } else { "modified" };
                        let mut item = json!({
                            "path": rel,
                            "url": dst_file_url,
                            "change": change_str,
                            "binary": binary,
                            "base_rev": eff_base_rev,
                            "new_size": new_bytes.len(),
                            "old_size": remote_cur.as_ref().map(|b| b.len()).unwrap_or(0),
                            "meta": meta_info,
                        });
                        if binary {
                            // Large binary: store in engine CAS once, do NOT duplicate base64/diff strings.
                            let bkey = self.cache.put_blob(new_bytes);
                            item["cache_blob_key"] = json!(bkey);
                            item["new_sha1"] = json!(format!("{:x}", sha1::Sha1::digest(new_bytes)));
                            item["old_sha1"] = json!(remote_cur.as_ref().map(|b| format!("{:x}", sha1::Sha1::digest(b))).unwrap_or_default());
                        } else {
                            let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, new_bytes);
                            item["new_content_base64"] = json!(b64);
                        }
                        changed_outputs.push(item);
                        ops.push(CommitOp::put(&dst_file_url, new_bytes.clone(), eff_base_rev));
                    }
                }
                None => {
                    if remote_now.get(rel).and_then(|x| x.as_ref()).is_some() {
                        changed_outputs.push(json!({"path": rel, "url": dst_file_url, "change": "deleted", "base_rev": crev, "meta": meta_info}));
                        ops.push(CommitOp::rm(&dst_file_url, crev));
                    }
                }
            }
        }

        for dd in &dir_deletes {
            if !work_files.keys().any(|p| p.starts_with(&(dd.clone() + "/"))) {
                ops.push(CommitOp::rm(&format!("{}/{}", dst_full, dd), -1));
            }
        }
        for (drel, delta) in &dir_prop_maps {
            let dir_url = format!("{}/{}", dst_full, drel.trim_matches('/'));
            for (k, v) in delta {
                match v {
                    Some(val) => ops.push(CommitOp::prop_set(&dir_url, k, val, true)),
                    None => ops.push(CommitOp::prop_del(&dir_url, k, true)),
                }
            }
        }

        let mut new_mi_str = None;
        if record_mergeinfo && !applied_revs.is_empty() {
            if let Ok(merged) = mergeinfo_add_revs(&existing_mi, &src_rel, &applied_revs) {
                if merged.trim() != existing_mi.trim() {
                    new_mi_str = Some(merged);
                }
            }
        }

        let has_conflicts = !conflict_files.is_empty();
        let mut committed = false;
        let mut commit_info = Value::Null;
        let mut commit_skipped_reason: Option<String> = None;

        if commit && !dry_run {
            if has_conflicts && resolve_policy == "postpone" {
                commit_skipped_reason = Some(format!(
                    "commit aborted because {} conflicted file(s) are unresolved (postpone policy). Pass resolved_overrides or choose resolve_policy.",
                    conflict_files.len()
                ));
            } else if ops.is_empty() && new_mi_str.is_none() {
                commit_skipped_reason = Some("no changes to commit (already merged or identical)".into());
            } else {
                let mut final_ops = ops.clone();
                if let Some(mi_s) = &new_mi_str {
                    final_ops.push(CommitOp::prop_set(&dst_full, "svn:mergeinfo", mi_s, true));
                }
                let sess = self.ctx.open_session(&self.repo_root)?;
                match sess.commit_ops(log_msg, &final_ops, false) {
                    Ok(res) => {
                        committed = res.get("committed").and_then(|b| b.as_bool()).unwrap_or(false);
                        commit_info = res;
                    }
                    Err(e) => {
                        return Err(format!("zero-WC merge commit failed (transaction aborted, remote unchanged): {}", e));
                    }
                }
            }
        }

        let mut conflict_details = Vec::new();
        let mut sorted_cf: Vec<String> = conflict_files.keys().cloned().collect();
        sorted_cf.sort();
        for rel in &sorted_cf {
            let mut cd = conflict_files.get(rel).cloned().unwrap_or_else(|| json!({}));
            cd["path"] = json!(rel);
            cd["rel_under_dst"] = json!(rel);
            if cd.get("content_with_markers").is_none() {
                let content_str = work_files.get(rel).and_then(|o| o.as_ref()).map(|b| String::from_utf8_lossy(b).into_owned()).unwrap_or_default();
                cd["content_with_markers"] = json!(content_str);
            }
            conflict_details.push(cd);
        }

        let mut extra_dir_props = Vec::new();
        for (drel, delta) in &dir_prop_maps {
            let clean_d = drel.trim_matches('/');
            if clean_d.is_empty() {
                continue;
            }
            let old_p = dir_prop_base_maps.get(drel).cloned().unwrap_or_default();
            let mut new_p = old_p.clone();
            for (k, v) in delta {
                match v {
                    Some(val) => { new_p.insert(k.clone(), val.clone()); }
                    None => { new_p.remove(k); }
                }
            }
            let (pitems, _) = crate::review::diff::props_diff_from_maps(&old_p, &new_p);
            if !pitems.is_empty() {
                extra_dir_props.push(json!({
                    "path": clean_d,
                    "url": format!("{}/{}", dst_full, clean_d),
                    "is_dir": true,
                    "change": "props",
                    "prop_changes": pitems,
                    "comment": "源目录属性合并",
                }));
            }
        }

        // Slim summary without large base64 payloads for extra_meta serialization.
        let mergeinfo_prop_changes = new_mi_str.as_ref().map(|mi| {
            let mut old_p = HashMap::new();
            if !existing_mi.is_empty() {
                old_p.insert("svn:mergeinfo".to_string(), existing_mi.clone());
            }
            let mut new_p = old_p.clone();
            new_p.insert("svn:mergeinfo".to_string(), mi.clone());
            crate::review::diff::props_diff_from_maps(&old_p, &new_p).0
        });

        let summary_res = json!({
            "mode": "zero_wc_merge3",
            "requested_revs": sorted_revs,
            "eligible_revs": eligible_revs,
            "applied_revs": applied_revs,
            "skipped_revs": skipped_revs,
            "errors": errors,
            "conflicts": sorted_cf,
            "has_conflicts": has_conflicts,
            "clean_files_count": clean_files.len(),
            "mergeinfo_would_record": record_mergeinfo,
            "committed": committed,
            "dry_run": dry_run,
            "commit_skipped_reason": commit_skipped_reason,
        });

        Ok(json!({
            "mode": "zero_wc_merge3",
            "src_url": src_full,
            "dst_url": dst_full,
            "requested_revs": sorted_revs,
            "eligible_revs": eligible_revs,
            "applied_revs": applied_revs,
            "skipped_revs": skipped_revs,
            "errors": errors,
            "conflicts": sorted_cf,
            "conflict_details": conflict_details,
            "has_conflicts": has_conflicts,
            "clean_files_count": clean_files.len(),
            "mergeinfo_would_record": record_mergeinfo,
            "new_mergeinfo": new_mi_str,
            "mergeinfo_prop_changes": mergeinfo_prop_changes,
            "extra_dir_props": extra_dir_props,
            "dir_deletes": dir_deletes,
            "merge_summary": summary_res,
            "changed_files": changed_outputs,
            "committed": committed,
            "dry_run": dry_run,
            "commit_info": commit_info,
            "commit_skipped_reason": commit_skipped_reason,
        }))
    }

    pub fn sparse_wc_dir_for(&self, branch_key: &str) -> PathBuf {
        let safe: String = branch_key
            .chars()
            .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
            .collect();
        self.sparse_wc_root.join(safe)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn merge_sparse_wc(
        &self,
        src_url: &str,
        dst_url: &str,
        revs: &[i64],
        commit: bool,
        dry_run: bool,
        log_msg: &str,
        branch_key_hint: Option<&str>,
        keep_wc: bool,
    ) -> Result<Value, String> {
        if revs.is_empty() {
            return Err("merge_sparse_wc requires non-empty revision list".into());
        }
        let src_full = self.normalize_url(src_url);
        let dst_full = self.normalize_url(dst_url);
        let mut sorted_revs = revs.to_vec();
        sorted_revs.sort();
        sorted_revs.dedup();

        let key = branch_key_hint
            .map(|s| s.to_string())
            .unwrap_or_else(|| self.rel_to_repo(&dst_full).1.replace('/', "_"));
        let wc_path = self.sparse_wc_dir_for(&key);

        let wc_db = wc_path.join(".svn").join("wc.db");
        let mut created_wc = false;
        if !wc_db.exists() {
            std::fs::create_dir_all(&wc_path).map_err(|e| e.to_string())?;
            wc_checkout(&self.ctx, &dst_full, &wc_path, 0, -1)?;
            created_wc = true;
        }

        let mut rel_files: HashSet<String> = HashSet::new();
        let mut parent_dirs: HashSet<String> = HashSet::new();
        let mut valid_revs = Vec::new();
        let src_rel = self.rel_to_repo(&src_full).1;

        for &r in &sorted_revs {
            let logs = self.log(&src_full, r, r, 1, true)?;
            let arr = match logs.as_array() {
                Some(a) if !a.is_empty() => a,
                _ => continue,
            };
            let mut touched = false;
            if let Some(paths) = arr[0].get("paths").and_then(|p| p.as_array()) {
                for p in paths {
                    let p_abs = p.get("path").and_then(|v| v.as_str()).unwrap_or("").trim_start_matches('/');
                    if !src_rel.is_empty() && p_abs != src_rel && !p_abs.starts_with(&(src_rel.clone() + "/")) {
                        continue;
                    }
                    let rel_sub = if src_rel.is_empty() {
                        p_abs.to_string()
                    } else if p_abs == src_rel {
                        String::new()
                    } else {
                        p_abs[src_rel.len() + 1..].to_string()
                    };
                    touched = true;
                    let kind = p.get("kind").and_then(|v| v.as_i64()).unwrap_or(0);
                    if kind == 2 {
                        parent_dirs.insert(parent_dir_rel(&rel_sub));
                        continue;
                    }
                    if rel_sub.is_empty() {
                        continue;
                    }
                    rel_files.insert(rel_sub.clone());
                    let mut cur = parent_dir_rel(&rel_sub);
                    loop {
                        parent_dirs.insert(cur.clone());
                        if cur.is_empty() {
                            break;
                        }
                        cur = parent_dir_rel(&cur);
                    }
                }
            }
            if touched {
                valid_revs.push(r);
            }
        }

        let _ = wc_update(&self.ctx, &[wc_path.clone()], 0, false, false, -1);

        let dir_paths: Vec<PathBuf> = parent_dirs
            .iter()
            .filter(|s| !s.is_empty())
            .map(|s| wc_path.join(s.replace('/', "\\")))
            .collect();
        if !dir_paths.is_empty() {
            wc_update(&self.ctx, &dir_paths, 0, true, true, -1)?;
        }

        let file_paths: Vec<PathBuf> = rel_files
            .iter()
            .map(|s| wc_path.join(s.replace('/', "\\")))
            .collect();
        if !file_paths.is_empty() {
            wc_update(&self.ctx, &file_paths, 1, true, true, -1)?;
        }

        let ranges: Vec<(i64, i64)> = valid_revs.iter().map(|r| (*r - 1, *r)).collect();
        // Always perform real merge inside our isolated sparse WC (dry_run=false inside tool-owned WC) so status/conflicts are 100% accurate.
        // Never commit unless caller passed commit && !dry_run.
        let merge_err = wc_merge_ranges(&self.ctx, &src_full, &ranges, &wc_path, 3, false, false).err();

        let status_list = wc_status(&self.ctx, &wc_path, 3)?;
        let mut modified = Vec::new();
        let mut conflicted = Vec::new();
        let mut commit_targets: Vec<PathBuf> = Vec::new();
        for st in &status_list {
            let text_st = st.get("text").and_then(|v| v.as_str()).unwrap_or("");
            let prop_st = st.get("prop").and_then(|v| v.as_str()).unwrap_or("");
            let node_st = st.get("node").and_then(|v| v.as_str()).unwrap_or("");
            let is_conf = st.get("conflicted").and_then(|v| v.as_bool()).unwrap_or(false);
            let pstr = st.get("path").and_then(|v| v.as_str()).unwrap_or("");
            if is_conf || text_st == "conflicted" || node_st == "conflicted" {
                conflicted.push(pstr.to_string());
            }
            if (text_st != "normal" && text_st != "none") || prop_st == "modified" || prop_st == "conflicted" || node_st == "added" || node_st == "deleted" || node_st == "replaced" {
                if st.get("versioned").and_then(|v| v.as_bool()).unwrap_or(true) {
                    modified.push(json!({"path": pstr, "text": text_st, "prop": prop_st, "node": node_st}));
                    commit_targets.push(PathBuf::from(pstr));
                }
            }
        }

        let mut commit_res = Value::Null;
        let mut committed = false;
        if merge_err.is_none() && commit && !dry_run {
            if !conflicted.is_empty() {
                commit_res = json!({"committed": false, "reason": "conflicts present in sparse WC"});
            } else if commit_targets.is_empty() {
                commit_res = json!({"committed": false, "reason": "no WC changes produced"});
            } else {
                commit_res = wc_commit(&self.ctx, &commit_targets, log_msg, 3)?;
                committed = commit_res.get("committed").and_then(|v| v.as_bool()).unwrap_or(false);
            }
        }

        if !keep_wc {
            let _ = std::fs::remove_dir_all(&wc_path);
        }

        Ok(json!({
            "mode": "sparse_wc_native_merge",
            "ok": merge_err.is_none(),
            "error": merge_err,
            "created_wc": created_wc,
            "wc_kept_on_disk": keep_wc,
            "wc_path": wc_path,
            "requested_revs": sorted_revs,
            "merged_revs": valid_revs,
            "dry_run": dry_run,
            "expanded_file_count": rel_files.len(),
            "conflicts": conflicted,
            "modified": modified,
            "committed": committed,
            "commit_result": commit_res,
        }))
    }

    pub fn find_revs_by_issue(&self, src_url: &str, issue_number: &str, scan_limit: i32) -> Result<Value, String> {
        let url = self.normalize_url(src_url);
        let head = self.head_rev(false)?;
        let logs = self.log(&url, head, 1, scan_limit, true)?;
        let mut matching = Vec::new();
        let needle = format!("#{}", issue_number.trim_start_matches('#'));
        if let Some(arr) = logs.as_array() {
            for entry in arr {
                let msg = entry.get("message").and_then(|m| m.as_str()).unwrap_or("");
                if msg.contains(&needle) || msg.contains(issue_number) {
                    matching.push(json!({
                        "rev": entry.get("rev"),
                        "author": entry.get("author"),
                        "date": entry.get("date"),
                        "message": msg,
                        "paths_count": entry.get("paths").and_then(|p| p.as_array()).map(|a| a.len()).unwrap_or(0),
                    }));
                }
            }
        }
        Ok(json!({
            "src_url": url,
            "issue": issue_number,
            "scanned_limit": scan_limit,
            "found_count": matching.len(),
            "revisions": matching,
        }))
    }

    pub fn local_wc_info_json(&self) -> Value {
        let wcs = self.wc_index.list_wcs();
        let arr: Vec<Value> = wcs
            .iter()
            .map(|w| json!({"wc_url": w.wc_url, "wc_root": w.wc_root, "base_rev": w.base_rev}))
            .collect();
        Value::Array(arr)
    }
}
