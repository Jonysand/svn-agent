pub mod builder;
pub mod bundle;
pub mod commit;
pub mod diff;
pub mod server;
pub mod store;

use crate::engine::SvnEngine;
use crate::review::store::ReviewStore;
use serde_json::{json, Value};
use std::sync::Arc;

pub fn ui_html() -> &'static str {
    static HTML: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    HTML.get_or_init(|| {
        let base = include_str!("ui.html");
        let bundle_js = include_str!("bundle_ui.js");
        // Guard against any literal </script> breaking the outer <script> element, and guard HTML comment openers.
        let safe_js = bundle_js.replace("</script", "<\\/script").replace("<!--", "<\\!--");
        base.replace("// __BUNDLE_UI_JS_PLACEHOLDER__", &safe_js)
    })
}

fn open_flag(args: &Value, default_val: bool) -> bool {
    args.get("open").or_else(|| args.get("open_browser")).and_then(|v| v.as_bool()).unwrap_or(default_val)
}

/// Accept either a filesystem path or a `file://` URL and return a local PathBuf.
pub fn local_path_from_input(raw: &str) -> std::path::PathBuf {
    let trimmed = raw.trim().trim_matches('"').trim_matches('\'');
    if let Some(rest) = trimmed.strip_prefix("file://") {
        let mut unc_host = false;
        let path_part = if let Some(after_localhost) = rest.strip_prefix("localhost/") {
            format!("/{}", after_localhost)
        } else if rest.starts_with('/') {
            rest.to_string()
        } else {
            // Non-local authority: file://server/share on Windows is a UNC path.
            unc_host = true;
            format!("//{}", rest)
        };
        let no_query = path_part.split(['?', '#']).next().unwrap_or(&path_part);
        let decoded = percent_encoding::percent_decode_str(no_query).decode_utf8_lossy();
        #[cfg(windows)]
        {
            let s = decoded.replace('/', "\\");
            if unc_host {
                return std::path::PathBuf::from(format!("\\\\{}", s.trim_start_matches('\\')));
            }
            let trimmed_s = s.trim_start_matches('\\');
            if trimmed_s.as_bytes().get(1) == Some(&b':') {
                return std::path::PathBuf::from(trimmed_s);
            }
            return std::path::PathBuf::from(s);
        }
        #[cfg(not(windows))]
        {
            let _ = unc_host;
            return std::path::PathBuf::from(decoded.into_owned());
        }
    }
    std::path::PathBuf::from(trimmed)
}

pub fn review_html_file_url(store: &ReviewStore, id: &str) -> String {
    let meta = store.get_meta(id).unwrap_or_else(|_| serde_json::json!({"id": id}));
    let p = bundle::default_html_path(store, &meta);
    path_to_file_url(&p)
}

pub fn path_to_file_url(p: &std::path::Path) -> String {
    const PATH_ENCODE_SET: &percent_encoding::AsciiSet = &percent_encoding::CONTROLS
        .add(b' ')
        .add(b'"')
        .add(b'%')
        .add(b'#')
        .add(b'<')
        .add(b'>')
        .add(b'?')
        .add(b'`')
        .add(b'{')
        .add(b'}');
    let canon = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    #[cfg(windows)]
    {
        let raw = canon.to_string_lossy().replace('\\', "/");
        let stripped = raw.strip_prefix("//?/").unwrap_or(&raw);
        if let Some(unc) = stripped.strip_prefix("//") {
            return format!("file://{}", percent_encoding::utf8_percent_encode(unc, PATH_ENCODE_SET));
        }
        format!("file:///{}", percent_encoding::utf8_percent_encode(stripped, PATH_ENCODE_SET))
    }
    #[cfg(not(windows))]
    {
        let raw = canon.to_string_lossy();
        format!("file://{}", percent_encoding::utf8_percent_encode(&raw, PATH_ENCODE_SET))
    }
}

