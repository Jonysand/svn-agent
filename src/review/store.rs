use crate::engine::SvnEngine;
use crate::ffi::{diff_strings, wc_status, CommitOp};
use crate::review::diff::{
    build_diff_model, bytes_to_text, count_conflict_marker_lines, has_conflict_markers, is_probably_binary, props_diff_from_maps,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

pub fn now_iso_local() -> String {
    // RFC3339-like local-ish UTC stamp for sorting/labels (UI converts epoch)
    let secs = now_secs();
    let days = secs.div_euclid(86400);
    let sod = secs.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        y,
        m,
        d,
        sod / 3600,
        (sod % 3600) / 60,
        sod % 60
    )
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m as i64, d as i64)
}

pub fn gen_random_hex(n_bytes: usize) -> String {
    let mut buf = vec![0u8; n_bytes.max(1)];
    let _ = getrandom::getrandom(&mut buf);
    let mut s = String::with_capacity(buf.len() * 2);
    for b in &buf {
        s.push_str(&format!("{:02x}", b));
    }
    s
}

pub struct ReviewStore {
    pub root: PathBuf,
    pub engine: Arc<SvnEngine>,
    locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
}

#[derive(Clone, Debug)]
pub struct FileDraft {
    pub path: String,
    pub url: String,
    pub local_path: String,
    pub is_dir: bool,
    pub change_hint: String,
    pub old_bytes: Option<Vec<u8>>,
    pub new_bytes: Option<Vec<u8>>,
    pub base_rev: i64,
    pub remote_changed_rev: i64,
    pub conflicted: bool,
    pub src_path: String,
    pub src_rev: i64,
    pub prop_changes: Vec<Value>,
    pub comment: String,
    pub binary_meta: Option<Value>,
}

impl Default for FileDraft {
    fn default() -> Self {
        Self {
            path: String::new(), url: String::new(), local_path: String::new(), is_dir: false,
            change_hint: String::new(), old_bytes: None, new_bytes: None, base_rev: -1, remote_changed_rev: -1,
            conflicted: false, src_path: String::new(), src_rev: -1, prop_changes: Vec::new(), comment: String::new(),
            binary_meta: None,
        }
    }
}

impl ReviewStore {
    pub fn new(engine: Arc<SvnEngine>) -> Self {
        let root = engine.cache.data_dir.join("reviews");
        let _ = std::fs::create_dir_all(&root);
        Self { root, engine, locks: Mutex::new(HashMap::new()) }
    }

    pub fn reviews_dir(&self) -> PathBuf {
        self.root.clone()
    }

    fn review_dir(&self, id: &str) -> PathBuf {
        self.root.join(sanitize_id(id))
    }

    fn meta_path(&self, id: &str) -> PathBuf {
        self.review_dir(id).join("review.json")
    }

    fn blobs_dir(&self, id: &str) -> PathBuf {
        self.review_dir(id).join("blobs")
    }

    fn lock_for(&self, id: &str) -> Arc<Mutex<()>> {
        let mut m = self.locks.lock().unwrap();
        if m.len() > 256 {
            m.clear();
        }
        m.entry(id.to_string()).or_insert_with(|| Arc::new(Mutex::new(()))).clone()
    }

    pub fn save_blob(&self, id: &str, data: &[u8]) -> String {
        let key = format!("{:x}", sha1::Sha1::digest(data));
        let dir = self.blobs_dir(id);
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join(format!("{}.bin", key));
        if !p.exists() {
            let tmp = dir.join(format!("{}.tmp{}", key, std::process::id()));
            if std::fs::write(&tmp, data).is_ok() {
                let _ = std::fs::rename(&tmp, &p);
            }
        }
        key
    }

    pub fn load_blob(&self, id: &str, key: &str) -> Option<Vec<u8>> {
        if !key.chars().all(|c| c.is_ascii_hexdigit()) || key.len() > 64 {
            return None;
        }
        std::fs::read(self.blobs_dir(id).join(format!("{}.bin", key))).ok()
    }

