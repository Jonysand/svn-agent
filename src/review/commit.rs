use crate::ffi::{wc_commit, wc_resolve_paths, wc_revert, wc_status, CommitOp};
use crate::review::store::{approval_blockers, state_str, ReviewStore};
use base64::Engine;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;

fn bundle_export_best_effort(store: &ReviewStore, id: &str) {
    let _ = crate::review::bundle::export_review_bundle_html(store, id, None);
}

impl ReviewStore {
    pub fn review_content_fingerprint(&self, id: &str, meta: &Value) -> String {
        use sha1::{Digest, Sha1};
        let mut h = Sha1::new();
        h.update(meta.get("message").and_then(|v| v.as_str()).unwrap_or("").as_bytes());
        if let Some(files) = meta.get("files").and_then(|v| v.as_array()) {
            for f in files {
                if !f.get("included").and_then(|v| v.as_bool()).unwrap_or(true) {
                    continue;
                }
                h.update(f.get("id").and_then(|v| v.as_str()).unwrap_or("").as_bytes());
                h.update(f.get("base_rev").and_then(|v| v.as_i64()).unwrap_or(-1).to_string().as_bytes());
                if f.get("binary").and_then(|v| v.as_bool()).unwrap_or(false) {
                    h.update(f.get("new_md5").and_then(|v| v.as_str()).unwrap_or("").as_bytes());
                    h.update(f.get("source_url").and_then(|v| v.as_str()).unwrap_or("").as_bytes());
                    h.update(f.get("source_rev").and_then(|v| v.as_i64()).unwrap_or(-1).to_string().as_bytes());
                    h.update(f.get("new_size").and_then(|v| v.as_i64()).unwrap_or(-1).to_string().as_bytes());
                }
                let nk = f.get("new_blob").and_then(|v| v.as_str()).unwrap_or("");
                if !nk.is_empty() {
                    if let Some(b) = self.load_blob(id, nk) {
                        h.update(&b);
                    }
                }
            }
        }
        format!("{:x}", h.finalize())
    }

    pub fn build_commit_ops_for_review(&self, id: &str, meta: &Value) -> Result<(String, Vec<Value>), String> {
        self.build_commit_ops_with_binary_opts(id, meta, None)
    }