pub fn open_review_view(store: &ReviewStore, id: &str, open_browser: bool) -> Result<Value, String> {
    let hp = match store.get_meta(id).ok()
        .and_then(|m| m.get("bundle_file_path").and_then(|v| v.as_str()).map(std::path::PathBuf::from))
        .filter(|p| p.is_file())
    {
        Some(p) => p,
        None => {
            let hi = bundle::export_review_bundle_html(store, id, None)?;
            let p = std::path::PathBuf::from(hi["review_html_path"].as_str().unwrap_or(""));
            if let Ok(mut m) = store.get_meta(id) {
                m["bundle_file_path"] = json!(p.to_string_lossy());
                let _ = store.save_meta(&m);
            }
            p
        }
    };
    let file_url = path_to_file_url(&hp);
    let opened = if open_browser { server::open_file_in_browser(&hp) } else { false };
    Ok(json!({
        "review_id": id,
        "review_url": file_url,
        "review_html_path": hp.to_string_lossy(),
        "file_url": file_url,
        "browser_opened": opened,
        "self_contained_html": true,
        "server_running": false,
    }))
}

pub fn post_process_review_created(store: &ReviewStore, res: Value, args: &Value) -> Result<Value, String> {
    let id = res.get("review_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let mut out = res;
    let mut is_ro = args.get("readonly").and_then(|v| v.as_bool()).unwrap_or(false);
    if let Ok(meta) = store.get_meta(&id) {
        is_ro = is_ro || meta.get("readonly").and_then(|v| v.as_bool()).unwrap_or(false)
            || is_readonly_kind(meta.get("kind").and_then(|v| v.as_str()).unwrap_or(""));
        if let Some(obj) = out.as_object_mut() {
            obj.insert("has_conflicts".into(), meta.get("has_conflicts").cloned().unwrap_or(json!(false)));
            obj.insert("files_count".into(), meta.get("files").and_then(|v| v.as_array()).map(|a| json!(a.len())).unwrap_or(json!(0)));
            obj.insert("total_additions".into(), meta.get("total_additions").cloned().unwrap_or(json!(0)));
            obj.insert("total_deletions".into(), meta.get("total_deletions").cloned().unwrap_or(json!(0)));
            obj.insert("message".into(), meta.get("message").cloned().unwrap_or(json!("")));
            obj.insert("readonly".into(), json!(is_ro));
        }
    }
    let want_open = open_flag(args, true);
    let review_json_path = store.reviews_dir().join(&id).join("review.json");
    // Always export a self-contained single-file HTML bundle so reviews are durable across sessions / Codex restarts.
    let html_out = args.get("html_out").and_then(|v| v.as_str()).map(std::path::PathBuf::from);
    let html_info = bundle::export_review_bundle_html(store, &id, html_out.as_deref())?;
    let hp = html_info.get("review_html_path").and_then(|v| v.as_str()).unwrap_or("").to_string();
    if let Ok(mut m) = store.get_meta(&id) {
        m["bundle_file_path"] = json!(hp);
        let _ = store.save_meta(&m);
    }
    let file_url = path_to_file_url(std::path::Path::new(&hp));
    if let Some(obj) = out.as_object_mut() {
        obj.insert("review_json_path".into(), json!(review_json_path));
        obj.insert("review_html_path".into(), json!(hp));
        obj.insert("review_url".into(), json!(file_url));
        obj.insert("file_url".into(), json!(file_url));
        obj.insert("commit_sha256".into(), html_info.get("commit_sha256").cloned().unwrap_or(Value::Null));
        obj.insert("self_contained_html".into(), json!(true));
    }
    out["server_running"] = json!(false);
    out["browser_opened"] = json!(false);
    if is_ro {
        out["next_step"] = json!(format!(
            "这是只读差异对比审阅单，不会提交到 SVN。请把 review_html_path（{}）作为本地文件链接发给用户审阅 diff（file:// 直接打开，无需后台服务）。",
            hp
        ));
    } else {
        out["next_step"] = json!(format!(
            "已生成精简 diff 审阅 HTML：{} 。请把 review_html_path（或 file:// 链接）发给用户审阅 diff；用户审阅后在对话中要求提交时，调用 svn_review_commit(review_file=\"{}\", approve_first=true)。",
            hp, hp
        ));
    }
    if !want_open {
        return Ok(out);
    }
    out["browser_opened"] = json!(server::open_file_in_browser(std::path::Path::new(&hp)));
    Ok(out)
}

pub fn create_review_tool(engine: &Arc<SvnEngine>, args: &Value) -> Result<Value, String> {
    let store = ReviewStore::new(engine.clone());
    let kind = args
        .get("kind")
        .or_else(|| args.get("source"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| {
            if args.get("wc_path").is_some() {
                "wc_local".into()
            } else if args.get("kind").and_then(|v| v.as_str()) == Some("branch_compare") {
                "branch_compare".into()
            } else if args.get("dst_url").is_some() || args.get("dst").is_some() {
                "merge".into()
            } else if args.get("ops").is_some() {
                "ops".into()
            } else {
                "edit".into()
            }
        });

    let res = match kind.as_str() {
        "edit" => builder::build_from_edit(&store, args)?,
        "ops" | "commit" => builder::build_from_ops(&store, args)?,
        "merge" => builder::build_from_merge(&store, args)?,
        "sparse_merge" | "sparse_wc_merge" => {
            let mut a = args.clone();
            a["mode"] = json!("sparse_wc");
            builder::build_from_merge(&store, &a)?
        }
        "wc_local" | "local_wc" => builder::build_from_wc_local(&store, args)?,
        "branch_compare" | "compare" => builder::build_from_branch_compare(&store, args)?,
        other => return Err(format!("不支持的 review kind '{}'", other)),
    };
    // Persist rebuild_spec for one-click/one-tool rebuild-in-place later
    if let Some(rid) = res.get("review_id").and_then(|v| v.as_str()) {
        if let Ok(mut m) = store.get_meta(rid) {
            let mut spec = args.clone();
            if let Some(obj) = spec.as_object_mut() {
                obj.insert("kind".into(), json!(kind));
            }
            m["rebuild_spec"] = spec;
            let _ = store.save_meta(&m);
        }
    }
    post_process_review_created(&store, res, args)
}

pub fn is_readonly_kind(kind: &str) -> bool {
    matches!(kind, "branch_compare" | "read_only_diff")
}

pub fn create_review_from_compare(
    engine: &Arc<SvnEngine>,
    mut cmp: crate::compare::CompareResult,
    args: &Value,
) -> Result<Value, String> {
    let store = ReviewStore::new(engine.clone());
    cmp.hydrate_bytes(engine);
    let drafts = cmp.to_drafts();
    let url1_short = cmp.url1.rsplit('/').next().unwrap_or(&cmp.url1).to_string();
    let url2_short = cmp.url2.rsplit('/').next().unwrap_or(&cmp.url2).to_string();
    let short_tag = |u: &str| -> String {
        let parts: Vec<&str> = u.trim_end_matches('/').split('/').filter(|p| !p.is_empty()).collect();
        if parts.len() >= 2 {
            format!("{}/{}", parts[parts.len() - 2], parts[parts.len() - 1])
        } else {
            u.to_string()
        }
    };
    let title = args.get("title").and_then(|v| v.as_str()).map(|s| s.to_string()).unwrap_or_else(|| {
        let t1 = short_tag(&cmp.url1);
        let t2 = short_tag(&cmp.url2);
        if t1 != t2 {
            format!("远端对比审阅：{} vs {}", t1, t2)
        } else {
            format!("跨分支对比审阅：{}（左） vs {}（右）", url1_short, url2_short)
        }
    });
    let spec = json!({
        "title": title,
        "message": "只读对比审阅（不会提交到 SVN）",
        "kind": "branch_compare",
        "base_url": cmp.url2.clone(),
    });
    let extra = json!({
        "readonly": true,
        "url1": cmp.url1.clone(),
        "url2": cmp.url2.clone(),
        "rev1": cmp.rev1,
        "rev2": cmp.rev2,
        "depth": cmp.depth,
        "mode_used": cmp.mode_used.clone(),
        "props_only_dirs": cmp.props_only_dirs.clone(),
        "timing_ms": (cmp.timing_ms * 10.0).round() / 10.0,
        "compare_note": cmp.note.clone(),
    });
    let mut res = store.create_from_drafts(&spec, drafts, extra.clone())?;
    if let Some(obj) = res.as_object_mut() {
        obj.insert("readonly".into(), json!(true));
        obj.insert("next_step".into(), json!(
            "这是只读跨分支对比审阅单，不会提交到 SVN。打开 review_url 查看并排 diff、添加行内评论、标记已阅，然后点击「复制对比结论与评论给 Agent」。"
        ));
    }
    if let Some(rid) = res.get("review_id").and_then(|v| v.as_str()) {
        if let Ok(mut m) = store.get_meta(rid) {
            m["url1"] = json!(cmp.url1);
            m["url2"] = json!(cmp.url2);
            m["url1_rev"] = json!(cmp.rev1);
            m["url2_rev"] = json!(cmp.rev2);
            m["readonly"] = json!(true);
            m["extra"] = extra;
            m["checks"]["server_dry_run_msg"] = json!("只读对比审阅单：无需也不允许执行写事务预演。");
            m["rebuild_spec"] = {
                let mut s = args.clone();
                s["kind"] = json!("branch_compare");
                s
            };
            let _ = store.save_meta(&m);
        }
    }
    let _ = &store;
    post_process_review_created(&store, res.take(), args)
}

pub fn list_reviews_tool(engine: &Arc<SvnEngine>, args: &Value) -> Value {
    let store = ReviewStore::new(engine.clone());
    let limit = args.get("limit").and_then(|v| v.as_i64()).unwrap_or(50) as usize;
    let state_filter = args.get("state").and_then(|v| v.as_str());
    let items = store.list_reviews(limit, state_filter);
    let srv = server::review_status_value(&engine.cache.data_dir);
    json!({"ok": true, "count": items.len(), "reviews": items, "server": srv})
}

pub fn get_review_tool(engine: &Arc<SvnEngine>, args: &Value) -> Result<Value, String> {
    if args.get("review_file").is_some() || args.get("file").and_then(|v| v.as_str()).map(|s| s.ends_with(".html") || s.ends_with(".htm")).unwrap_or(false) {
        return bundle::get_review_from_file_tool(engine, args);
    }
    let store = ReviewStore::new(engine.clone());
    let id = args
        .get("review_id")
        .or_else(|| args.get("id"))
        .and_then(|v| v.as_str())
        .ok_or("svn_review_get 需要 review_id")?;
    let with_diff = args.get("with_diff").and_then(|v| v.as_bool()).unwrap_or(true);
    if let Some(exp) = args.get("expected_content_sha256").and_then(|v| v.as_str()).map(|s| s.trim()).filter(|s| !s.is_empty()) {
        let meta = store.get_meta(id)?;
        let actual = bundle::content_sha256_for_store_meta(&store, &meta);
        if !exp.eq_ignore_ascii_case(&actual) {
            return Err(format!("审阅内容指纹不匹配：期望 content_sha256={}，实际为 {}。审阅单已被修改过，请重新生成后再审阅。", exp, actual));
        }
    }
    let full = store.get_full_review(id, with_diff, args.get("file_id").and_then(|v| v.as_str()))?;
    // If not including text, keep hunks omitted and give a concise structured summary for LLM context efficiency
    if !with_diff {
        let mut compact = full;
        if let Some(fs) = compact.get("files_view").and_then(|v| v.as_array()).cloned() {
            let slim: Vec<Value> = fs
                .iter()
                .map(|f| {
                    json!({
                        "id": f.get("id"), "path": f.get("path"), "change": f.get("change"),
                        "included": f.get("included"), "reviewed": f.get("reviewed"), "conflicted": f.get("conflicted"),
                        "additions": f.get("additions"), "deletions": f.get("deletions"),
                        "comments": f.get("comments"), "comment": f.get("comment"), "prop_changes": f.get("prop_changes"),
                        "diff_preview": f.get("diff_preview"),
                    })
                })
                .collect();
            compact["files_view"] = json!(slim);
        }
        return Ok(compact);
    }
    // Even with diff, slim down huge raw fields for MCP consumption
    let mut compact = full;
    if let Some(fs) = compact.get("files_view").and_then(|v| v.as_array()).cloned() {
        let slim: Vec<Value> = fs
            .iter()
            .map(|f| {
                let mut c = f.clone();
                // Remove internal blob hash & huge fields not needed by agent
                if let Some(obj) = c.as_object_mut() {
                    obj.remove("old_blob");
                    obj.remove("new_blob");
                    obj.remove("diff_preview");
                    // Provide unified-style patch text succinctly
                    if let (Some(old_t), Some(new_t)) = (f.get("old_text").and_then(|v| v.as_str()), f.get("new_text").and_then(|v| v.as_str())) {
                        if let Some(rel) = f.get("path").and_then(|v| v.as_str()) {
                            let dt = crate::ffi::diff_strings(old_t.as_bytes(), new_t.as_bytes(), &format!("a/{}", rel), &format!("b/{}", rel)).unwrap_or_default();
                            obj.insert("diff".into(), json!(dt));
                        }
                    }
                    obj.remove("old_text");
                    obj.remove("new_text");
                }
                c
            })
            .collect();
        compact["files_view"] = json!(slim);
    }
    Ok(compact)
}

pub fn update_review_tool(engine: &Arc<SvnEngine>, args: &Value) -> Result<Value, String> {
    let store = ReviewStore::new(engine.clone());
    let id = args
        .get("review_id")
        .or_else(|| args.get("id"))
        .and_then(|v| v.as_str())
        .ok_or("svn_review_update 需要 review_id")?;

    // Allow resolved_overrides map keyed by file path (convenient for Agent resolving merge conflicts)
    if let Some(ov) = args.get("resolved_overrides").and_then(|v| v.as_object()) {
        let meta = store.get_meta(id)?;
        let files = meta.get("files").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let mut edits = Vec::new();
        for (k, v) in ov {
            if let Some(content) = v.as_str() {
                if let Some(f) = files.iter().find(|f| {
                    f.get("path").and_then(|v| v.as_str()) == Some(k.as_str())
                        || f.get("id").and_then(|v| v.as_str()) == Some(k.as_str())
                }) {
                    if let Some(fid) = f.get("id").and_then(|v| v.as_str()) {
                        edits.push(json!({"id": fid, "content": content}));
                    }
                }
            }
        }
        if !edits.is_empty() {
            store.apply_client_patch(id, &json!({"file_edits": edits}))?;
        }
    }

    if let (Some(fid), Some(content)) = (
        args.get("file_id").and_then(|v| v.as_str()),
        args.get("content").and_then(|v| v.as_str()),
    ) {
        store.apply_client_patch(id, &json!({"file_edits": [{"id": fid, "content": content}]}))?;
    }

    // Rebuild in place: keep same review_id, comments & URL, replace code content with freshly computed diffs, state -> pending, iteration+1
    if let Some(upd) = args.get("rebuild") {
        if !upd.is_null() {
            let meta = store.get_meta(id)?;
            let mut build_args: Value = meta.get("rebuild_spec").cloned().unwrap_or(json!({}));
            if let Some(obj) = upd.as_object() {
                for (k, v) in obj {
                    build_args[k] = v.clone();
                }
            }
            // Also accept top-level rebuild params when rebuild=true
            if upd.as_bool() == Some(true) {
                for key in ["url", "old_text", "new_text", "content", "ops", "base_url", "src_url", "dst_url", "revs", "message", "mode"] {
                    if let Some(v) = args.get(key) {
                        build_args[key] = v.clone();
                    }
                }
            }
            build_args["open"] = json!(false);
            let kind_b = build_args.get("kind").and_then(|v| v.as_str()).map(|s| s.to_string()).unwrap_or_else(|| {
                if meta.get("readonly").and_then(|v| v.as_bool()).unwrap_or(false) {
                    return "branch_compare".into();
                }
                let k0 = meta.get("kind").and_then(|v| v.as_str()).unwrap_or("edit");
                if k0 == "zero_wc_merge" || k0 == "sparse_wc_merge" { "merge".into() } else if k0 == "edit" { "edit".into() } else { "ops".into() }
            });
            if meta.get("readonly").and_then(|v| v.as_bool()).unwrap_or(false) {
                build_args["kind"] = json!("branch_compare");
            }
            build_args["kind"] = json!(kind_b);
            let fresh = create_review_tool(engine, &build_args)?;
            let mut res = store.rebuild_in_place(id, fresh)?;
            sync_exported_bundle_fields(&store, id, &mut res);
            return Ok(res);
        }
    }

    // Auto-persist rebuild_spec on create so rebuild without args is easy:
    let mut patch = args.clone();
    if let Some(m) = patch.get("review_note").and_then(|v| v.as_str()) {
        patch["review_note"] = json!(m);
    }
    // If action is approve/reject/reopen/discard, apply_client_patch handles it (fingerprint recorded on approve)
    let summary = store.apply_client_patch(id, &patch)?;
    let mut out = json!({"ok": true, "summary": summary});
    sync_exported_bundle_fields(&store, id, &mut out);
    if let Ok(m) = store.get_meta(id) {
        out["message"] = m.get("message").cloned().unwrap_or(json!(""));
        out["state"] = m.get("state").cloned().unwrap_or(json!("pending"));
    }
    Ok(out)
}

fn sync_exported_bundle_fields(store: &ReviewStore, id: &str, out: &mut Value) {
    if let Ok(hi) = bundle::export_review_bundle_html(store, id, None) {
        let hp = hi.get("review_html_path").and_then(|v| v.as_str()).unwrap_or("").to_string();
        if let Ok(mut m) = store.get_meta(id) {
            m["bundle_file_path"] = json!(hp);
            let _ = store.save_meta(&m);
        }
        let furl = path_to_file_url(std::path::Path::new(&hp));
        if let Some(obj) = out.as_object_mut() {
            obj.insert("review_html_path".into(), json!(hp));
            obj.insert("review_url".into(), json!(furl));
            obj.insert("file_url".into(), json!(furl));
            obj.insert("commit_sha256".into(), hi.get("commit_sha256").cloned().unwrap_or(Value::Null));
            obj.insert("self_contained_html".into(), json!(true));
        }
    }
}

pub fn commit_review_tool(engine: &Arc<SvnEngine>, args: &Value) -> Result<Value, String> {
    if args.get("review_file").is_some() || args.get("file").and_then(|v| v.as_str()).map(|s| s.ends_with(".html") || s.ends_with(".htm")).unwrap_or(false) {
        return bundle::commit_review_from_file_tool(engine, args);
    }
    let store = ReviewStore::new(engine.clone());
    let id = args
        .get("review_id")
        .or_else(|| args.get("id"))
        .and_then(|v| v.as_str())
        .ok_or("svn_review_commit 需要 review_id（或改用 review_file 提交 HTML 审阅包）")?;
    let cur_meta = store.get_meta(id)?;
    let content_sha_for_rcp = bundle::content_sha256_for_store_meta(&store, &cur_meta);
    if let Some(exp) = args.get("expected_content_sha256").and_then(|v| v.as_str()).map(|s| s.trim()).filter(|s| !s.is_empty()) {
        if !exp.eq_ignore_ascii_case(&content_sha_for_rcp) {
            return Err(format!(
                "审阅单内容指纹不匹配：手机/当前查看的审阅 content_sha256={}，本机存储的审阅 content_sha256={}。审阅单可能在查看后被修改过，已拒绝提交，请重新生成并审阅最新 diff。",
                exp, content_sha_for_rcp
            ));
        }
    }
    let force_recommit = args.get("force_recommit").and_then(|v| v.as_bool()).unwrap_or(false);
    let opts = json!({
        "approve_first": args.get("approve_first").and_then(|v| v.as_bool()).unwrap_or(false),
        "force_approve": args.get("force_approve").and_then(|v| v.as_bool()).unwrap_or(false),
        "allow_placeholder_message": args.get("allow_placeholder_message").and_then(|v| v.as_bool()).unwrap_or(false),
        "by": args.get("by").and_then(|v| v.as_str()).unwrap_or("agent"),
    });
    let mut patch = serde_json::Map::new();
    if let Some(m) = args.get("message").and_then(|v| v.as_str()) {
        patch.insert("message".into(), json!(m));
    }
    if let Some(inc) = args.get("included_files") {
        patch.insert("included_files".into(), inc.clone());
    }
    if let Some(bov) = args.get("binary_file_overrides") {
        patch.insert("binary_file_overrides".into(), bov.clone());
    }
    if let Some(edits) = resolved_overrides_edits(&store, id, args) {
        patch.insert("file_edits".into(), json!(edits));
    }
    let mut eff_meta = cur_meta.clone();
    if let Some(m) = patch.get("message").and_then(|v| v.as_str()) {
        eff_meta["message"] = json!(m);
    }
    if let Some(inc) = patch.get("included_files").and_then(|v| v.as_array()) {
        let want: std::collections::HashSet<&str> = inc.iter().filter_map(|v| v.as_str()).collect();
        if let Some(files) = eff_meta.get_mut("files").and_then(|v| v.as_array_mut()) {
            for f in files.iter_mut() {
                let fid = f.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let fp = f.get("path").and_then(|v| v.as_str()).unwrap_or("").to_string();
                f["included"] = json!(want.contains(fid.as_str()) || want.contains(fp.as_str()));
            }
        }
    }
    if let Some(bov) = patch.get("binary_file_overrides") {
        eff_meta["binary_file_overrides"] = bov.clone();
    }
    if let Some(edits) = patch.get("file_edits").and_then(|v| v.as_array()) {
        if let Some(files) = eff_meta.get_mut("files").and_then(|v| v.as_array_mut()) {
            for fe in edits {
                let fid = fe.get("id").and_then(|v| v.as_str()).unwrap_or("");
                if let Some(f) = files.iter_mut().find(|f| f.get("id").and_then(|x| x.as_str()) == Some(fid)) {
                    if let Some(t) = fe.get("content").and_then(|x| x.as_str()) {
                        let bytes = t.as_bytes();
                        f["new_blob"] = json!(store.save_blob(id, bytes));
                        f["new_size"] = json!(bytes.len());
                        f["binary"] = json!(crate::review::diff::is_probably_binary(bytes));
                    }
                }
            }
        }
    }
    let commit_sha_for_rcp = bundle::compute_commit_sha256(&bundle::hydrate_meta_hunks(&store, &eff_meta));
    if !force_recommit {
        if let Some(rcp) = bundle::lookup_receipt_for_meta(&store, &eff_meta, &commit_sha_for_rcp, None) {
            return Ok(json!({
                "ok": true, "committed": false, "already_committed": true, "duplicate_blocked": true,
                "review_id": id, "revision": rcp.get("revision"), "receipt": rcp,
                "message": format!("该审阅内容已通过审阅包渠道提交（revision r{}），已阻止重复提交。如需强制重提请传 force_recommit=true。", rcp.get("revision").and_then(|v| v.as_i64()).unwrap_or(0)),
            }));
        }
    }
    if !patch.is_empty() {
        store.apply_client_patch(id, &Value::Object(patch))?;
    }
    let mut res = store.commit_review(id, "agent", &opts)?;
    if res.get("committed").and_then(|v| v.as_bool()).unwrap_or(false) && !res.get("already_committed").and_then(|v| v.as_bool()).unwrap_or(false) {
        let fresh_meta = store.get_meta(id).unwrap_or(cur_meta);
        let final_sha = bundle::compute_commit_sha256(&bundle::hydrate_meta_hunks(&store, &fresh_meta));
        let _ = bundle::record_receipt_for_meta(&store, &final_sha, None, id, &res);
        res["commit_sha256"] = json!(final_sha);
    }
    Ok(res)
}

/// Convert `resolved_overrides: { <file path or file id>: "<new full content>" }` into
/// `file_edits` entries accepted by `ReviewStore::apply_client_patch`.
pub fn resolved_overrides_edits(store: &ReviewStore, id: &str, args: &Value) -> Option<Vec<Value>> {
    let ov = args.get("resolved_overrides").and_then(|v| v.as_object())?;
    if ov.is_empty() {
        return None;
    }
    let meta = store.get_meta(id).ok()?;
    let files = meta.get("files").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let mut edits = Vec::new();
    for (k, v) in ov {
        if let Some(content) = v.as_str() {
            if let Some(f) = files.iter().find(|f| {
                f.get("path").and_then(|x| x.as_str()) == Some(k.as_str())
                    || f.get("id").and_then(|x| x.as_str()) == Some(k.as_str())
            }) {
                if let Some(fid) = f.get("id").and_then(|x| x.as_str()) {
                    edits.push(json!({"id": fid, "content": content}));
                }
            }
        }
    }
    if edits.is_empty() { None } else { Some(edits) }
}

pub fn dry_run_review_tool(engine: &Arc<SvnEngine>, args: &Value) -> Result<Value, String> {
    if args.get("review_file").is_some() || args.get("file").and_then(|v| v.as_str()).map(|s| s.ends_with(".html") || s.ends_with(".htm")).unwrap_or(false) {
        return bundle::dry_run_review_from_file_tool(engine, args);
    }
    let store = ReviewStore::new(engine.clone());
    let id = args
        .get("review_id")
        .or_else(|| args.get("id"))
        .and_then(|v| v.as_str())
        .ok_or("svn_review_dry_run 需要 review_id")?;
    if let Some(exp) = args.get("expected_content_sha256").and_then(|v| v.as_str()).map(|s| s.trim()).filter(|s| !s.is_empty()) {
        let meta = store.get_meta(id)?;
        let actual = bundle::content_sha256_for_store_meta(&store, &meta);
        if !exp.eq_ignore_ascii_case(&actual) {
            return Err(format!("审阅内容指纹不匹配：期望 content_sha256={}，实际为 {}。已拒绝预演。", exp, actual));
        }
    }
    store.dry_run_review(id, Some(args))
}

pub fn open_review_tool(engine: &Arc<SvnEngine>, args: &Value) -> Result<Value, String> {
    let store = ReviewStore::new(engine.clone());
    let open_browser = open_flag(args, true);
    if let Some(fp) = args.get("review_file").or_else(|| args.get("file")).and_then(|v| v.as_str()) {
        let p = local_path_from_input(fp);
        if !p.is_file() {
            return Err(format!("HTML 审阅文件不存在: {}", p.display()));
        }
        let canon = std::fs::canonicalize(&p).unwrap_or(p);
        let clean_str = canon.to_string_lossy().strip_prefix(r"\\?\").map(|s| s.to_string()).unwrap_or_else(|| canon.to_string_lossy().to_string());
        let abs = std::path::PathBuf::from(&clean_str);
        let file_url = path_to_file_url(&abs);
        let opened = if open_browser { server::open_file_in_browser(&abs) } else { false };
        return Ok(json!({
            "review_file": abs.to_string_lossy(),
            "file_url": file_url,
            "browser_opened": opened,
            "self_contained_html": true,
        }));
    }
    if let Some(id) = args.get("review_id").or_else(|| args.get("id")).and_then(|v| v.as_str()) {
        let mut out = open_review_view(&store, id, open_browser)?;
        let meta = store.get_meta(id).ok();
        if let Some(m) = meta {
            out["state"] = m.get("state").cloned().unwrap_or(json!("pending"));
            out["title"] = m.get("title").cloned().unwrap_or(Value::Null);
        }
        return Ok(out);
    }
    let items = store.list_reviews(50, Some("pending"));
    Ok(json!({
        "mode": "html_bundle",
        "pending_reviews": items,
        "server_running": false,
    }))
}

#[cfg(test)]
mod path_tests {
    use super::*;

    #[test]
    fn path_to_file_url_roundtrip_with_spaces_and_unicode() {
        let dir = std::env::temp_dir().join(format!("svn agent 测试 {}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("review 示例.html");
        std::fs::write(&p, b"ok").unwrap();
        let url = path_to_file_url(&p);
        assert!(url.starts_with("file:///"), "unexpected url: {}", url);
        assert!(url.contains("%20") && !url.contains(' '));
        let back = local_path_from_input(&url);
        assert_eq!(std::fs::canonicalize(back).unwrap(), std::fs::canonicalize(&p).unwrap());
        assert_eq!(local_path_from_input("plain.html"), std::path::PathBuf::from("plain.html"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
