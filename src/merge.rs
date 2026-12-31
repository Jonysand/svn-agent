use crate::engine::SvnEngine;
use crate::ffi::{
    merge3, mergeinfo_add_revs, mergeinfo_filter_eligible, wc_checkout, wc_commit,
    wc_merge_ranges, wc_status, wc_update, CommitOp,
};
use serde_json::{json, Value};
use sha1::Digest;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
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


#[derive(Clone)]
struct FileSnap {
    exists: bool,
    is_dir: bool,
    is_binary_hint: bool,
    size: i64,
    created_rev: i64,
    stat_created_rev: i64,
    bytes: Option<Vec<u8>>,
}

impl FileSnap {
    fn absent(url: &str) -> Self {
        Self { exists: false, is_dir: false, is_binary_hint: SvnEngine::is_binary_hint(url, 0, ""), size: 0, created_rev: -1, stat_created_rev: -1, bytes: None }
    }
    fn from_fp(url: &str, fp: &Value) -> Self {
        let exists = fp.get("exists").and_then(|v| v.as_bool()).unwrap_or(false);
        let is_dir = fp.get("is_dir").and_then(|v| v.as_bool()).unwrap_or(false);
        let size = fp.get("size").and_then(|v| v.as_i64()).unwrap_or(0);
        let created_rev = fp.get("created_rev").and_then(|v| v.as_i64()).unwrap_or(-1);
        let stat_created_rev = fp.get("stat_created_rev").and_then(|v| v.as_i64()).filter(|r| *r >= 0).unwrap_or(created_rev);
        let mime = fp.get("mime_type").and_then(|v| v.as_str()).unwrap_or("");
        let is_binary_hint = exists && !is_dir && SvnEngine::is_binary_hint(url, size, mime);
        Self { exists, is_dir, is_binary_hint, size, created_rev, stat_created_rev, bytes: None }
    }
}

fn prop_map_of(v: Result<Value, String>) -> HashMap<String, String> {
    v.ok()
        .and_then(|v| v.as_object().map(|o| o.iter().filter_map(|(k, val)| val.as_str().map(|s| (k.clone(), s.to_string()))).collect()))
        .unwrap_or_default()
}