    pub fn build_commit_ops_with_binary_opts(&self, id: &str, meta: &Value, binary_overrides: Option<&Value>) -> Result<(String, Vec<Value>), String> {
        if meta.get("readonly").and_then(|v| v.as_bool()).unwrap_or(false)
            || crate::review::is_readonly_kind(meta.get("kind").and_then(|v| v.as_str()).unwrap_or(""))
        {
            return Err("只读对比审阅单（branch_compare）不生成任何 SVN 提交操作".into());
        }
        let kind = meta.get("kind").and_then(|v| v.as_str()).unwrap_or("ops");
        let mut base_url = meta.get("base_url").and_then(|v| v.as_str()).unwrap_or("").to_string();
        if base_url.is_empty() {
            base_url = meta.get("dst_url").and_then(|v| v.as_str()).unwrap_or("").to_string();
        }

        if kind == "zero_wc_merge" || kind == "sparse_wc_merge" {
            if let Some(d) = meta.get("dst_url").and_then(|v| v.as_str()) {
                base_url = d.to_string();
            }
        }
        let mut ops: Vec<Value> = Vec::new();
        let files = meta.get("files").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        for f in &files {
            if !f.get("included").and_then(|v| v.as_bool()).unwrap_or(true) {
                continue;
            }
            let is_dir = f.get("is_dir").and_then(|v| v.as_bool()).unwrap_or(false);
            let rel = f.get("path").and_then(|v| v.as_str()).unwrap_or("");
            // Always use the file's absolute remote URL when available so ops resolve identically
            // even when `base_url` is a repository root, a branch root, or a subdirectory.
            let f_url = f.get("url").and_then(|v| v.as_str()).unwrap_or("").trim_end_matches('/');
            let clean_rel = if rel == "." { "" } else { rel.trim_end_matches('/') };
            let path_for_op = if !f_url.is_empty() {
                f_url.to_string()
            } else if base_url.is_empty() {
                clean_rel.to_string()
            } else if clean_rel.is_empty() {
                base_url.trim_end_matches('/').to_string()
            } else {
                format!("{}/{}", base_url.trim_end_matches('/'), clean_rel)
            };
            let change = f.get("change").and_then(|v| v.as_str()).unwrap_or("modified");
            let _ = change;
            let new_key = f.get("new_blob").and_then(|v| v.as_str()).unwrap_or("");
            let old_key = f.get("old_blob").and_then(|v| v.as_str()).unwrap_or("");
            let has_new = f.get("new_size").is_some() && (!new_key.is_empty() || (!is_dir && new_key.is_empty() && old_key.is_empty() && f.get("new_size").and_then(|v| v.as_i64()) == Some(0)));
            let deleted = (is_dir && f.get("change_hint").is_some()) || (f.get("change").and_then(|v| v.as_str()) == Some("deleted") && new_key.is_empty());
            let base_rev = f.get("base_rev").and_then(|v| v.as_i64()).unwrap_or(-1);

            if is_dir {
                if f.get("change").and_then(|v| v.as_str()) == Some("mkdir") {
                    ops.push(json!({"action": "mkdir", "path": path_for_op}));
                }
            } else if f.get("change").and_then(|v| v.as_str()) == Some("deleted") || (new_key.is_empty() && !has_new && old_key.len() > 0) {
                ops.push(json!({"action": "rm", "path": path_for_op, "base_rev": base_rev}));
            } else if f.get("binary").and_then(|v| v.as_bool()).unwrap_or(false) {
                let (bytes, origin) = self.resolve_binary_bytes_for_file(id, f, binary_overrides)?;
                let bmd5 = crate::review::store::md5_hex_of(&bytes);
                self.engine.cache.put_blob_with_key(&bmd5, &bytes);
                let mut put = json!({
                    "action": "put",
                    "path": path_for_op,
                    "binary_md5": bmd5,
                    "expected_size": bytes.len(),
                    "binary_origin": origin,
                    "base_rev": base_rev,
                });
                if f.get("change").and_then(|v| v.as_str()) == Some("added") {
                    put["base_rev"] = json!(-1);
                }
                ops.push(put);
            } else if new_key.len() > 0 || f.get("new_size").and_then(|v| v.as_i64()) == Some(0) {
                let bytes = if new_key.is_empty() { Vec::new() } else { self.load_blob(id, new_key).unwrap_or_default() };
                let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                let mut put = json!({"action": "put", "path": path_for_op, "content_base64": b64, "base_rev": base_rev});
                if f.get("change").and_then(|v| v.as_str()) == Some("added") {
                    put["base_rev"] = json!(-1);
                }
                ops.push(put);
            }

            if let Some(props) = f.get("prop_changes").and_then(|v| v.as_array()) {
                for pc in props {
                    let pname = pc.get("name").and_then(|v| v.as_str()).unwrap_or("");
                    if pname.is_empty() || pname == "(local WC props)" {
                        continue;
                    }
                    let action = pc.get("action").and_then(|v| v.as_str()).unwrap_or("modified");
                    if action == "deleted" {
                        ops.push(json!({"action": "propdel", "path": path_for_op, "name": pname, "is_dir": is_dir}));
                    } else {
                        ops.push(json!({"action": "propset", "path": path_for_op, "name": pname, "value": pc.get("new").and_then(|v| v.as_str()).unwrap_or(""), "is_dir": is_dir}));
                    }
                }
            }
            let _ = deleted;
        }
        // Mergeinfo fallback if user didn't uncheck it and it isn't already in files
        if kind == "zero_wc_merge" {
            if let Some(mi) = meta.get("mergeinfo_new_value").and_then(|v| v.as_str()) {
                let already = ops.iter().any(|o| o.get("name").and_then(|v| v.as_str()) == Some("svn:mergeinfo"));
                if !already {
                    ops.push(json!({"action": "propset", "path": base_url, "name": "svn:mergeinfo", "value": mi, "is_dir": true}));
                }
            }
        }
        Ok((base_url, ops))
    }

