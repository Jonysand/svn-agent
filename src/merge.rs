use crate::engine::SvnEngine;
use crate::ffi::{
    diff_strings, merge3, mergeinfo_add_revs, mergeinfo_filter_eligible, wc_checkout, wc_commit,
    wc_merge_ranges, wc_status, wc_update, CommitOp,
};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

fn parent_dir_rel(rel: &str) -> String {
    match rel.rfind('/') {
        Some(p) => rel[..p].to_string(),
        None => String::new(),
    }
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
        if target_url.is_empty() {
            self.with_session_at(&self.repo_root, f)
        } else {
            self.with_session_at(target_url, f)
        }
    }

    fn with_dst_file(&self, dst_full: &str, rel: &str) -> Option<Vec<u8>> {
        let repo_rel = self.rel_to_repo(&format!("{}/{}", dst_full, rel)).1;
        self.with_read_session_pub("", |s| s.get_file(&repo_rel, -1).map(|(b, _)| b)).ok()
    }

    fn with_dst_file_exists(&self, dst_full: &str, rel: &str) -> bool {
        let repo_rel = self.rel_to_repo(&format!("{}/{}", dst_full, rel)).1;
        self.with_read_session_pub("", |s| s.stat(&repo_rel, -1))
            .map(|v| v.get("exists").and_then(|b| b.as_bool()).unwrap_or(false))
            .unwrap_or(false)
    }

    fn get_dst_work_state(
        &self,
        dst_full: &str,
        rel_sub: &str,
        work_files: &mut HashMap<String, Option<Vec<u8>>>,
        base_revs: &mut HashMap<String, i64>,
    ) -> Result<Option<Vec<u8>>, String> {
        if let Some(v) = work_files.get(rel_sub) {
            return Ok(v.clone());
        }
        let repo_rel = self.rel_to_repo(&format!("{}/{}", dst_full, rel_sub)).1;
        match self.with_read_session_pub(dst_full, |s| s.get_file(&repo_rel, -1)) {
            Ok((bytes, meta)) => {
                let c_rev = meta.get("committed_rev").and_then(|v| v.as_i64()).unwrap_or(-1);
                base_revs.insert(rel_sub.to_string(), c_rev);
                work_files.insert(rel_sub.to_string(), Some(bytes.clone()));
                Ok(Some(bytes))
            }
            Err(_) => {
                work_files.insert(rel_sub.to_string(), None);
                Ok(None)
            }
        }
    }

    /// Pure zero-WC remote cherry-pick merge using in-memory libsvn_diff three-way merge.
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

        let _dst_rel = self.rel_to_repo(&dst_full).1;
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

        let mut work_files: HashMap<String, Option<Vec<u8>>> = HashMap::new();
        let mut base_revs: HashMap<String, i64> = HashMap::new();
        let mut clean_files: HashSet<String> = HashSet::new();
        let mut conflict_files: HashSet<String> = HashSet::new();
        let mut applied_revs = Vec::new();
        let mut skipped_revs = Vec::new();
        let mut errors = Vec::new();

        for &r in &eligible_revs {
            let src_logs = match self.log(&src_full, r, r, 1, true) {
                Ok(v) => v,
                Err(e) => {
                    errors.push(json!({"rev": r, "error": e}));
                    continue;
                }
            };
            let arr = match src_logs.as_array() {
                Some(a) if !a.is_empty() => a,
                _ => {
                    skipped_revs.push(json!({"rev": r, "reason": "revision not found on src_url"}));
                    continue;
                }
            };

            let mut changed_under_src = Vec::new();
            if let Some(paths) = arr[0].get("paths").and_then(|p| p.as_array()) {
                for p in paths {
                    let p_abs = p.get("path").and_then(|v| v.as_str()).unwrap_or("").trim_start_matches('/');
                    let inside = if src_rel.is_empty() || p_abs == src_rel {
                        true
                    } else {
                        p_abs.starts_with(&(src_rel.clone() + "/"))
                    };
                    if !inside {
                        continue;
                    }
                    let rel_sub = if src_rel.is_empty() {
                        p_abs.to_string()
                    } else if p_abs == src_rel {
                        String::new()
                    } else {
                        p_abs[src_rel.len() + 1..].to_string()
                    };
                    let action = p.get("action").and_then(|v| v.as_str()).unwrap_or("M");
                    let kind = p.get("kind").and_then(|v| v.as_i64()).unwrap_or(0);
                    changed_under_src.push((rel_sub, action.to_string(), kind, p.clone()));
                }
            }

            if changed_under_src.is_empty() {
                skipped_revs.push(json!({"rev": r, "reason": "revision has no file changes inside src_url"}));
                continue;
            }

            let mut file_changes: Vec<(String, String)> = Vec::new();
            for (rel_sub, action, kind, _info) in &changed_under_src {
                if rel_sub.is_empty() {
                    continue;
                }
                if !passes_filter(rel_sub) {
                    continue;
                }
                if *kind == 2 {
                    if action == "D" {
                        let ls_res = self.ls(&format!("{}/{}", dst_full, rel_sub), -1);
                        if let Ok(ls) = ls_res {
                            if let Some(lst) = ls.get("entries").and_then(|e| e.as_array()) {
                                for ent in lst {
                                    if ent.get("kind").and_then(|k| k.as_str()) == Some("file") {
                                        let nm = ent.get("name").and_then(|n| n.as_str()).unwrap_or("");
                                        file_changes.push((format!("{}/{}", rel_sub, nm), "D".to_string()));
                                    }
                                }
                            }
                        }
                    }
                    continue;
                }
                file_changes.push((rel_sub.clone(), action.clone()));
            }

            if file_changes.is_empty() {
                applied_revs.push(r);
                continue;
            }

            let mut rev_ok = true;
            file_changes.sort_by(|a, b| {
                let ad = if a.1 == "D" { 0 } else { 1 };
                let bd = if b.1 == "D" { 0 } else { 1 };
                ad.cmp(&bd).then(a.0.cmp(&b.0))
            });

            for (rel_sub, action) in &file_changes {
                if rel_sub.is_empty() {
                    continue;
                }
                match self.merge_single_path(r, &src_full, &dst_full, rel_sub, action, resolve_policy, &mut work_files, &mut base_revs, &mut clean_files, &mut conflict_files) {
                    Ok(_) => {}
                    Err(e) => {
                        rev_ok = false;
                        errors.push(json!({"rev": r, "path": rel_sub, "error": e}));
                    }
                }
            }
            if rev_ok {
                applied_revs.push(r);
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

        for rel in &sorted_work_rels {
            let w = &work_files[rel];
            let crev = base_revs.get(rel).copied().unwrap_or(-1);
            let dst_file_url = format!("{}/{}", dst_full, rel);
            match w {
                Some(new_bytes) => {
                    let remote_cur = self.with_dst_file(&dst_full, rel);
                    let changed = match &remote_cur {
                        Some(old) => old != new_bytes,
                        None => true,
                    };
                    if changed {
                        let d = diff_strings(remote_cur.as_deref().unwrap_or(&[]), new_bytes, &format!("a/{}", rel), &format!("b/{}", rel)).unwrap_or_default();
                        let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, new_bytes);
                        changed_outputs.push(json!({"path": rel, "url": dst_file_url, "change": "modified_or_added", "diff": d, "new_content_base64": b64}));
                        ops.push(CommitOp::put(rel, new_bytes.clone(), crev));
                    }
                }
                None => {
                    if self.with_dst_file_exists(&dst_full, rel) {
                        changed_outputs.push(json!({"path": rel, "url": dst_file_url, "change": "deleted"}));
                        ops.push(CommitOp::rm(rel, -1));
                    }
                }
            }
        }

        let mut new_mi_str = None;
        if record_mergeinfo && !applied_revs.is_empty() {
            let merged = mergeinfo_add_revs(&existing_mi, &src_rel, &applied_revs)?;
            if merged.trim() != existing_mi.trim() {
                new_mi_str = Some(merged);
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
                    final_ops.push(CommitOp::prop_set("", "svn:mergeinfo", mi_s, true));
                }
                let sess = self.ctx.open_session(&dst_full)?;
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
        let mut sorted_cf: Vec<String> = conflict_files.iter().cloned().collect();
        sorted_cf.sort();
        for rel in &sorted_cf {
            let content_str = work_files
                .get(rel)
                .and_then(|o| o.as_ref())
                .map(|b| String::from_utf8_lossy(b).into_owned())
                .unwrap_or_default();
            let note = if content_str.is_empty() { "target_missing_or_deleted_tree_conflict" } else { "text_conflict_markers" };
            conflict_details.push(json!({"path": rel, "rel_under_dst": rel, "kind": note, "content_with_markers": content_str}));
        }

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
            "changed_files": changed_outputs,
            "committed": committed,
            "dry_run": dry_run,
            "commit_info": commit_info,
            "commit_skipped_reason": commit_skipped_reason,
        }))
    }

    #[allow(clippy::too_many_arguments)]
    fn merge_single_path(
        &self,
        r: i64,
        src_full: &str,
        dst_full: &str,
        rel_sub: &str,
        action: &str,
        resolve_policy: &str,
        work_files: &mut HashMap<String, Option<Vec<u8>>>,
        base_revs: &mut HashMap<String, i64>,
        clean_files: &mut HashSet<String>,
        conflict_files: &mut HashSet<String>,
    ) -> Result<(), String> {
        if action == "D" {
            let dst_cur = self.get_dst_work_state(dst_full, rel_sub, work_files, base_revs)?;
            if dst_cur.is_some() {
                work_files.insert(rel_sub.to_string(), None);
            }
            clean_files.insert(rel_sub.to_string());
            return Ok(());
        }

        let repo_rel_src = self.rel_to_repo(&format!("{}/{}", src_full, rel_sub)).1;
        let ancestor = self
            .with_read_session_pub(src_full, |s| s.get_file(&repo_rel_src, r - 1).map(|(b, _)| b))
            .unwrap_or_default();
        let source = self
            .with_read_session_pub(src_full, |s| s.get_file(&repo_rel_src, r).map(|(b, _)| b))
            .unwrap_or_default();

        let local_opt = self.get_dst_work_state(dst_full, rel_sub, work_files, base_revs)?;
        match local_opt {
            None => {
                // Target branch does not have this file.
                if action == "M" && !ancestor.is_empty() && source != ancestor && resolve_policy == "postpone" {
                    // Source modified a file that target doesn't have -> conflict (missing target file), do NOT auto-create it silently.
                    conflict_files.insert(rel_sub.to_string());
                    work_files.insert(rel_sub.to_string(), None);
                    return Ok(());
                }
                if source.is_empty() && ancestor.is_empty() {
                    work_files.insert(rel_sub.to_string(), None);
                } else {
                    let (merged, has_c) = merge3(&ancestor, &[], &source, false)?;
                    if has_c {
                        let chosen = match resolve_policy {
                            "source" | "theirs" => source,
                            "target" | "mine" => Vec::new(),
                            _ => {
                                conflict_files.insert(rel_sub.to_string());
                                merged
                            }
                        };
                        work_files.insert(rel_sub.to_string(), Some(chosen));
                    } else {
                        clean_files.insert(rel_sub.to_string());
                        work_files.insert(rel_sub.to_string(), Some(merged));
                    }
                }
            }
            Some(local_bytes) => {
                if local_bytes == ancestor || local_bytes == source {
                    clean_files.insert(rel_sub.to_string());
                    conflict_files.remove(rel_sub);
                    if local_bytes == ancestor {
                        work_files.insert(rel_sub.to_string(), Some(source));
                    }
                    return Ok(());
                }
                let (merged, has_c) = merge3(&ancestor, &local_bytes, &source, false)?;
                if has_c {
                    if resolve_policy == "source" || resolve_policy == "theirs" {
                        work_files.insert(rel_sub.to_string(), Some(source));
                        conflict_files.remove(rel_sub);
                    } else if resolve_policy == "target" || resolve_policy == "mine" {
                        work_files.insert(rel_sub.to_string(), Some(local_bytes));
                        conflict_files.remove(rel_sub);
                    } else {
                        conflict_files.insert(rel_sub.to_string());
                        work_files.insert(rel_sub.to_string(), Some(merged));
                    }
                } else {
                    clean_files.insert(rel_sub.to_string());
                    conflict_files.remove(rel_sub);
                    work_files.insert(rel_sub.to_string(), Some(merged));
                }
            }
        }
        Ok(())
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