    pub fn save_meta(&self, meta: &Value) -> Result<(), String> {
        let id = meta.get("id").and_then(|v| v.as_str()).ok_or("review meta missing id")?;
        let dir = self.review_dir(id);
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let p = self.meta_path(id);
        let tmp = dir.join(format!("review.json.tmp{}", std::process::id()));
        let bytes = serde_json::to_vec_pretty(meta).map_err(|e| e.to_string())?;
        std::fs::write(&tmp, &bytes).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &p).map_err(|e| format!("rename review meta failed: {}", e))?;
        Ok(())
    }

    pub fn get_meta(&self, id: &str) -> Result<Value, String> {
        let p = self.meta_path(id);
        let s = std::fs::read_to_string(&p).map_err(|_| format!("审阅单不存在或已被删除: {}", id))?;
        serde_json::from_str(&s).map_err(|e| format!("review meta corrupt: {}", e))
    }

    pub fn list_reviews(&self, limit: usize, state_filter: Option<&str>) -> Vec<Value> {
        let mut out = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&self.root) {
            for ent in rd.flatten() {
                let p = ent.path().join("review.json");
                if let Ok(s) = std::fs::read_to_string(&p) {
                    if let Ok(m) = serde_json::from_str::<Value>(&s) {
                        if let Some(want) = state_filter {
                            if !want.is_empty() && m.get("state").and_then(|v| v.as_str()) != Some(want) {
                                continue;
                            }
                        }
                        out.push(summary_of_meta(&m));
                    }
                }
            }
        }
        out.sort_by(|a, b| {
            let ta = a.get("updated_at").and_then(|v| v.as_i64()).unwrap_or(0);
            let tb = b.get("updated_at").and_then(|v| v.as_i64()).unwrap_or(0);
            tb.cmp(&ta)
        });
        out.truncate(limit.clamp(1, 500));
        out
    }

    pub fn next_id(&self) -> String {
        format!("rv-{}-{}", now_iso_local()[2..10].replace('-', ""), gen_random_hex(3))
    }

    pub fn open_browser_url(&self, id: &str) -> String {
        // Pure string construction: returns the self-contained HTML review bundle file:// URL.
        crate::review::review_html_file_url(self, id)
    }

    pub fn get_full_review(&self, id: &str, include_text: bool, only_file: Option<&str>) -> Result<Value, String> {
        let mut meta = self.get_meta(id)?;
        let files = meta.get("files").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let mut out_files = Vec::new();
        let mut totals_add = 0usize;
        let mut totals_del = 0usize;
        for f in files {
            let fid = f.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if let Some(want) = only_file {
                if want != fid {
                    continue;
                }
            }
            out_files.push(self.materialize_file(id, &f, include_text || only_file.is_some(), &mut totals_add, &mut totals_del));
        }
        meta["files"] = json!(out_files.clone());
        meta["files_view"] = json!(out_files);
        meta["total_additions"] = json!(totals_add);
        meta["total_deletions"] = json!(totals_del);
        meta["summary"] = compute_review_summary(&meta);
        meta["review_url"] = json!(self.open_browser_url(id));
        meta["review_html_path"] = meta.get("bundle_file_path").cloned().unwrap_or(Value::Null);
        meta["message_rule"] = crate::config::message_rule_json(&self.engine.config);
        Ok(meta)
    }

    pub fn materialize_file(&self, review_id: &str, fmeta: &Value, with_text: bool, total_add: &mut usize, total_del: &mut usize) -> Value {
        let mut f = fmeta.clone();
        let old_key = f.get("old_blob").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let new_key = f.get("new_blob").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let binary = f.get("binary").and_then(|v| v.as_bool()).unwrap_or(false);
        let old_bytes = if old_key.is_empty() { Vec::new() } else { self.load_blob(review_id, &old_key).unwrap_or_default() };
        let new_bytes = if new_key.is_empty() { Vec::new() } else { self.load_blob(review_id, &new_key).unwrap_or_default() };
        if binary {
            let (oa, od) = (0usize, 0usize);
            *total_add += oa;
            *total_del += od;
            f["hunks"] = json!([]);
            f["diff_text"] = json!("Binary file changed (cannot display text diff)");
        } else {
            let rel = f.get("path").and_then(|v| v.as_str()).unwrap_or("file");
            let change = f.get("change").and_then(|v| v.as_str()).unwrap_or("modified");
            let la = match change {
                "added" => format!("a/{} (nonexistent)", rel),
                "deleted" => format!("a/{}", rel),
                _ => format!("a/{}", rel),
            };
            let lb = match change {
                "added" => format!("b/{}", rel),
                "deleted" => format!("b/{} (deleted)", rel),
                _ => format!("b/{}", rel),
            };
            let diff_text = diff_strings(&old_bytes, &new_bytes, &la, &lb).unwrap_or_default();
            let (hunks, st, _) = build_diff_model(&diff_text);
            *total_add += st.additions;
            *total_del += st.deletions;
            f["additions"] = json!(st.additions);
            f["deletions"] = json!(st.deletions);
            if with_text {
                f["old_text"] = json!(bytes_to_text(&old_bytes));
                f["new_text"] = json!(bytes_to_text(&new_bytes));
                f["hunks"] = json!(hunks);
            } else {
                f["old_text"] = Value::Null;
                f["new_text"] = Value::Null;
                f["hunks"] = json!([]);
            }
            f["diff_preview"] = json!(diff_text.chars().take(400).collect::<String>());
        }
        f
    }

    pub fn file_texts(&self, review_id: &str, file_id: &str) -> Result<(Value, Vec<u8>, Vec<u8>), String> {
        let meta = self.get_meta(review_id)?;
        let files = meta.get("files").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let f = files
            .into_iter()
            .find(|x| x.get("id").and_then(|v| v.as_str()) == Some(file_id))
            .ok_or_else(|| format!("file '{}' not in review {}", file_id, review_id))?;
        let old_key = f.get("old_blob").and_then(|v| v.as_str()).unwrap_or("");
        let new_key = f.get("new_blob").and_then(|v| v.as_str()).unwrap_or("");
        let ob = if old_key.is_empty() { Vec::new() } else { self.load_blob(review_id, old_key).unwrap_or_default() };
        let nb = if new_key.is_empty() { Vec::new() } else { self.load_blob(review_id, new_key).unwrap_or_default() };
        Ok((f, ob, nb))
    }

    pub fn create_from_drafts(&self, spec: &Value, drafts: Vec<FileDraft>, extra_meta: Value) -> Result<Value, String> {
        let id = spec.get("review_id").and_then(|v| v.as_str()).map(|s| s.to_string()).unwrap_or_else(|| self.next_id());
        let title = spec.get("title").and_then(|v| v.as_str()).unwrap_or("未命名审阅单").to_string();
        let raw_message = spec.get("message").and_then(|v| v.as_str()).map(|s| s.to_string()).unwrap_or_else(|| crate::tools::default_message(&self.engine, "change"));
        crate::log_guard::validate_log_text(&raw_message)?;
        let message = crate::log_guard::normalize_log_newlines(&raw_message);
        let kind = spec.get("kind").and_then(|v| v.as_str()).unwrap_or("remote_ops").to_string();
        let base_url = spec.get("base_url").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let now = now_secs();

        let mut files_meta = Vec::new();
        let mut add_sum = 0usize;
        let mut del_sum = 0usize;
        let mut has_conflict = false;
        for (idx, d) in drafts.into_iter().enumerate() {
            let fid = format!("f{}", idx + 1);
            let old_none = d.old_bytes.is_none();
            let new_some = d.new_bytes.is_some();
            let old_bytes = d.old_bytes.unwrap_or_default();
            let new_bytes = d.new_bytes.unwrap_or_default();
            let binary = is_probably_binary(&old_bytes) || is_probably_binary(&new_bytes);
            let binary_from_hint = d.binary_meta.as_ref().and_then(|m| m.get("is_binary").and_then(|v| v.as_bool())).unwrap_or(false);
            let binary = binary || binary_from_hint;
            let (change, adds, dels) = if binary {
                if !d.change_hint.is_empty() {
                    (d.change_hint.clone(), 0, 0)
                } else {
                    (if old_none { "added" } else { "modified" }.to_string(), 0, 0)
                }
            } else {
                let la = format!("a/{}", d.path);
                let lb = format!("b/{}", d.path);
                let dt = diff_strings(&old_bytes, &new_bytes, &la, &lb).unwrap_or_default();
                let (_, st, _) = build_diff_model(&dt);
                let ch = if !d.change_hint.is_empty() {
                    d.change_hint.clone()
                } else if old_none && new_some {
                    "added".to_string()
                } else if !old_none && !new_some {
                    "deleted".to_string()
                } else if old_bytes == new_bytes && !d.prop_changes.is_empty() {
                    "props".to_string()
                } else {
                    "modified".to_string()
                };
                (ch, st.additions, st.deletions)
            };
            let text_for_conflict = bytes_to_text(&new_bytes);
            let conflicted = d.conflicted || (!binary && has_conflict_markers(&text_for_conflict) && kind != "wc_local_manual");
            if conflicted {
                has_conflict = true;
            }
            let (old_key, new_key, bin_meta_fields, old_sz_override, new_sz_override): (String, String, Value, Option<i64>, Option<i64>) = if binary {
                let mut ob_md5 = if old_none { String::new() } else { md5_hex_of(&old_bytes) };
                let mut nb_md5 = if new_some { md5_hex_of(&new_bytes) } else { String::new() };
                let mut src_u = if !d.src_path.is_empty() { d.src_path.clone() } else { d.url.clone() };
                let mut src_r = d.src_rev;
                let mut osz = if old_none { 0 } else { old_bytes.len() as i64 };
                let mut nsz = if new_some { new_bytes.len() as i64 } else { 0 };
                if let Some(hm) = &d.binary_meta {
                    if let Some(s) = hm.get("old_md5").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) { ob_md5 = s.to_lowercase(); }
                    if let Some(s) = hm.get("new_md5").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) { nb_md5 = s.to_lowercase(); }
                    if let Some(s) = hm.get("source_url").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) { src_u = s.to_string(); }
                    if let Some(r) = hm.get("source_rev").and_then(|v| v.as_i64()).filter(|r| *r >= 0) { src_r = r; }
                    if let Some(n) = hm.get("old_size").and_then(|v| v.as_i64()) { osz = n; }
                    if let Some(n) = hm.get("new_size").and_then(|v| v.as_i64()) { nsz = n; }
                }
                // Store binary bytes ONLY in global MD5-addressed CAS (never in review blobs or HTML).
                // Cross-session commits on this machine hit CAS with 0 network; other machines fetch source_url@rev.
                if !old_bytes.is_empty() {
                    self.engine.cache.put_blob_with_key(&ob_md5, &old_bytes);
                }
                if new_some {
                    self.engine.cache.put_blob_with_key(&nb_md5, &new_bytes);
                }
                (String::new(), String::new(), json!({
                    "old_md5": ob_md5,
                    "new_md5": nb_md5,
                    "source_url": src_u,
                    "source_rev": src_r,
                    "binary_meta_only": true,
                }), Some(osz), Some(nsz))
            } else {
                (if !old_none { self.save_blob(&id, &old_bytes) } else { String::new() },
                 if new_some { self.save_blob(&id, &new_bytes) } else { String::new() },
                 json!({}), None, None)
            };
            add_sum += adds;
            del_sum += dels;
            let mut fm = json!({
                "id": fid,
                "path": d.path,
                "url": d.url,
                "local_path": d.local_path,
                "is_dir": d.is_dir,
                "change": change,
                "binary": binary,
                "included": true,
                "reviewed": false,
                "conflicted": conflicted,
                "base_rev": d.base_rev,
                "remote_changed_rev": d.remote_changed_rev,
                "old_size": old_sz_override.unwrap_or(old_bytes.len() as i64),
                "new_size": new_sz_override.unwrap_or(new_bytes.len() as i64),
                "old_blob": old_key,
                "new_blob": new_key,
                "src_path": d.src_path,
                "src_rev": d.src_rev,
                "prop_changes": d.prop_changes,
                "comments": [],
                "comment": d.comment,
                "additions": adds,
                "deletions": dels,
            });
            if binary {
                for (k, v) in bin_meta_fields.as_object().into_iter().flat_map(|m| m.iter()) {
                    fm[k.as_str()] = v.clone();
                }
            }
            files_meta.push(fm);
        }

        let mut meta = json!({
            "id": id,
            "token_hint": "",
            "kind": kind,
            "title": title,
            "message": message,
            "base_url": base_url,
            "state": "pending",
            "iteration": 1,
            "created_at": now,
            "created_at_str": now_iso_local(),
            "updated_at": now,
            "approved_at": Value::Null,
            "approved_by": "",
            "review_note": "",
            "committed_at": Value::Null,
            "commit_result": Value::Null,
            "total_additions": add_sum,
            "total_deletions": del_sum,
            "has_conflicts": has_conflict,
            "files": files_meta,
            "extra": extra_meta,
            "checks": {
                "server_dry_run_ok": Value::Null,
                "server_dry_run_msg": "尚未运行服务端预演（点击「服务端预演」可在不写入 SVN 的前提下验证权限与冲突）",
                "checked_at": Value::Null,
            },
        });
        if let Some(obj) = extra_meta.as_object() {
            for k in ["dst_url", "src_url", "revs", "mode", "wc_path", "branch_key", "mergeinfo_new_value", "mergeinfo_target"] {
                if let Some(v) = obj.get(k) {
                    meta[k] = v.clone();
                }
            }
        }
        self.save_meta(&meta)?;
        Ok(json!({
            "ok": true,
            "review_id": id,
            "state": "pending",
            "files_count": meta.get("files").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0),
            "total_additions": add_sum,
            "total_deletions": del_sum,
            "has_conflicts": has_conflict,
            "review_url": self.open_browser_url(&id),
            "next_step": "审阅产物为精简 diff 自包含 HTML（review_html_path，file:// 离线可开）。请把 review_html_path 发给用户审阅 diff；用户在对话中确认提交后，由 Agent 调用 svn_review_commit(review_file=..., approve_first=true) 提交。",
        }))
    }


    pub fn refresh_stats_for_files(&self, id: &str, meta: &mut Value) {
        let mut files = meta.get("files").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let mut ta = 0usize;
        let mut td = 0usize;
        for f in files.iter_mut() {
            let binary = f.get("binary").and_then(|v| v.as_bool()).unwrap_or(false);
            if binary {
                f["additions"] = json!(0);
                f["deletions"] = json!(0);
                continue;
            }
            let nk = f.get("new_blob").and_then(|v| v.as_str()).unwrap_or("");
            let ok = f.get("old_blob").and_then(|v| v.as_str()).unwrap_or("");
            let nb = if nk.is_empty() { Vec::new() } else { self.load_blob(id, nk).unwrap_or_default() };
            let ob = if ok.is_empty() { Vec::new() } else { self.load_blob(id, ok).unwrap_or_default() };
            if !nk.is_empty() || nb.is_empty() {
                let rel = f.get("path").and_then(|v| v.as_str()).unwrap_or("file").to_string();
                let ch = f.get("change").and_then(|v| v.as_str()).unwrap_or("modified");
                let la = format!("a/{}", rel);
                let lb = if ch == "deleted" { format!("b/{} (deleted)", rel) } else { format!("b/{}", rel) };
                let dt = diff_strings(&ob, &nb, &la, &lb).unwrap_or_default();
                let (_, st, _) = build_diff_model(&dt);
                f["additions"] = json!(st.additions);
                f["deletions"] = json!(st.deletions);
                ta += st.additions;
                td += st.deletions;
            }
        }
        meta["files"] = json!(files);
        meta["total_additions"] = json!(ta);
        meta["total_deletions"] = json!(td);
    }

    /// Resolve exact binary bytes for a binary file entry at commit/preflight time.
    /// Never relies on HTML-embedded binary payloads. Priority:
    ///   1. Explicit local file override (`binary_file_overrides` keyed by file path or file id);
    ///   2. Global CAS cache by `new_md5` (zero network on same machine);
    ///   3. `source_url` at exact `source_rev` fetched over RA, then verified by MD5 (`new_md5`).
    pub fn resolve_binary_bytes_for_file(&self, id: &str, f: &Value, binary_overrides: Option<&Value>) -> Result<(Vec<u8>, String), String> {
        let rel = f.get("path").and_then(|v| v.as_str()).unwrap_or("");
        let fid = f.get("id").and_then(|v| v.as_str()).unwrap_or("");
        let change = f.get("change").and_then(|v| v.as_str()).unwrap_or("modified");
        if change == "deleted" {
            return Ok((Vec::new(), "deleted".into()));
        }
        let want_md5 = f.get("new_md5").and_then(|v| v.as_str()).unwrap_or("").to_lowercase();
        let want_size = f.get("new_size").and_then(|v| v.as_i64()).unwrap_or(-1);

        if let Some(ov) = binary_overrides {
            let local_p = ov.get(rel).or_else(|| ov.get(fid)).and_then(|v| v.as_str()).filter(|s| !s.is_empty());
            if let Some(lp) = local_p {
                let b = std::fs::read(lp).map_err(|e| format!("读取二进制覆盖文件 '{}' 失败: {}", lp, e))?;
                // If explicit override provided, user intentionally replaces binary: verify size only if caller didn't supply a different file? Allow different bytes, cache by its md5.
                let _ = want_md5;
                return Ok((b, format!("local_file:{}", lp)));
            }
        }

        // Legacy / text-edited blob still present?
        let nk = f.get("new_blob").and_then(|v| v.as_str()).unwrap_or("");
        if !nk.is_empty() {
            if let Some(b) = self.load_blob(id, nk) {
                return Ok((b, "review_blob".into()));
            }
        }

        if !want_md5.is_empty() {
            if let Some(b) = self.engine.cache.get_blob(&want_md5) {
                if md5_hex_of(&b) == want_md5 {
                    return Ok((b, "cas_md5_cache".into()));
                }
            }
        }

        let src_url = f.get("source_url").and_then(|v| v.as_str()).unwrap_or("").to_string();
        if !src_url.is_empty() {
            let src_rev = f.get("source_rev").and_then(|v| v.as_i64()).unwrap_or(-1);
            let (b, _eff_rev, _m, _src) = self.engine.cat(&src_url, if src_rev >= 0 { src_rev } else { -1 })
                .map_err(|e| format!("拉取二进制源 '{}' (r{}) 失败: {}", src_url, src_rev, e))?;
            if want_size >= 0 && b.len() as i64 != want_size {
                return Err(format!(
                    "二进制大小与审阅标记不一致，已安全中止提交：期望 {} 字节，源 '{}' 实际 {} 字节",
                    want_size, src_url, b.len()
                ));
            }
            let got_md5 = md5_hex_of(&b);
            if !want_md5.is_empty() && got_md5 != want_md5 {
                return Err(format!(
                    "二进制 MD5 与审阅标记不一致，已安全中止提交：期望 {}，实际 {}（源 {} r{}）",
                    want_md5, got_md5, src_url, src_rev
                ));
            }
            self.engine.cache.put_blob_with_key(&got_md5, &b);
            return Ok((b, format!("remote_src:{}@r{}", src_url, src_rev)));
        }

        Err(format!(
            "无法定位文件 '{}' 的二进制内容：HTML 未内嵌二进制字节，本机 CAS 未命中，且未提供 source_url。请给 Agent 提供本地二进制文件路径并通过 binary_file_overrides 指定。",
            rel
        ))
    }

    pub fn update_file_content(&self, id: &str, file_id: &str, new_text: &str, new_base64: Option<&str>, mark_resolved: bool) -> Result<Value, String> {
        let lk = self.lock_for(id);
        let _g = lk.lock().unwrap();
        let mut meta = self.get_meta(id)?;
        if !is_editable_state(&meta) {
            return Err(format!("审阅单当前状态为 '{}'，已不可编辑文件内容", state_str(&meta)));
        }
        let bytes = if let Some(b64) = new_base64 {
            use base64::Engine;
            base64::engine::general_purpose::STANDARD.decode(b64).map_err(|e| format!("bad base64: {}", e))?
        } else {
            new_text.as_bytes().to_vec()
        };
        let new_key = self.save_blob(id, &bytes);
        let mut files = meta.get("files").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let mut found = false;
        for f in files.iter_mut() {
            if f.get("id").and_then(|v| v.as_str()) == Some(file_id) {
                found = true;
                f["new_blob"] = json!(new_key);
                f["new_size"] = json!(bytes.len());
                f["binary"] = json!(is_probably_binary(&bytes));
                let still_markers = has_conflict_markers(&bytes_to_text(&bytes));
                let was_conf = f.get("conflicted").and_then(|v| v.as_bool()).unwrap_or(false);
                if still_markers {
                    f["conflicted"] = json!(true);
                } else if was_conf || mark_resolved {
                    f["conflicted"] = json!(false);
                    f["resolved_by_user"] = json!(true);
                }
                f["reviewed"] = json!(true);
                if mark_resolved {
                    if let Some(lp) = sparse_local_path(&meta, f) {
                        std::fs::write(&lp, &bytes).map_err(|e| format!("写回稀疏工作副本 {:?} 失败: {}", lp, e))?;
                        if !still_markers && f.get("resolved_by_user").and_then(|v| v.as_bool()).unwrap_or(false) {
                            let _ = crate::ffi::wc_resolve_paths(&self.engine.ctx, &[lp], "working");
                        }
                    }
                }
            }
        }
        if !found {
            return Err(format!("file '{}' not found in review {}", file_id, id));
        }
        meta["files"] = json!(files);
        self.refresh_stats_for_files(id, &mut meta);
        recompute_flags(&mut meta);
        bump_pending_iteration(&mut meta);
        self.save_meta(&meta)?;
        Ok(json!({"ok": true, "review_id": id, "iteration": meta["iteration"], "has_conflicts": meta["has_conflicts"]}))
    }


    pub fn rebuild_in_place(&self, old_id: &str, mut fresh_created: Value) -> Result<Value, String> {
        let lk = self.lock_for(old_id);
        let _g = lk.lock().unwrap();
        let old_meta = self.get_meta(old_id)?;
        if state_str(&old_meta) == "committed" || state_str(&old_meta) == "committing" {
            return Err("审阅单已提交，不能原地覆盖修改".into());
        }
        let new_id = fresh_created.get("review_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
        if new_id.is_empty() {
            return Err("rebuild produced no review_id".into());
        }
        if new_id == old_id {
            return Ok(fresh_created);
        }
        let new_meta = self.get_meta(&new_id)?;
        let old_files = old_meta.get("files").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let mut new_files = new_meta.get("files").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        for nf in new_files.iter_mut() {
            if let Some(path) = nf.get("path").and_then(|v| v.as_str()) {
                if let Some(of) = old_files.iter().find(|f| f.get("path").and_then(|v| v.as_str()) == Some(path)) {
                    let same_blob = of.get("new_blob") == nf.get("new_blob");
                    let old_comments = of.get("comments").cloned().unwrap_or(json!([]));
                    nf["comments"] = old_comments;
                    nf["reviewed"] = json!(same_blob && of.get("reviewed").and_then(|v| v.as_bool()).unwrap_or(false));
                    let old_inc = of.get("included").and_then(|v| v.as_bool()).unwrap_or(true);
                    nf["included"] = json!(old_inc);
                }
            }
        }
        let old_blobs = self.blobs_dir(old_id);
        let _ = std::fs::create_dir_all(&old_blobs);
        let new_blobs = self.blobs_dir(&new_id);
        if let Ok(rd) = std::fs::read_dir(&new_blobs) {
            for e in rd.flatten() {
                let dst = old_blobs.join(e.file_name());
                if !dst.exists() {
                    let _ = std::fs::copy(e.path(), &dst);
                }
            }
        }
        let tmp_dir = self.review_dir(&new_id);
        let _ = std::fs::remove_dir_all(&tmp_dir);

        let it = old_meta.get("iteration").and_then(|v| v.as_i64()).unwrap_or(1) + 1;
        let mut merged = old_meta.clone();
        merged["files"] = json!(new_files);
        merged["state"] = json!("pending");
        merged["iteration"] = json!(it);
        merged["updated_at"] = json!(now_secs());
        merged["approved_at"] = Value::Null;
        merged["approved_by"] = json!("");
        merged["approved_fingerprint"] = Value::Null;
        merged["commit_error"] = Value::Null;
        merged["checks"]["server_dry_run_ok"] = Value::Null;
        merged["checks"]["server_dry_run_msg"] = json!("代码已根据审阅意见更新（第 " .to_string() + &it.to_string() + " 轮），请重新审阅");
        if let Some(extra) = new_meta.get("extra") {
            merged["extra"] = extra.clone();
        }
        if let Some(spec) = new_meta.get("rebuild_spec") {
            merged["rebuild_spec"] = spec.clone();
        }
        if old_meta.get("bundle_file_path").and_then(|v| v.as_str()).map(|s| !s.is_empty()).unwrap_or(false) {
            merged["bundle_file_path"] = old_meta.get("bundle_file_path").cloned().unwrap_or(Value::Null);
        }
        for k in ["dst_url", "src_url", "revs", "mode", "wc_path"] {
            if let Some(v) = new_meta.get(k) {
                merged[k] = v.clone();
            }
        }
        self.refresh_stats_for_files(old_id, &mut merged);
        recompute_flags(&mut merged);
        self.save_meta(&merged)?;
        fresh_created["review_id"] = json!(old_id);
        fresh_created["iteration"] = json!(it);
        fresh_created["rebuilt_in_place"] = json!(true);
        fresh_created["state"] = json!("pending");
        if let Some(obj) = fresh_created.as_object_mut() {
            obj.insert("review_url".into(), json!(self.open_browser_url(old_id)));
        }
        Ok(fresh_created)
    }

    pub fn apply_client_patch(&self, id: &str, patch: &Value) -> Result<Value, String> {
        let lk = self.lock_for(id);
        let _g = lk.lock().unwrap();
        let mut meta = self.get_meta(id)?;
        let cur_state = state_str(&meta).to_string();
        let is_pending = cur_state == "pending";

        if let Some(m) = patch.get("message").and_then(|v| v.as_str()) {
            crate::log_guard::validate_log_text(m)?;
            meta["message"] = json!(crate::log_guard::normalize_log_newlines(m));
        }
        if let Some(t) = patch.get("title").and_then(|v| v.as_str()) {
            if is_pending {
                meta["title"] = json!(t);
            }
        }
        if let Some(rn) = patch.get("review_note").and_then(|v| v.as_str()) {
            meta["review_note"] = json!(rn);
        }
        if let Some(bov) = patch.get("binary_file_overrides") {
            meta["binary_file_overrides"] = bov.clone();
        }
        if let Some(inc) = patch.get("included_files").and_then(|v| v.as_array()) {
            if is_pending {
                let want: std::collections::HashSet<&str> = inc.iter().filter_map(|v| v.as_str()).collect();
                if let Some(files) = meta.get("files").and_then(|v| v.as_array()) {
                    let mut new_files = files.clone();
                    for f in new_files.iter_mut() {
                        let fid = f.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
                        let fpath = f.get("path").and_then(|v| v.as_str()).unwrap_or("");
                        f["included"] = json!(want.contains(fid.as_str()) || want.contains(fpath));
                    }
                    meta["files"] = json!(new_files);
                }
            }
        }
        if let Some(reviews) = patch.get("reviewed_files").and_then(|v| v.as_array()) {
            if let Some(files) = meta.get("files").and_then(|v| v.as_array()).cloned() {
                let mut new_files = files;
                for f in new_files.iter_mut() {
                    let fid = f.get("id").and_then(|v| v.as_str()).unwrap_or("");
                    if reviews.iter().any(|r| r.as_str() == Some(fid)) {
                        f["reviewed"] = json!(true);
                    }
                }
                meta["files"] = json!(new_files);
            }
        }
        if let Some(file_edits) = patch.get("file_edits").and_then(|v| v.as_array()) {
            if is_pending {
                let mut files = meta.get("files").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                let mut wc_writes: Vec<(PathBuf, Vec<u8>, bool, bool)> = Vec::new();
                for fe in file_edits {
                    let fid = fe.get("id").and_then(|v| v.as_str()).unwrap_or("");
                    for f in files.iter_mut() {
                        if f.get("id").and_then(|v| v.as_str()) != Some(fid) {
                            continue;
                        }
                        if let Some(incl) = fe.get("included").and_then(|v| v.as_bool()) {
                            f["included"] = json!(incl);
                        }
                        if let Some(rv) = fe.get("reviewed").and_then(|v| v.as_bool()) {
                            f["reviewed"] = json!(rv);
                        }
                        if let Some(t) = fe.get("content").and_then(|v| v.as_str()) {
                            let bytes = t.as_bytes().to_vec();
                            let key = self.save_blob(id, &bytes);
                            f["new_blob"] = json!(key);
                            f["new_size"] = json!(bytes.len());
                            f["binary"] = json!(is_probably_binary(&bytes));
                            let still_markers = has_conflict_markers(t);
                            let was_conf = f.get("conflicted").and_then(|v| v.as_bool()).unwrap_or(false);
                            if still_markers {
                                f["conflicted"] = json!(true);
                            } else if was_conf {
                                f["conflicted"] = json!(false);
                                f["resolved_by_user"] = json!(true);
                            }
                            if !still_markers
                                && f.get("comment").and_then(|v| v.as_str()).unwrap_or("").starts_with("【冲突·")
                            {
                                f["comment"] = json!("已解决合并冲突（冲突标记已清除，仅保留审阅后的最终内容）");
                            }
                            f["reviewed"] = json!(true);
                            if state_str(&meta) == "pending" {
                                if let Some(lp) = sparse_local_path(&meta, f) {
                                    let was_conf = f.get("resolved_by_user").and_then(|v| v.as_bool()).unwrap_or(false);
                                    wc_writes.push((lp, bytes.clone(), still_markers, was_conf));
                                }
                            }
                        }
                    }
                }
                for (lp, bytes, still_markers, was_conf) in wc_writes {
                    if !lp.starts_with(&self.engine.sparse_wc_root) {
                        return Err("拒绝写入非工具稀疏工作副本目录".into());
                    }
                    std::fs::write(&lp, &bytes).map_err(|e| format!("写回稀疏工作副本 {:?} 失败: {}", lp, e))?;
                    if !still_markers && was_conf {
                        crate::ffi::wc_resolve_paths(&self.engine.ctx, &[lp], "working")?;
                    }
                }
                meta["files"] = json!(files);
            }
        }
        if let Some(comments) = patch.get("comments").and_then(|v| v.as_array()) {
            if let Some(files) = meta.get("files").and_then(|v| v.as_array()).cloned() {
                let mut new_files = files;
                for c in comments {
                    let fid = c.get("file_id").and_then(|v| v.as_str()).unwrap_or("");
                    for f in new_files.iter_mut() {
                        if f.get("id").and_then(|v| v.as_str()) == Some(fid) {
                            if c.get("delete_index").is_some() {
                                let idx = c.get("delete_index").and_then(|v| v.as_u64()).unwrap_or(999999) as usize;
                                if let Some(arr) = f.get("comments").and_then(|v| v.as_array()).cloned() {
                                    let mut arr2 = arr;
                                    if idx < arr2.len() {
                                        arr2.remove(idx);
                                    }
                                    f["comments"] = json!(arr2);
                                }
                            } else if let Some(txt) = c.get("text").and_then(|v| v.as_str()) {
                                let mut arr = f.get("comments").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                                arr.push(json!({
                                    "file_id": fid,
                                    "side": c.get("side").and_then(|v| v.as_str()).unwrap_or("new"),
                                    "line": c.get("line").and_then(|v| v.as_u64()).unwrap_or(0),
                                    "text": txt,
                                    "author": c.get("author").and_then(|v| v.as_str()).unwrap_or("reviewer"),
                                    "created_at": now_secs(),
                                }));
                                f["comments"] = json!(arr);
                            }
                        }
                    }
                }
                meta["files"] = json!(new_files);
            }
        }

        if let Some(action) = patch.get("action").and_then(|v| v.as_str()) {
            match action {
                "approve" => {
                    if meta.get("readonly").and_then(|v| v.as_bool()).unwrap_or(false)
                        || crate::review::is_readonly_kind(meta.get("kind").and_then(|v| v.as_str()).unwrap_or(""))
                    {
                        return Err("这是只读对比审阅单（branch_compare），不会提交到 SVN，无需「批准」；您可以直接添加行内评论、标记已阅，或点击「复制审阅结论给 Agent」。".into());
                    }
                    if cur_state != "pending" && cur_state != "rejected" && cur_state != "approved" {
                        return Err(format!("当前状态 {} 不能批准", cur_state));
                    }
                    recompute_flags(&mut meta);
                    let blockers = approval_blockers(&meta, patch, &self.engine.config);
                    if !blockers.is_empty() {
                        return Err(format!("无法批准：{}", blockers.join("；")));
                    }
                    let fp = self.review_content_fingerprint(id, &meta);
                    meta["state"] = json!("approved");
                    meta["approved_at"] = json!(now_secs());
                    meta["approved_by"] = json!(patch.get("by").and_then(|v| v.as_str()).unwrap_or("human"));
                    meta["approved_fingerprint"] = json!(fp);
                }
                "reject" => {
                    if cur_state != "pending" {
                        return Err("只有待审状态的审阅单可以驳回".into());
                    }
                    meta["state"] = json!("rejected");
                    meta["review_note"] = json!(patch.get("review_note").and_then(|v| v.as_str()).unwrap_or(""));
                }
                "reopen" => {
                    if cur_state == "committed" || cur_state == "committing" {
                        return Err("已提交或正在提交的审阅单不能重新打开".into());
                    }
                    meta["state"] = json!("pending");
                    meta["approved_at"] = Value::Null;
                }
                "discard" => {
                    if cur_state == "committed" || cur_state == "committing" {
                        return Err("已提交或正在提交的审阅单不能丢弃".into());
                    }
                    meta["state"] = json!("discarded");
                }
                _ => {}
            }
        }

        if is_pending && (patch.get("file_edits").is_some()) {
            self.refresh_stats_for_files(id, &mut meta);
            bump_pending_iteration(&mut meta);
        } else {
            meta["updated_at"] = json!(now_secs());
        }
        recompute_flags(&mut meta);
        self.save_meta(&meta)?;
        Ok(summary_of_meta(&meta))
    }
}