    pub fn dry_run_review(&self, id: &str, patch_opt: Option<&Value>) -> Result<Value, String> {
        if let Some(p) = patch_opt {
            self.apply_client_patch(id, p)?;
        }
        let mut meta = self.get_meta(id)?;
        if meta.get("readonly").and_then(|v| v.as_bool()).unwrap_or(false)
            || crate::review::is_readonly_kind(meta.get("kind").and_then(|v| v.as_str()).unwrap_or(""))
        {
            return Ok(json!({
                "ok": true, "dry_run_ok": true,
                "message": "只读对比审阅单（branch_compare）：未执行任何 SVN 写事务，0 写入。",
                "readonly": true,
            }));
        }
        let kind = meta.get("kind").and_then(|v| v.as_str()).unwrap_or("ops").to_string();
        let msg = meta.get("message").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let t0 = std::time::Instant::now();
        let result: Result<Value, String> = (|| {
            if kind == "wc_local" {
                let wc = PathBuf::from(meta.get("wc_path").and_then(|v| v.as_str()).unwrap_or(""));
                let st = wc_status(&self.engine.ctx, &wc, 3)?;
                let conf: Vec<String> = st
                    .iter()
                    .filter(|x| x.get("conflicted").and_then(|v| v.as_bool()).unwrap_or(false))
                    .filter_map(|x| x.get("path").and_then(|v| v.as_str()).map(|s| s.to_string()))
                    .collect();
                if !conf.is_empty() {
                    return Err(format!("本地工作副本仍有 {} 个冲突项未解决: {:?}", conf.len(), conf));
                }
                return Ok(json!({"checked": "wc_status", "note": "本地 WC 状态正常、无冲突；本地 WC 提交由 svn_client_commit 原子提交并做服务端版本校验"}));
            }
            let (base_url, ops) = self.build_commit_ops_with_binary_opts(id, &meta, meta.get("binary_file_overrides"))?;
            if ops.is_empty() {
                return Err("没有需要提交的已勾选变更".into());
            }
            self.engine.commit_ops(&base_url, ops, &msg, true)
        })();

        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let now = crate::review::store::now_secs();
        let ok = result.is_ok();
        let msg_out = match &result {
            Ok(_v) => format!("服务端事务预演通过（已执行全部操作后 abort 回滚，0 写入，耗时 {:.0}ms）", elapsed_ms),
            Err(e) => format!("服务端预演未通过：{}", e),
        };
        meta["checks"]["server_dry_run_ok"] = json!(ok);
        meta["checks"]["server_dry_run_msg"] = json!(msg_out);
        meta["checks"]["checked_at"] = json!(now);
        meta["checks"]["elapsed_ms"] = json!(elapsed_ms);
        self.save_meta(&meta)?;
        match result {
            Ok(v) => Ok(json!({"ok": true, "dry_run_ok": true, "message": msg_out, "detail": v, "elapsed_ms": elapsed_ms})),
            Err(_e) => Ok(json!({"ok": true, "dry_run_ok": false, "message": msg_out, "elapsed_ms": elapsed_ms})),
        }
    }