fn parallel_map_jobs<F>(jobs: &[(String, i64)], workers: usize, key_fn: F, eng: &SvnEngine) -> HashMap<String, Value>
where
    F: Fn(&(String, i64)) -> String + Sync + Send,
{
    let mut out: HashMap<String, Value> = HashMap::new();
    for chunk in jobs.chunks(workers.max(1) * 2) {
        let results: Vec<(String, Value)> = std::thread::scope(|scope| {
            let key_fn_ref = &key_fn;
            let handles: Vec<_> = chunk.iter().map(|pair| {
                scope.spawn(move || (key_fn_ref(pair), eng.file_fingerprint(&pair.0, pair.1).unwrap_or_else(|_| json!({"exists": false}))))
            }).collect();
            handles.into_iter().filter_map(|h| h.join().ok()).collect()
        });
        for (k, v) in results { out.insert(k, v); }
    }
    out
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

    fn is_binary_hint(url: &str, size: i64, mime: &str) -> bool {
        if size > 2 * 1024 * 1024 {
            return true;
        }
        if mime.starts_with("application/octet-stream") || mime.starts_with("application/zip") || mime.starts_with("image/") {
            return true;
        }
        let lower = url.to_lowercase();
        let ext = lower.rsplit('.').next().unwrap_or("");
        matches!(
            ext,
            "exe" | "dll" | "pdb" | "lib" | "so" | "dylib" | "png" | "jpg" | "jpeg" | "dds" | "tga" | "pak" | "zip" | "7z"
            | "rar" | "gz" | "xz" | "woff" | "woff2" | "ttf" | "otf" | "bin" | "dat" | "bytes" | "fbx" | "anim"
            | "psd" | "ogg" | "wav" | "mp3" | "mp4" | "csb" | "fcsb" | "ab"
        )
    }

    fn read_text_cached(&self, url: &str, rev: i64, expected_size: i64, last_changed_rev: i64) -> Option<(Vec<u8>, i64)> {
        if last_changed_rev >= 0 {
            if let Some((_crev, _k, _sz, bkey)) = self.cache.lookup_path_blob(url, last_changed_rev) {
                if let Some(bytes) = self.cache.get_blob(&bkey) {
                    if expected_size < 0 || bytes.len() as i64 == expected_size {
                        return Some((bytes, last_changed_rev));
                    }
                }
            }
        }
        if rev >= 0 {
            if let Some((_crev, _k, _sz, bkey)) = self.cache.lookup_path_blob(url, rev) {
                if let Some(bytes) = self.cache.get_blob(&bkey) {
                    if expected_size < 0 || bytes.len() as i64 == expected_size {
                        return Some((bytes, rev));
                    }
                }
            }
        }
        let u = url.to_string();
        let (bytes, meta) = self.with_session_at(&u, |s| s.get_file(&u, rev)).ok()?;
        let crev = meta.get("committed_rev").and_then(|v| v.as_i64()).filter(|r| *r >= 0).unwrap_or(last_changed_rev);
        let bkey = self.cache.put_blob(&bytes);
        let fetched = meta.get("fetched_rev").and_then(|v| v.as_i64()).unwrap_or(rev);
        self.cache.record_path_blob(&u, fetched, fetched, crev, 2, bytes.len() as i64, &bkey);
        self.cache.record_path_blob(&u, crev, fetched, crev, 2, bytes.len() as i64, &bkey);
        if rev >= 0 {
            self.cache.record_path_blob(&u, rev, fetched, crev, 2, bytes.len() as i64, &bkey);
        }
        Some((bytes, crev))
    }

    /// Pure zero-WC remote cherry-pick merge.
    /// 1. Parallel log fetch -> deduplicated (file_url, rev) source set & target HEAD fingerprints.
    /// 2. Metadata-only fingerprints (~100ms, ZERO body download for binaries).
    /// 3. Download only text files missing from CAS; binary bytes are never buffered into HTML.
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
        let t_start = std::time::Instant::now();
        if revs.is_empty() {
            return Err("merge requires non-empty explicit revisions".into());
        }
        let src_full = self.normalize_url(src_url);
        let dst_full = self.normalize_url(dst_url);
        let mut sorted_revs: Vec<i64> = revs.to_vec();
        sorted_revs.sort();
        sorted_revs.dedup();

        let src_rel = self.rel_to_repo(&src_full).1;
        let ex_res: Vec<regex::Regex> = exclude_regexes.iter().filter_map(|pat| regex::Regex::new(pat).ok()).collect();
        let passes_filter = |rel: &str| -> bool {
            if rel.is_empty() { return true; }
            if !include_prefixes.is_empty() {
                let matched = include_prefixes.iter().any(|pfx| {
                    let p = pfx.trim_matches('/');
                    rel == p || rel.starts_with(&(p.to_string() + "/"))
                });
                if !matched { return false; }
            }
            for re in &ex_res { if re.is_match(rel) { return false; } }
            true
        };

        let existing_mi = self.get_existing_mergeinfo_str(&dst_full);
        let eligible_revs = mergeinfo_filter_eligible(&existing_mi, &src_rel, &sorted_revs).unwrap_or_else(|_| sorted_revs.clone());
        let want_source = matches!(resolve_policy, "source" | "theirs");
        let want_target = matches!(resolve_policy, "target" | "mine");

        let mut rev_logs: Vec<(i64, Result<Option<Value>, String>)> = Vec::new();
        for chunk in eligible_revs.chunks(12) {
            let mut out_chunk: Vec<(i64, Result<Option<Value>, String>)> = std::thread::scope(|scope| {
                let handles: Vec<_> = chunk.iter().map(|&r| {
                    let u = src_full.clone();
                    scope.spawn(move || {
                        let res: Result<Option<Value>, String> = self.log(&u, r, r, 1, true).map(|v| v.as_array().and_then(|a| a.first()).cloned());
                        (r, res)
                    })
                }).collect();
                handles.into_iter().map(|h| h.join().unwrap()).collect()
            });
            rev_logs.append(&mut out_chunk);
        }
        rev_logs.sort_by_key(|x| x.0);

        let mut skipped_revs = Vec::new();
        let mut errors = Vec::new();
        let mut file_rev_actions: BTreeMap<String, Vec<(i64, String)>> = BTreeMap::new();
        let mut dir_prop_revs: BTreeMap<String, Vec<i64>> = BTreeMap::new();
        let mut dir_delete_rels: BTreeSet<String> = BTreeSet::new();
        let mut relevant_revs: Vec<i64> = Vec::new();

        for (r, lres) in rev_logs {
            let entry = match lres {
                Ok(Some(e)) => e,
                Ok(None) => { skipped_revs.push(json!({"rev": r, "reason": "revision not found on src_url"})); continue; }
                Err(e) => { errors.push(json!({"rev": r, "error": e})); continue; }
            };
            let mut inside_count = 0usize;
            let mut pass_count = 0usize;
            if let Some(paths) = entry.get("paths").and_then(|p| p.as_array()) {
                for p in paths {
                    let p_abs = p.get("path").and_then(|v| v.as_str()).unwrap_or("").trim_start_matches('/');
                    let inside = if src_rel.is_empty() || p_abs == src_rel { true } else { p_abs.starts_with(&(src_rel.clone() + "/")) };
                    if !inside { continue; }
                    inside_count += 1;
                    let rel_sub = if src_rel.is_empty() { p_abs.to_string() } else if p_abs == src_rel { String::new() } else { p_abs[src_rel.len() + 1..].to_string() };
                    if rel_sub.is_empty() || !passes_filter(&rel_sub) { continue; }
                    pass_count += 1;
                    let action = p.get("action").and_then(|v| v.as_str()).unwrap_or("M").to_string();
                    let kind = p.get("kind").and_then(|v| v.as_i64()).unwrap_or(0);
                    if kind == 2 {
                        if action == "D" || action == "R" {
                            dir_delete_rels.insert(rel_sub);
                        } else if action == "M" {
                            dir_prop_revs.entry(rel_sub).or_default().push(r);
                        }
                    } else {
                        file_rev_actions.entry(rel_sub).or_default().push((r, action));
                    }
                }
            }
            if inside_count == 0 {
                skipped_revs.push(json!({"rev": r, "reason": "revision has no changes inside src_url"}));
            } else if pass_count > 0 {
                relevant_revs.push(r);
            } else {
                skipped_revs.push(json!({"rev": r, "reason": "all changes filtered out"}));
            }
        }
        // Include dir-only touched revisions if they weren't already marked relevant
        for &r in &eligible_revs {
            if skipped_revs.iter().any(|s| s.get("rev").and_then(|x| x.as_i64()) == Some(r) && s.get("reason").and_then(|x| x.as_str()) == Some("all changes filtered out")) {
                let any_dir = dir_prop_revs.values().any(|v| v.contains(&r));
                if any_dir {
                    relevant_revs.push(r);
                    skipped_revs.retain(|s| s.get("rev").and_then(|x| x.as_i64()) != Some(r));
                }
            }
        }
        relevant_revs.sort();

        let mut src_version_set: BTreeSet<(String, i64)> = BTreeSet::new();
        let mut dst_urls: Vec<String> = Vec::new();
        for (rel, ra_list) in &file_rev_actions {
            dst_urls.push(format!("{}/{}", dst_full, rel));
            for &(r, ref action) in ra_list {
                if action != "D" {
                    src_version_set.insert((format!("{}/{}", src_full, rel), r));
                }
                if action != "A" {
                    src_version_set.insert((format!("{}/{}", src_full, rel), r - 1));
                }
            }
        }
        let src_jobs: Vec<(String, i64)> = src_version_set.into_iter().collect();
        let t_fp0 = std::time::Instant::now();
        let src_fps: HashMap<String, Value> = parallel_map_jobs(&src_jobs, 16, |(u, rev)| format!("{}@{}", u, rev), self);
        let mut dst_head_jobs: Vec<(String, i64)> = dst_urls.iter().map(|u| (u.clone(), -1)).collect();
        for d in &dir_delete_rels {
            dst_head_jobs.push((format!("{}/{}", dst_full, d), -1));
        }
        let dst_fps_map: HashMap<String, Value> = parallel_map_jobs(&dst_head_jobs, 16, |(u, _)| u.clone(), self);
        let fp_ms = t_fp0.elapsed().as_secs_f64() * 1000.0;

        let t_dl0 = std::time::Instant::now();
        let mut needed_text_jobs: Vec<(String, i64, i64)> = Vec::new();
        let mut src_meta_cache: HashMap<String, FileSnap> = HashMap::new();
        for (u, rev) in &src_jobs {
            let key = format!("{}@{}", u, rev);
            let fp = src_fps.get(&key).cloned().unwrap_or(json!({"exists": false}));
            let snap = FileSnap::from_fp(u, &fp);
            if snap.exists && !snap.is_binary_hint {
                needed_text_jobs.push((u.clone(), *rev, snap.stat_created_rev));
            }
            src_meta_cache.insert(key, snap);
        }

        let mut needed_dst_urls: Vec<String> = Vec::new();
        let mut dst_meta_cache: HashMap<String, FileSnap> = HashMap::new();
        for u in &dst_urls {
            let fp = dst_fps_map.get(u).cloned().unwrap_or(json!({"exists": false}));
            let snap = FileSnap::from_fp(u, &fp);
            if snap.exists && !snap.is_binary_hint {
                needed_dst_urls.push(u.clone());
            }
            dst_meta_cache.insert(u.clone(), snap);
        }

        let mut text_files_read = 0usize;
        for chunk in needed_text_jobs.chunks(32) {
            let results: Vec<(String, i64, Option<Vec<u8>>)> = std::thread::scope(|scope| {
                let handles: Vec<_> = chunk.iter().map(|(u, rev, last_c)| {
                    let uu = u.clone();
                    scope.spawn(move || {
                        let got = self.read_text_cached(&uu, *rev, -1, *last_c).map(|x| x.0);
                        (uu.clone(), *rev, got)
                    })
                }).collect();
                handles.into_iter().filter_map(|h| h.join().ok()).collect()
            });
            for (u, rev, got) in results {
                if let Some(b) = got {
                    if let Some(e) = src_meta_cache.get_mut(&format!("{}@{}", u, rev)) {
                        e.bytes = Some(b);
                        text_files_read += 1;
                    }
                }
            }
        }
        for chunk in needed_dst_urls.chunks(32) {
            let results: Vec<(String, Option<Vec<u8>>)> = std::thread::scope(|scope| {
                let last_c_refs: Vec<(String, i64)> = chunk.iter().map(|u| (u.clone(), dst_meta_cache.get(u).map(|s| s.stat_created_rev).unwrap_or(-1))).collect();
                let handles: Vec<_> = last_c_refs.into_iter().map(|(uu, last_c)| {
                    scope.spawn(move || {
                        let got = self.read_text_cached(&uu, -1, -1, last_c).map(|x| x.0);
                        (uu.clone(), got)
                    })
                }).collect();
                handles.into_iter().filter_map(|h| h.join().ok()).collect()
            });
            for (u, got) in results {
                if let Some(b) = got {
                    if let Some(e) = dst_meta_cache.get_mut(&u) {
                        e.bytes = Some(b);
                        text_files_read += 1;
                    }
                }
            }
        }
        let dl_ms = t_dl0.elapsed().as_secs_f64() * 1000.0;

        // Phase 4: pure in-memory sequential 3-way merge
        let mut work_text: HashMap<String, Option<Vec<u8>>> = HashMap::new();
        let mut work_bin_choice: HashMap<String, (String, i64, i64)> = HashMap::new();
        let mut bin_keep_target_only: HashSet<String> = HashSet::new();
        let mut base_revs: HashMap<String, i64> = HashMap::new();
        let mut clean_files: HashSet<String> = HashSet::new();
        let mut conflict_files: HashMap<String, Value> = HashMap::new();
        let mut touch_meta: HashMap<String, Value> = HashMap::new();

        for (rel, ra_list) in &file_rev_actions {
            let d_url = format!("{}/{}", dst_full, rel);
            let dst_snap = dst_meta_cache.get(&d_url).cloned().unwrap_or_else(|| FileSnap::absent(&d_url));
            base_revs.insert(rel.clone(), if dst_snap.exists { dst_snap.created_rev } else { -1 });
            let mut dst_state_bytes: Option<Vec<u8>> = dst_snap.bytes.clone();
            let mut dst_bin_exists = dst_snap.exists;
            let mut dst_bin_fp = (dst_snap.size, dst_snap.stat_created_rev);

            for &(r, ref action) in ra_list {
                let src_url = format!("{}/{}", src_full, rel);
                let prev_snap = src_meta_cache.get(&format!("{}@{}", src_url, r - 1)).cloned().unwrap_or_else(|| FileSnap::absent(&src_url));
                let cur_snap = src_meta_cache.get(&format!("{}@{}", src_url, r)).cloned().unwrap_or_else(|| FileSnap::absent(&src_url));
                touch_meta.insert(rel.clone(), json!({
                    "last_rev": r, "action": action, "src_base_rev": r - 1,
                    "src_prev_size": if prev_snap.exists { json!(prev_snap.size) } else { Value::Null },
                    "src_cur_size": if cur_snap.exists { json!(cur_snap.size) } else { Value::Null },
                }));

                if action == "D" {
                    dst_state_bytes = None;
                    dst_bin_exists = false;
                    work_text.insert(rel.clone(), None);
                    work_bin_choice.remove(rel);
                    bin_keep_target_only.remove(rel);
                    clean_files.insert(rel.clone());
                    conflict_files.remove(rel);
                    continue;
                }

                let binary_involved = cur_snap.is_binary_hint || prev_snap.is_binary_hint || (dst_bin_exists && dst_snap.is_binary_hint);
                if binary_involved {
                    if cur_snap.exists == prev_snap.exists && (!cur_snap.exists || (cur_snap.size == prev_snap.size && cur_snap.stat_created_rev == prev_snap.stat_created_rev)) {
                        continue;
                    }
                    let src_fp = (cur_snap.size, cur_snap.stat_created_rev);
                    let base_fp = (prev_snap.size, prev_snap.stat_created_rev);
                    let conflict: Option<&str> = if !dst_bin_exists {
                        if action == "M" { Some("binary_target_missing") } else { None }
                    } else if dst_bin_fp == src_fp || dst_bin_fp == base_fp {
                        None
                    } else if action == "A" {
                        Some("binary_add_add_conflict")
                    } else {
                        Some("binary_both_modified")
                    };

                    if let Some(bk) = conflict {
                        if want_source {
                            dst_bin_exists = true;
                            dst_bin_fp = src_fp;
                            work_bin_choice.insert(rel.clone(), (src_url.clone(), r, cur_snap.size));
                            bin_keep_target_only.remove(rel);
                            clean_files.insert(rel.clone());
                            conflict_files.remove(rel);
                        } else if want_target {
                            bin_keep_target_only.insert(rel.clone());
                            work_bin_choice.remove(rel);
                            conflict_files.remove(rel);
                        } else {
                            work_bin_choice.remove(rel);
                            bin_keep_target_only.insert(rel.clone());
                            clean_files.remove(rel);
                            conflict_files.insert(rel.clone(), json!({
                                "kind": bk,
                                "is_binary": true,
                                "source_url": src_url,
                                "source_rev": r,
                                "source_size": cur_snap.size,
                                "src_base_size": prev_snap.size,
                                "last_rev": r,
                                "base_rev": base_revs.get(rel).copied().unwrap_or(-1),
                                "note": format!("二进制文件冲突（{}）：目标分支二进制与源基版本不同，不会自动覆盖二进制。源 r{} 二进制大小 {} 字节（源基版本 {} 字节），已在 HTML 中以「待选择」标记展示，确认采用时可直接勾选一并提交。", bk, r, cur_snap.size, prev_snap.size),
                            }));
                        }
                    } else {
                        dst_bin_exists = true;
                        dst_bin_fp = src_fp;
                        work_bin_choice.insert(rel.clone(), (src_url.clone(), r, cur_snap.size));
                        bin_keep_target_only.remove(rel);
                        clean_files.insert(rel.clone());
                        conflict_files.remove(rel);
                    }
                    continue;
                }

                let source = cur_snap.bytes.clone().unwrap_or_default();
                let ancestor = prev_snap.bytes.clone().unwrap_or_default();
                let local_opt = dst_state_bytes.clone();

                if action != "A" && !ancestor.is_empty() && source == ancestor {
                    continue;
                }

                match local_opt {
                    None => {
                        if action == "M" && !ancestor.is_empty() && source != ancestor {
                            if want_source {
                                dst_state_bytes = Some(source.clone());
                                work_text.insert(rel.clone(), Some(source));
                                clean_files.insert(rel.clone());
                            } else if want_target {
                                dst_state_bytes = None;
                                work_text.insert(rel.clone(), None);
                            } else {
                                dst_state_bytes = None;
                                work_text.insert(rel.clone(), None);
                                clean_files.remove(rel);
                                conflict_files.insert(rel.clone(), json!({
                                    "kind": "target_missing_modified_on_source",
                                    "is_binary": false,
                                    "missing_target": true,
                                    "source_text": String::from_utf8_lossy(&source).into_owned(),
                                    "last_rev": r,
                                    "content_with_markers": String::from_utf8_lossy(&source).into_owned(),
                                    "base_rev": -1,
                                    "note": format!("源 r{} 修改了目标分支不存在的文件（缺失目标/树冲突）。已附上源内容供审阅对比；默认不自动新建到目标分支，确认需要时可直接勾选一并提交。", r),
                                }));
                            }
                        } else {
                            let merged = merge3(&ancestor, &[], &source, false).map(|x| x.0).unwrap_or(source);
                            dst_state_bytes = Some(merged.clone());
                            work_text.insert(rel.clone(), Some(merged));
                            clean_files.insert(rel.clone());
                            conflict_files.remove(rel);
                        }
                    }
                    Some(local_bytes) => {
                        if local_bytes == ancestor || local_bytes == source {
                            clean_files.insert(rel.clone());
                            conflict_files.remove(rel);
                            if local_bytes == ancestor {
                                dst_state_bytes = Some(source.clone());
                                work_text.insert(rel.clone(), Some(source));
                            }
                            continue;
                        }
                        let (merged, has_c) = merge3(&ancestor, &local_bytes, &source, false)?;
                        if has_c {
                            if want_source {
                                dst_state_bytes = Some(source.clone());
                                work_text.insert(rel.clone(), Some(source));
                                conflict_files.remove(rel);
                            } else if want_target {
                                dst_state_bytes = Some(local_bytes.clone());
                                work_text.insert(rel.clone(), Some(local_bytes));
                                conflict_files.remove(rel);
                            } else {
                                let content_str = String::from_utf8_lossy(&merged).into_owned();
                                conflict_files.insert(rel.clone(), json!({
                                    "kind": "text_conflict_markers",
                                    "is_binary": false,
                                    "content_with_markers": content_str,
                                    "source_text": String::from_utf8_lossy(&source).into_owned(),
                                    "last_rev": r,
                                    "note": "合并产生文本冲突，已附标准冲突标记（<<<<<<< TARGET / >>>>>>> SOURCE），请编辑解决后再提交。",
                                }));
                                dst_state_bytes = Some(merged.clone());
                                work_text.insert(rel.clone(), Some(merged));
                                clean_files.remove(rel);
                            }
                        } else {
                            dst_state_bytes = Some(merged.clone());
                            clean_files.insert(rel.clone());
                            conflict_files.remove(rel);
                            work_text.insert(rel.clone(), Some(merged));
                        }
                    }
                }
            }
        }

        for (rel, resolved_content) in resolved_overrides {
            work_text.insert(rel.clone(), Some(resolved_content.as_bytes().to_vec()));
            conflict_files.remove(rel);
            clean_files.insert(rel.clone());
            work_bin_choice.remove(rel);
            bin_keep_target_only.remove(rel);
        }

        // Directory properties merged in parallel (3 proplists per dir concurrently)
        let mut dir_prop_maps: HashMap<String, HashMap<String, Option<String>>> = HashMap::new();
        let mut dir_prop_base_maps: HashMap<String, HashMap<String, String>> = HashMap::new();
        for (drel, r_list) in &dir_prop_revs {
            if !passes_filter(drel) { continue; }
            let mut rev_seq = r_list.clone();
            rev_seq.sort();
            rev_seq.dedup();
            let d_url = format!("{}/{}", dst_full, drel);
            let base_old = prop_map_of(self.proplist(&format!("{}/{}", src_full, drel), rev_seq[0] - 1));
            let dst_p = prop_map_of(self.proplist(&d_url, -1));
            dir_prop_base_maps.insert(drel.clone(), dst_p.clone());
            let mut cur_p = dst_p;
            for &r in &rev_seq {
                let prev_p = prop_map_of(self.proplist(&format!("{}/{}", src_full, drel), r - 1));
                let next_p = prop_map_of(self.proplist(&format!("{}/{}", src_full, drel), r));
                let mut keys: Vec<&String> = prev_p.keys().chain(next_p.keys()).collect();
                keys.sort(); keys.dedup();
                for k in keys {
                    if k == "svn:mergeinfo" { continue; }
                    if prev_p.get(k) != next_p.get(k) {
                        match next_p.get(k) {
                            Some(v) => { cur_p.insert(k.clone(), v.clone()); }
                            None => { cur_p.remove(k); }
                        }
                    }
                }
            }
            let mut delta: HashMap<String, Option<String>> = HashMap::new();
            let old_base = dir_prop_base_maps.get(drel).cloned().unwrap_or_default();
            let mut all_k: Vec<&String> = old_base.keys().chain(cur_p.keys()).collect();
            all_k.sort(); all_k.dedup();
            for k in all_k {
                if k == "svn:mergeinfo" { continue; }
                if old_base.get(k) != cur_p.get(k) {
                    delta.insert(k.clone(), cur_p.get(k).cloned());
                }
            }
            let _ = base_old;
            if !delta.is_empty() {
                dir_prop_maps.insert(drel.clone(), delta);
            }
        }
        let mut dir_deletes: Vec<String> = dir_delete_rels
            .into_iter()
            .filter(|d| dst_fps_map.get(&format!("{}/{}", dst_full, d)).and_then(|v| v.get("exists")).and_then(|x| x.as_bool()).unwrap_or(false))
            .collect();
        dir_deletes.sort();

        let mut changed_outputs = Vec::new();
        let mut ops: Vec<CommitOp> = Vec::new();
        let mut sorted_work_rels: Vec<String> = work_text.keys().cloned().chain(work_bin_choice.keys().cloned()).collect();
        sorted_work_rels.sort();
        sorted_work_rels.dedup();

        for rel in &sorted_work_rels {
            if conflict_files.contains_key(rel) { continue; }
            if bin_keep_target_only.contains(rel) && !work_bin_choice.contains_key(rel) && !resolved_overrides.contains_key(rel) {
                continue;
            }
            let d_url = format!("{}/{}", dst_full, rel);
            let meta_info = touch_meta.get(rel).cloned().unwrap_or(json!({}));
            if let Some(bin_src) = work_bin_choice.get(rel).cloned() {
                let (src_u, src_r, src_sz) = bin_src;
                let dst_snap = dst_meta_cache.get(&d_url);
                let dst_exists = dst_snap.map(|s| s.exists).unwrap_or(false);
                let old_size = dst_snap.map(|s| s.size).unwrap_or(0);
                changed_outputs.push(json!({
                    "path": rel, "url": d_url, "change": if dst_exists { "modified" } else { "added" }, "binary": true,
                    "base_rev": base_revs.get(rel).copied().unwrap_or(-1),
                    "new_size": src_sz, "old_size": old_size,
                    "source_url": src_u, "source_rev": src_r,
                    "meta": meta_info,
                }));
                if commit && !dry_run {
                    let (b, _rev, _m, _s) = self.cat(&src_u, src_r)?;
                    let mut bin_put = CommitOp::put(&d_url, b, base_revs.get(rel).copied().unwrap_or(-1));
                    bin_put.skip_eol_normalize = true;
                    ops.push(bin_put);
                }
                continue;
            }
            if let Some(w) = work_text.get(rel) {
                let dst_snap = dst_meta_cache.get(&d_url);
                let remote_cur = dst_snap.and_then(|s| s.bytes.clone());
                let exists_remote = dst_snap.map(|s| s.exists).unwrap_or(false) || remote_cur.is_some();
                let crev = base_revs.get(rel).copied().unwrap_or(-1);
                match w {
                    Some(new_bytes) => {
                        let changed = match &remote_cur { Some(old) => old != new_bytes, None => true };
                        if changed {
                            let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, new_bytes);
                            changed_outputs.push(json!({
                                "path": rel, "url": d_url, "change": if !exists_remote { "added" } else { "modified" }, "binary": false,
                                "base_rev": if exists_remote { crev } else { -1 },
                                "new_size": new_bytes.len(),
                                "old_size": remote_cur.as_ref().map(|b| b.len()).unwrap_or(0),
                                "new_content_base64": b64,
                                "meta": meta_info,
                            }));
                            ops.push(CommitOp::put(&d_url, new_bytes.clone(), if exists_remote { crev } else { -1 }));
                        }
                    }
                    None => {
                        if exists_remote {
                            changed_outputs.push(json!({"path": rel, "url": d_url, "change": "deleted", "base_rev": crev, "meta": meta_info}));
                            ops.push(CommitOp::rm(&d_url, crev));
                        }
                    }
                }
            }
        }

        for dd in &dir_deletes {
            ops.push(CommitOp::rm(&format!("{}/{}", dst_full, dd), -1));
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
        let applied_revs: Vec<i64> = relevant_revs;
        if record_mergeinfo && !applied_revs.is_empty() {
            if let Ok(merged) = mergeinfo_add_revs(&existing_mi, &src_rel, &applied_revs) {
                if merged.trim() != existing_mi.trim() { new_mi_str = Some(merged); }
            }
        }

        let has_conflicts = !conflict_files.is_empty();
        let mut committed = false;
        let mut commit_info = Value::Null;
        let mut commit_skipped_reason: Option<String> = None;

        if commit && !dry_run {
            if has_conflicts && resolve_policy == "postpone" {
                commit_skipped_reason = Some(format!("commit aborted because {} conflicted file(s) are unresolved (postpone policy). Pass resolved_overrides or choose resolve_policy.", conflict_files.len()));
            } else if ops.is_empty() && new_mi_str.is_none() {
                commit_skipped_reason = Some("no changes to commit (already merged or identical)".into());
            } else {
                let mut final_ops = ops.clone();
                if let Some(mi_s) = &new_mi_str {
                    final_ops.push(CommitOp::prop_set(&dst_full, "svn:mergeinfo", mi_s, true));
                }
                let target_urls: Vec<String> = final_ops.iter().map(|o| {
                    if o.path.contains("://") { crate::commit_plan::trim_url(&o.path) }
                    else { crate::commit_plan::trim_url(&format!("{}/{}", dst_full.trim_end_matches('/'), o.path.trim_start_matches('/'))) }
                }).collect();
                match self.commit_native_ops_with_authz_plan(&dst_full, &final_ops, &target_urls, log_msg, false) {
                    Ok(res) => {
                        committed = res.get("committed").and_then(|b| b.as_bool()).unwrap_or(false);
                        commit_info = res;
                    }
                    Err(e) if e.starts_with("__PARTIAL_COMMIT__") => {
                        return Err(format!("zero-WC merge 部分子组已提交（需人工核对剩余文件，勿全量重提）：\n{}", e));
                    }
                    Err(e) => return Err(format!("zero-WC merge commit failed (transaction aborted, remote unchanged): {}", e)),
                }
            }
        }

        let mut sorted_cf: Vec<String> = conflict_files.keys().cloned().collect();
        sorted_cf.sort();
        let mut conflict_details = Vec::new();
        for rel in &sorted_cf {
            let mut cd = conflict_files.get(rel).cloned().unwrap_or_else(|| json!({}));
            cd["path"] = json!(rel);
            cd["rel_under_dst"] = json!(rel);
            conflict_details.push(cd);
        }

        let mut extra_dir_props = Vec::new();
        for (drel, delta) in &dir_prop_maps {
            let clean_d = drel.trim_matches('/');
            if clean_d.is_empty() { continue; }
            let old_p = dir_prop_base_maps.get(drel).cloned().unwrap_or_default();
            let mut new_p = old_p.clone();
            for (k, v) in delta {
                match v { Some(val) => { new_p.insert(k.clone(), val.clone()); } None => { new_p.remove(k); } }
            }
            let (pitems, _) = crate::review::diff::props_diff_from_maps(&old_p, &new_p);
            if !pitems.is_empty() {
                extra_dir_props.push(json!({
                    "path": clean_d, "url": format!("{}/{}", dst_full, clean_d), "is_dir": true, "change": "props",
                    "prop_changes": pitems, "comment": "源目录属性合并",
                }));
            }
        }

        let mergeinfo_prop_changes = new_mi_str.as_ref().map(|mi| {
            let mut old_p = HashMap::new();
            if !existing_mi.is_empty() { old_p.insert("svn:mergeinfo".to_string(), existing_mi.clone()); }
            let mut new_p = old_p.clone();
            new_p.insert("svn:mergeinfo".to_string(), mi.clone());
            crate::review::diff::props_diff_from_maps(&old_p, &new_p).0
        });

        let summary_res = json!({
            "mode": "zero_wc_merge3",
            "requested_revs": sorted_revs, "eligible_revs": eligible_revs, "applied_revs": applied_revs,
            "skipped_revs": skipped_revs, "errors": errors, "conflicts": sorted_cf,
            "has_conflicts": has_conflicts, "clean_files_count": clean_files.len(),
            "mergeinfo_would_record": record_mergeinfo, "committed": committed, "dry_run": dry_run,
            "commit_skipped_reason": commit_skipped_reason,
            "timing_ms": {
                "fingerprints": fp_ms.round() as u64,
                "text_fetch_cas": dl_ms.round() as u64,
                "text_reads": text_files_read,
                "total": t_start.elapsed().as_secs_f64() * 1000.0,
            }
        });

        Ok(json!({
            "mode": "zero_wc_merge3",
            "src_url": src_full, "dst_url": dst_full,
            "requested_revs": sorted_revs, "eligible_revs": eligible_revs, "applied_revs": applied_revs,
            "skipped_revs": skipped_revs, "errors": errors, "conflicts": sorted_cf,
            "conflict_details": conflict_details, "has_conflicts": has_conflicts, "clean_files_count": clean_files.len(),
            "mergeinfo_would_record": record_mergeinfo,
            "new_mergeinfo": new_mi_str,
            "mergeinfo_prop_changes": mergeinfo_prop_changes,
            "extra_dir_props": extra_dir_props,
            "dir_deletes": dir_deletes,
            "merge_summary": summary_res,
            "changed_files": changed_outputs,
            "committed": committed, "dry_run": dry_run,
            "commit_info": commit_info, "commit_skipped_reason": commit_skipped_reason,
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
            .map(|s| wc_path.join(s))
            .collect();
        if !dir_paths.is_empty() {
            wc_update(&self.ctx, &dir_paths, 0, true, true, -1)?;
        }

        let file_paths: Vec<PathBuf> = rel_files
            .iter()
            .map(|s| wc_path.join(s))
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
                let anchor = Some(dst_url.to_string());
                commit_res = crate::ffi::wc_commit_with_verify(Some(self), &self.ctx, &commit_targets, log_msg, 3, anchor.as_deref())?;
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
        self.find_revs_by_issue_range(src_url, issue_number, scan_limit, -1, -1)
    }

    /// Fast parallel bucketed log-message search with immutable SQLite bucket cache.
    /// `scan_limit` controls maximum number of REVISION NUMBERS scanned from HEAD backwards
    /// (NOT server-side readable-log entry count, which previously caused the server to scan
    /// millions of unauthorized revisions when `end_rev=1` and `limit=20000`).
    pub fn find_revs_by_issue_range(
        &self,
        src_url: &str,
        issue_number: &str,
        scan_limit: i32,
        start_rev: i64,
        end_rev: i64,
    ) -> Result<Value, String> {
        let t0 = std::time::Instant::now();
        let url = self.normalize_url(src_url);
        let head = if start_rev >= 0 { start_rev } else { self.head_rev_for(&url, true)? };
        let span = if scan_limit > 0 { scan_limit as i64 } else { 12000 };
        let low = if end_rev >= 0 { end_rev.max(1) } else { (head - span + 1).max(1) };

        const BUCKET: i64 = 1500;
        let mut buckets: Vec<(i64, i64)> = Vec::new();
        let mut hi = head;
        while hi >= low {
            let lo = (hi - BUCKET + 1).max(low);
            buckets.push((hi, lo));
            hi = lo - 1;
        }

        let mut all_entries: Vec<(i64, Value)> = Vec::new();
        let mut cache_hits = 0usize;
        let mut net_fetched_buckets = 0usize;

        // Process buckets in waves of 12 parallel RA slots (inside one process we have POOL_SIZE_PER_ROOT=16).
        for wave in buckets.chunks(12) {
            let mut missing: Vec<(i64, i64)> = Vec::new();
            for &(b_hi, b_lo) in wave {
                // Top bucket touches HEAD (mutable) -> short TTL (30s); older sealed buckets -> 24h TTL.
                let ttl = if b_hi >= head { 30 } else { 24 * 3600 };
                if let Some(v) = self.cache.get_log_msg_bucket(&url, b_lo, b_hi, ttl) {
                    if let Some(arr) = v.as_array() {
                        for e in arr {
                            let r = e.get("rev").and_then(|x| x.as_i64()).unwrap_or(0);
                            all_entries.push((r, e.clone()));
                        }
                    }
                    cache_hits += 1;
                } else {
                    missing.push((b_hi, b_lo));
                }
            }
            if missing.is_empty() {
                continue;
            }
            let fetched: Vec<(i64, i64, Result<Value, String>)> = std::thread::scope(|scope| {
                let handles: Vec<_> = missing
                    .iter()
                    .map(|&(b_hi, b_lo)| {
                        let u = url.clone();
                        scope.spawn(move || {
                            let r = self.log_messages(&u, b_hi, b_lo, (b_hi - b_lo + 1) as i32);
                            (b_hi, b_lo, r)
                        })
                    })
                    .collect();
                handles.into_iter().filter_map(|h| h.join().ok()).collect()
            });
            for (b_hi, b_lo, res) in fetched {
                net_fetched_buckets += 1;
                let v = res?;
                self.cache.put_log_msg_bucket(&url, b_lo, b_hi, &v);
                if let Some(arr) = v.as_array() {
                    for e in arr {
                        let r = e.get("rev").and_then(|x| x.as_i64()).unwrap_or(0);
                        all_entries.push((r, e.clone()));
                    }
                }
            }
        }

        all_entries.sort_by(|a, b| b.0.cmp(&a.0));
        all_entries.dedup_by_key(|x| x.0);

        // Precise token match: match `#123456` or standalone `123456` bounded by non-digits (avoid partial number hits).
        let digits = issue_number.trim_start_matches('#').trim();
        let needle_hash = format!("#{}", digits);
        let mut matching = Vec::new();
        let is_boundary = |b: Option<u8>| -> bool {
            match b {
                None => true,
                Some(c) => !c.is_ascii_digit(),
            }
        };
        for (_r, entry) in all_entries.iter() {
            let msg = entry.get("message").and_then(|m| m.as_str()).unwrap_or("");
            let mb = msg.as_bytes();
            let mut hit_hash_simple = false;
            for (idx, _) in msg.match_indices(&needle_hash) {
                let after_ok = is_boundary(mb.get(idx + needle_hash.len()).copied());
                if after_ok {
                    hit_hash_simple = true;
                    break;
                }
            }
            let mut hit_plain = false;
            if !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) {
                let db = digits.as_bytes();
                for (idx, _) in msg.match_indices(digits) {
                    let before_ok = is_boundary(if idx > 0 { Some(mb[idx - 1]) } else { None });
                    let after_ok = is_boundary(mb.get(idx + db.len()).copied());
                    if before_ok && after_ok {
                        hit_plain = true;
                        break;
                    }
                }
            }
            if hit_hash_simple || hit_plain {
                matching.push(json!({
                    "rev": entry.get("rev"),
                    "date": entry.get("date"),
                    "message": msg,
                }));
            }
        }
        Ok(json!({
            "src_url": url,
            "issue": issue_number,
            "scanned_limit": scan_limit,
            "range": [low, head],
            "buckets_total": buckets.len(),
            "buckets_cache_hits": cache_hits,
            "buckets_network_fetched": net_fetched_buckets,
            "elapsed_ms": t0.elapsed().as_secs_f64() * 1000.0,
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