use sha1::Digest;

pub fn md5_hex_of(data: &[u8]) -> String {
    // MD5 via libsvn/ffi or pure Rust fallback. Use ffi helper below.
    crate::ffi::md5_hex(data)
}

fn sanitize_id(id: &str) -> String {
    id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').take(80).collect()
}

pub fn state_str(meta: &Value) -> &str {
    meta.get("state").and_then(|v| v.as_str()).unwrap_or("pending")
}

fn is_editable_state(meta: &Value) -> bool {
    matches!(state_str(meta), "pending" | "rejected")
}

fn bump_pending_iteration(meta: &mut Value) {
    let it = meta.get("iteration").and_then(|v| v.as_i64()).unwrap_or(1) + 1;
    meta["iteration"] = json!(it);
    meta["updated_at"] = json!(now_secs());
    // Edits invalidate previous server dry-run result
    meta["checks"]["server_dry_run_ok"] = Value::Null;
}

pub fn recompute_flags(meta: &mut Value) {
    let files = meta.get("files").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let mut has_conf = false;
    for f in &files {
        let included = f.get("included").and_then(|v| v.as_bool()).unwrap_or(true);
        let conf = f.get("conflicted").and_then(|v| v.as_bool()).unwrap_or(false);
        if included && conf {
            has_conf = true;
        }
    }
    meta["has_conflicts"] = json!(has_conf);
}