    /// Submit a review after human approval.
    /// `channel`: "browser" (already human-approved in browser via CSRF token) or "agent" (MCP/CLI tool call; requires prior approval unless force_approve=true).
    pub fn commit_review(&self, id: &str, channel: &str, opts: &Value) -> Result<Value, String> {
        {
            let m0 = self.get_meta(id)?;
            if m0.get("readonly").and_then(|v| v.as_bool()).unwrap_or(false)
                || crate::review::is_readonly_kind(m0.get("kind").and_then(|v| v.as_str()).unwrap_or(""))
            {
                return Err("拒绝提交：这是只读对比审阅单（branch_compare），用于展示两个远端版本之间的差异，不会向任何 SVN 分支写入。若您想把一侧内容同步到目标分支，请告诉 Agent 创建 merge/commit 审阅单。".into());
            }
        }
        let force_approve = opts.get("force_approve").and_then(|v| v.as_bool()).unwrap_or(false);
        let approve_first = opts.get("approve_first").and_then(|v| v.as_bool()).unwrap_or(false);

        {
            let meta = self.get_meta(id)?;
            let st = state_str(&meta);
            if st == "committed" {
                return Ok(json!({
                    "already_committed": true,
                    "committed": true,
                    "review_id": id,
                    "commit_result": meta.get("commit_result"),
                }));
            }
            if st == "committing" {
                return Err("审阅单正在提交中，请勿重复点击提交".into());
            }
            if st == "discarded" || st == "rejected" {
                if !(st == "rejected" && approve_first) {
                    return Err(format!("审阅单状态为 '{}'，不能提交", st));
                }
            }
            if st != "approved" && !force_approve && !approve_first {
                return Err(format!(
                    "审阅单尚未经过人工批准（当前状态: {}）。请先把审阅 HTML（review_html_path 或 review_file）发给用户审阅 diff；用户已在对话中明确授权直接提交时，可传 approve_first=true（提交 HTML 请传 review_file=...）。当前审阅入口: {}",
                    st,
                    self.open_browser_url(id)
                ));
            }
        }

        // Apply pending browser patch (message edits, included files, content edits) before approving/committing
        if let Some(patch) = opts.get("patch") {
            self.apply_client_patch(id, patch)?;
        }

        let mut meta = {
            let m = self.get_meta(id)?;
            if state_str(&m) != "approved" {
                if approve_first || force_approve {
                    let mut ap_patch = json!({
                        "action": "approve",
                        "by": opts.get("by").and_then(|v| v.as_str()).unwrap_or(channel),
                    });
                    if opts.get("allow_placeholder_message").and_then(|v| v.as_bool()).unwrap_or(false) {
                        ap_patch["allow_placeholder_message"] = json!(true);
                    }
                    self.apply_client_patch(id, &ap_patch)?;
                } else {
                    return Err("审阅单尚未批准".into());
                }
            }
            self.get_meta(id)?
        };
        let content_fp = self.review_content_fingerprint(id, &meta);

        // Integrity check: content must not have changed since human approval
        if let Some(fp_saved) = meta.get("approved_fingerprint").and_then(|v| v.as_str()) {
            if fp_saved != content_fp {
                return Err("批准之后审阅内容又发生了修改，批准已失效！请重新确认最新 diff 后再提交。".into());
            }
        }

        let blockers = approval_blockers(&meta, opts, &self.engine.config);
        if !blockers.is_empty() {
            return Err(format!("提交前检查未通过：{}", blockers.join("；")));
        }

        let kind = meta.get("kind").and_then(|v| v.as_str()).unwrap_or("ops").to_string();
        let msg = meta.get("message").and_then(|v| v.as_str()).unwrap_or("").to_string();

        // Mark committing so double clicks can't race
        meta["state"] = json!("committing");
        meta["commit_source"] = json!(channel);
        self.save_meta(&meta)?;

        let run_res = self.execute_commit_inner(id, &meta, &kind, &msg, opts);
        let mut final_meta = self.get_meta(id)?;
        match run_res {
            Ok(ci) => {
                let mut ci_final = ci.clone();
                if let Some(prev_partial) = final_meta.get("partial_commit_info").cloned().filter(|v| !v.is_null()) {
                    if let Some(obj) = ci_final.as_object_mut() {
                        obj.insert("earlier_partial_commit_info".into(), prev_partial);
                    }
                }
                final_meta["state"] = json!("committed");
                final_meta["committed_at"] = json!(crate::review::store::now_secs());
                final_meta["commit_result"] = ci_final.clone();
                final_meta["commit_error"] = Value::Null;
                self.save_meta(&final_meta)?;
                Ok(json!({
                    "committed": true,
                    "review_id": id,
                    "state": "committed",
                    "revision": ci_final.get("revision").or_else(|| ci_final.get("commit_info").and_then(|c| c.get("revision"))).cloned().unwrap_or(Value::Null),
                    "revisions": ci_final.get("revisions").cloned().unwrap_or(Value::Null),
                    "split_by_authz": ci_final.get("split_by_authz").cloned().unwrap_or(Value::Null),
                    "commit_result": ci_final,
                    "review_url": self.open_browser_url(id),
                }))
            }
            Err(e) => {
                if let Some(rest) = e.strip_prefix("__PARTIAL_COMMIT__") {
                    let json_line = rest.lines().next().unwrap_or("{}");
                    let marker: Value = serde_json::from_str(json_line).unwrap_or_else(|_| json!({}));
                    // Remove already-committed files from inclusion so re-running this review only submits remaining files.
                    if let Some(committed_urls) = marker.get("committed_file_urls").and_then(|v| v.as_array()) {
                        let set: std::collections::HashSet<&str> = committed_urls.iter().filter_map(|v| v.as_str()).collect();
                        if let Some(fs) = final_meta.get_mut("files").and_then(|v| v.as_array_mut()) {
                            for f in fs.iter_mut() {
                                let fu = f.get("url").and_then(|v| v.as_str()).unwrap_or("").trim_end_matches('/').to_string();
                                if set.contains(fu.as_str()) {
                                    f["included"] = json!(false);
                                    f["partial_committed"] = json!(true);
                                }
                            }
                        }
                    }
                    final_meta["state"] = json!("approved");
                    final_meta["partial_commit_info"] = marker.clone();
                    final_meta["commit_error"] = json!(e);
                    final_meta["last_commit_attempt_at"] = json!(crate::review::store::now_secs());
                    let _ = self.save_meta(&final_meta);
                    let _ = bundle_export_best_effort(self, id);
                    return Err(format!("部分子树已提交成功，剩余子树提交失败（已自动将已提交文件从本审阅单后续提交中排除，直接重试只会提交剩余未提交部分，不会重复提交已入库部分）：\n{}", rest));
                }
                final_meta["state"] = json!("approved");
                final_meta["commit_error"] = json!(e);
                final_meta["last_commit_attempt_at"] = json!(crate::review::store::now_secs());
                self.save_meta(&final_meta)?;
                Err(format!("提交失败（远端未被部分写入，审阅单保留为已批准状态可重试）：{}", e))
            }
        }
    }

