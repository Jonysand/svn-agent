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

pub fn review_html_file_url(store: &ReviewStore, id: &str) -> String {
    let meta = store.get_meta(id).unwrap_or_else(|_| serde_json::json!({"id": id}));
    let p = bundle::default_html_path(store, &meta);
    path_to_file_url(&p)
}

pub fn path_to_file_url(p: &std::path::Path) -> String {
    const PATH_ENCODE_SET: &percent_encoding::AsciiSet = &percent_encoding::CONTROLS
        .add(b' ')
        .add(b'"')
        .add(b'#')
        .add(b'<')
        .add(b'>')
        .add(b'?')
        .add(b'`')
        .add(b'{')
        .add(b'}');
    let canon = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let raw = canon.to_string_lossy().replace('\\', "/");
    let stripped = raw.strip_prefix("//?/").unwrap_or(&raw).to_string();
    format!("file:///{}", percent_encoding::utf8_percent_encode(&stripped, PATH_ENCODE_SET))
}

pub fn open_review_view(store: &ReviewStore, id: &str, open_browser: bool, workbench: bool) -> Result<Value, String> {
    if workbench {
        let data_dir = &store.engine.cache.data_dir;
        let info = server::ensure_review_server(data_dir)?;
        let url = format!("http://127.0.0.1:{}/r/{}?k={}&workbench=1", info.port, id, info.token);
        let mut opened = false;
        if open_browser {
            opened = server::open_url_in_browser(&url);
        }
        return Ok(json!({
            "review_id": id,
            "workbench_url": url,
            "browser_opened": opened,
            "server_running": true,
            "server_port": info.port,
            "workbench": true,
        }));
    }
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
    let want_workbench = args.get("workbench").and_then(|v| v.as_bool()).unwrap_or(false);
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
            "这是只读差异对比审阅单，不会提交到 SVN。请直接把 review_html_path（{}）作为本地文件路径发给用户审阅精简 diff（双击 file:// 离线打开即精简界面），不要引导用户去 HTTP 在线工作台。",
            hp
        ));
    } else {
        out["next_step"] = json!(format!(
            "已生成精简 diff 审阅 HTML：{} 。请务必把 review_html_path（本地 .html 文件路径）发给用户审阅（双击 file:// 离线打开即精简 diff 界面，跨会话/Codex 重启均可用）；不要把 HTTP 在线工作台链接当审阅入口。页面无批准按钮：用户在对话中明确表示审阅通过并要提交后，调用 svn_review_commit(review_file=\"{}\", approve_first=true)（或传 review_id=\"{}\"）。",
            hp, hp, id
        ));
    }
    if !want_open {
        return Ok(out);
    }
    if want_workbench {
        match open_review_view(store, &id, true, true) {
            Ok(open_info) => {
                if let Some(obj) = out.as_object_mut() {
                    for (k, v) in open_info.as_object().unwrap() {
                        if k != "review_id" {
                            obj.insert(k.clone(), v.clone());
                        }
                    }
                }
            }
            Err(e) => {
                out["open_error"] = json!(e);
            }
        }
    } else {
        out["browser_opened"] = json!(server::open_file_in_browser(std::path::Path::new(&hp)));
    }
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
    let content_sha_for_rcp = bundle::compute_content_sha256(&cur_meta);
    let commit_sha_for_rcp = bundle::compute_commit_sha256(&cur_meta);
    let force_recommit = args.get("force_recommit").and_then(|v| v.as_bool()).unwrap_or(false);
    if !force_recommit {
        if let Some(rcp) = bundle::lookup_receipt_for_meta(&store, &cur_meta, &commit_sha_for_rcp, None) {
            return Ok(json!({
                "ok": true, "committed": false, "already_committed": true, "duplicate_blocked": true,
                "review_id": id, "revision": rcp.get("revision"), "receipt": rcp,
                "message": format!("该审阅内容已通过审阅包渠道提交（revision r{}），已阻止重复提交。如需强制重提请传 force_recommit=true。", rcp.get("revision").and_then(|v| v.as_i64()).unwrap_or(0)),
            }));
        }
    }
    let _ = content_sha_for_rcp;
    let opts = json!({
        "approve_first": args.get("approve_first").and_then(|v| v.as_bool()).unwrap_or(false),
        "force_approve": args.get("force_approve").and_then(|v| v.as_bool()).unwrap_or(false),
        "allow_placeholder_message": args.get("allow_placeholder_message").and_then(|v| v.as_bool()).unwrap_or(false),
        "by": args.get("by").and_then(|v| v.as_str()).unwrap_or("agent"),
    });
    if let Some(m) = args.get("message").and_then(|v| v.as_str()) {
        let _ = m;
    }
    if let Some(m) = args.get("message").and_then(|v| v.as_str()) {
        store.apply_client_patch(id, &json!({"message": m}))?;
    }
    let mut res = store.commit_review(id, "agent", &opts)?;
    if res.get("committed").and_then(|v| v.as_bool()).unwrap_or(false) && !res.get("already_committed").and_then(|v| v.as_bool()).unwrap_or(false) {
        let fresh_meta = store.get_meta(id).unwrap_or(cur_meta);
        let final_sha = bundle::compute_commit_sha256(&fresh_meta);
        let _ = bundle::record_receipt_for_meta(&store, &final_sha, None, id, &res);
        res["commit_sha256"] = json!(final_sha);
    }
    Ok(res)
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
    store.dry_run_review(id, Some(args))
}

pub fn open_review_tool(engine: &Arc<SvnEngine>, args: &Value) -> Result<Value, String> {
    let store = ReviewStore::new(engine.clone());
    let open_browser = open_flag(args, true);
    if let Some(fp) = args.get("review_file").or_else(|| args.get("file")).and_then(|v| v.as_str()) {
        let p = std::path::PathBuf::from(fp);
        if !p.is_file() {
            return Err(format!("HTML 审阅文件不存在: {}", p.display()));
        }
        let canon = std::fs::canonicalize(&p).unwrap_or(p);
        let clean_str = canon.to_string_lossy().strip_prefix(r"\\?\").map(|s| s.to_string()).unwrap_or_else(|| canon.to_string_lossy().to_string());
        let abs = std::path::PathBuf::from(&clean_str);
        let file_url = format!("file:///{}", clean_str.replace('\\', "/"));
        let opened = if open_browser { server::open_file_in_browser(&abs) } else { false };
        return Ok(json!({
            "review_file": abs.to_string_lossy(),
            "file_url": file_url,
            "browser_opened": opened,
            "self_contained_html": true,
        }));
    }
    if let Some(id) = args.get("review_id").or_else(|| args.get("id")).and_then(|v| v.as_str()) {
        let workbench = args.get("workbench").and_then(|v| v.as_bool()).unwrap_or(false);
        let mut out = open_review_view(&store, id, open_browser, workbench)?;
        let meta = store.get_meta(id).ok();
        if let Some(m) = meta {
            out["state"] = m.get("state").cloned().unwrap_or(json!("pending"));
            out["title"] = m.get("title").cloned().unwrap_or(Value::Null);
        }
        return Ok(out);
    }
    let info = server::ensure_review_server(&engine.cache.data_dir)?;
    let base = format!("http://127.0.0.1:{}?k={}", info.port, info.token);
    let opened = if open_browser { server::open_url_in_browser(&base) } else { false };
    Ok(json!({"review_url": base, "workbench_url": base, "browser_opened": opened, "server_running": true, "port": info.port}))
}