pub fn approval_blockers(meta: &Value, opts: &Value, cfg: &crate::config::AgentConfig) -> Vec<String> {
    let mut out = Vec::new();
    let files = meta.get("files").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let included: Vec<&Value> = files
        .iter()
        .filter(|f| f.get("included").and_then(|v| v.as_bool()).unwrap_or(true))
        .collect();
    if included.is_empty() {
        out.push("没有勾选任何要提交的文件".into());
    }
    let conf_cnt = included.iter().filter(|f| f.get("conflicted").and_then(|v| v.as_bool()).unwrap_or(false)).count();
    if conf_cnt > 0 {
        out.push(format!("还有 {} 个文件存在未解决的冲突（或冲突标记 <<<<<<<），请先在审阅界面编辑解决", conf_cnt));
    }
    let msg = meta.get("message").and_then(|v| v.as_str()).unwrap_or("");
    let allow_placeholder = opts.get("allow_placeholder_message").and_then(|v| v.as_bool()).unwrap_or(false);
    if let Err(e) = crate::config::validate_commit_message(cfg, msg, allow_placeholder) {
        out.push(e);
    }
    out
}

pub fn summary_of_meta(m: &Value) -> Value {
    let files = m.get("files").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let included = files.iter().filter(|f| f.get("included").and_then(|v| v.as_bool()).unwrap_or(true)).count();
    let reviewed = files.iter().filter(|f| f.get("reviewed").and_then(|v| v.as_bool()).unwrap_or(false)).count();
    let comments_cnt: usize = files.iter().map(|f| f.get("comments").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0)).sum();
    json!({
        "id": m.get("id"),
        "title": m.get("title"),
        "kind": m.get("kind"),
        "review_html_path": m.get("bundle_file_path"),
        "readonly": m.get("readonly").and_then(|v| v.as_bool()).unwrap_or_else(|| crate::review::is_readonly_kind(m.get("kind").and_then(|v| v.as_str()).unwrap_or(""))),
        "state": m.get("state"),
        "message": m.get("message"),
        "base_url": m.get("base_url"),
        "dst_url": m.get("dst_url"),
        "created_at": m.get("created_at"),
        "updated_at": m.get("updated_at"),
        "created_at_str": m.get("created_at_str"),
        "iteration": m.get("iteration"),
        "files_count": files.len(),
        "included_count": included,
        "reviewed_count": reviewed,
        "comments_count": comments_cnt,
        "total_additions": m.get("total_additions"),
        "total_deletions": m.get("total_deletions"),
        "has_conflicts": m.get("has_conflicts"),
        "commit_result": m.get("commit_result"),
        "commit_revision": m.get("commit_result").and_then(|r| r.get("revision")).cloned().unwrap_or(Value::Null),
    })
}

pub fn compute_review_summary(m: &Value) -> Value {
    summary_of_meta(m)
}

fn sparse_local_path(meta: &Value, f: &Value) -> Option<PathBuf> {
    let kind = meta.get("kind").and_then(|v| v.as_str()).unwrap_or("");
    if kind != "sparse_wc_merge" {
        return None;
    }
    let wc = meta.get("wc_path").and_then(|v| v.as_str()).unwrap_or("");
    let rel = f.get("path").and_then(|v| v.as_str()).unwrap_or("");
    if wc.is_empty() || rel.is_empty() {
        return None;
    }
    Some(PathBuf::from(wc).join(rel))
}