    fn execute_commit_inner(&self, id: &str, meta: &Value, kind: &str, msg: &str, opts: &Value) -> Result<Value, String> {
        if kind == "sparse_wc_merge" && meta.get("extra").and_then(|e| e.get("sparse_wc_commit")).and_then(|v| v.as_bool()).unwrap_or(true) {
            // Sync resolved file contents to tool-owned sparse WC, resolve conflict flags, then svn_client_commit on selected files only
            let wc_str = meta.get("wc_path").and_then(|v| v.as_str()).unwrap_or("");
            let wc_path = PathBuf::from(wc_str);
            if !wc_path.starts_with(&self.engine.sparse_wc_root) {
                return Err("拒绝提交非工具自有的稀疏工作副本".into());
            }
            let mut targets: Vec<PathBuf> = Vec::new();
            let mut resolve_paths: Vec<PathBuf> = Vec::new();
            let st_now = wc_status(&self.engine.ctx, &wc_path, 3)?;
            let mut wc_conflict_paths: HashMap<String, PathBuf> = HashMap::new();
            for s in &st_now {
                if s.get("conflicted").and_then(|v| v.as_bool()).unwrap_or(false) || s.get("text").and_then(|v| v.as_str()) == Some("conflicted") {
                    if let Some(p) = s.get("path").and_then(|v| v.as_str()) {
                        let pb = PathBuf::from(p);
                        let key = pb.strip_prefix(&wc_path).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or_else(|_| p.to_string());
                        wc_conflict_paths.insert(key, pb);
                    }
                }
            }

            if let Some(files) = meta.get("files").and_then(|v| v.as_array()) {
                for f in files {
                    if !f.get("included").and_then(|v| v.as_bool()).unwrap_or(true) {
                        continue;
                    }
                    if f.get("is_dir").and_then(|v| v.as_bool()).unwrap_or(false) {
                        // Dir props (like svn:mergeinfo) handled via native WC commit of root dir when "." included
                        if f.get("path").and_then(|v| v.as_str()) == Some(".") {
                            targets.push(wc_path.clone());
                        }
                        continue;
                    }
                    let rel = f.get("path").and_then(|v| v.as_str()).unwrap_or("");
                    let lp = wc_path.join(rel);
                    if let Some(nk) = f.get("new_blob").and_then(|v| v.as_str()) {
                        if !nk.is_empty() {
                            if let Some(b) = self.load_blob(id, nk) {
                                if let Ok(cur) = std::fs::read(&lp) {
                                    if cur != b {
                                        std::fs::write(&lp, &b).map_err(|e| format!("写回稀疏 WC 文件失败 {:?}: {}", lp, e))?;
                                    }
                                } else if f.get("change").and_then(|v| v.as_str()) != Some("deleted") {
                                    if let Some(parent) = lp.parent() {
                                        let _ = std::fs::create_dir_all(parent);
                                    }
                                    std::fs::write(&lp, &b).map_err(|e| format!("写入稀疏 WC 文件失败 {:?}: {}", lp, e))?;
                                }
                            }
                        }
                    }
                    if let Some(cp) = wc_conflict_paths.get(rel) {
                        resolve_paths.push(cp.clone());
                    }
                    targets.push(lp);
                }
            }
            if !resolve_paths.is_empty() {
                wc_resolve_paths(&self.engine.ctx, &resolve_paths, "working")?;
            }
            if targets.is_empty() {
                return Err("没有勾选任何要提交的文件".into());
            }
            let anchor = targets.first().and_then(|t| self.engine.resolve_remote_url_for_local_path(t))
                .or_else(|| meta.get("dst_url").and_then(|v| v.as_str()).map(|s| s.to_string()));
            let res = crate::ffi::wc_commit_with_verify(Some(&self.engine), &self.engine.ctx, &targets, msg, 3, anchor.as_deref())?;
            let _ = wc_revert(&self.engine.ctx, &wc_path, true);
            return Ok(res);
        }

        if kind == "wc_local" || meta.get("extra").and_then(|e| e.get("wc_commit")).and_then(|v| v.as_bool()).unwrap_or(false) {
            let mut targets = Vec::new();
            let mut resolve_list = Vec::new();
            let mut depth_any = 3;
            if let Some(files) = meta.get("files").and_then(|v| v.as_array()) {
                for f in files {
                    if f.get("included").and_then(|v| v.as_bool()).unwrap_or(true) {
                        if let Some(lp_s) = f.get("local_path").and_then(|v| v.as_str()) {
                            if !lp_s.is_empty() {
                                let lp = PathBuf::from(lp_s);
                                let is_dir = f.get("is_dir").and_then(|v| v.as_bool()).unwrap_or(false);
                                let ch = f.get("change").and_then(|v| v.as_str()).unwrap_or("modified");
                                if !is_dir && ch != "deleted" {
                                    if let Some(nk) = f.get("new_blob").and_then(|v| v.as_str()) {
                                        if !nk.is_empty() {
                                            if let Some(bytes) = self.load_blob(id, nk) {
                                                let cur = std::fs::read(&lp).unwrap_or_default();
                                                if cur != bytes {
                                                    std::fs::write(&lp, &bytes).map_err(|e| format!("将审阅界面修改写回本地文件 {:?} 失败: {}", lp, e))?;
                                                }
                                            }
                                        }
                                    }
                                }
                                if f.get("conflicted").and_then(|v| v.as_bool()).unwrap_or(false) || f.get("resolved_by_user").and_then(|v| v.as_bool()).unwrap_or(false) {
                                    resolve_list.push(lp.clone());
                                }
                                if is_dir { depth_any = 3; }
                                targets.push(lp);
                            }
                        }
                    }
                }
            }
            if !resolve_list.is_empty() {
                wc_resolve_paths(&self.engine.ctx, &resolve_list, "working")?;
            }
            if targets.is_empty() {
                return Err("没有勾选任何要提交的本地 WC 文件".into());
            }
            let anchor = targets.first().and_then(|t| self.engine.resolve_remote_url_for_local_path(t))
                .or_else(|| meta.get("files").and_then(|f| f.as_array()).and_then(|arr| arr.first()).and_then(|f0| f0.get("url")).and_then(|u| u.as_str()).map(|s| s.to_string()));
            return crate::ffi::wc_commit_with_verify(Some(&self.engine), &self.engine.ctx, &targets, msg, depth_any, anchor.as_deref());
        }

        // Zero-WC: pre-check remote optimistic base, then server dry-run transaction (abort), then real atomic commit
        let (base_url, ops) = self.build_commit_ops_with_binary_opts(id, meta, meta.get("binary_file_overrides").or_else(|| opts.get("binary_file_overrides")))?;
        if ops.is_empty() {
            return Err("没有需要提交的已勾选变更".into());
        }

        if !opts.get("skip_preflight").and_then(|v| v.as_bool()).unwrap_or(false) {
            // Preflight: run full server-side transaction and abort_edit to validate permissions & conflicts cleanly
            self.engine
                .commit_ops(&base_url, ops.clone(), msg, true)
                .map_err(|e| format!("服务端预演未通过（已自动回滚，未提交）：{}", e))?;
            return self.engine.commit_ops_preflighted(&base_url, ops, msg, false);
        }
        self.engine.commit_ops(&base_url, ops, msg, false)
    }
}
