use crate::engine::SvnEngine;
use base64::Engine;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

pub fn default_target(engine: &SvnEngine) -> String {
    engine.config.default_url.clone().unwrap_or_else(|| engine.repo_root.clone())
}

pub fn default_message(engine: &SvnEngine, kind: &str) -> String {
    if let Some(ph) = &engine.config.message_placeholder {
        format!("{} svn-agent {}", ph, kind)
    } else {
        format!("svn-agent {}", kind)
    }
}

pub fn target_or_default(engine: &SvnEngine, args: &Value, keys: &[&str]) -> String {
    for k in keys {
        if let Some(s) = s_arg(args, k) {
            if !s.trim().is_empty() {
                return s.to_string();
            }
        }
    }
    default_target(engine)
}

fn s_arg<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(|v| v.as_str())
}

fn i_arg(args: &Value, key: &str, default: i64) -> i64 {
    args.get(key).and_then(|v| v.as_i64()).unwrap_or(default)
}

fn str_list_arg(args: &Value, key: &str) -> Vec<String> {
    match args.get(key) {
        Some(Value::Array(arr)) => arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect(),
        Some(Value::String(s)) => vec![s.clone()],
        _ => Vec::new(),
    }
}

fn b_arg(args: &Value, key: &str, default: bool) -> bool {
    args.get(key).and_then(|v| v.as_bool()).unwrap_or(default)
}

pub fn call_tool(engine: &Arc<SvnEngine>, name: &str, args: &Value) -> Result<Value, String> {
    // Support `message_file` (strict UTF-8 without BOM) across every commit/review entry point.
    // The bytes are decoded in-process and handed to libsvn as UTF-8 strings, never through a console code page.
    let owned_args;
    let args = if matches!(
        name,
        "edit" | "commit" | "put_files" | "merge" | "sparse_wc_commit"
            | "review_create" | "review_update" | "review_commit" | "review_dry_run"
    ) {
        let mf = args
            .get("message_file")
            .or_else(|| args.get("log_file"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(mf) = mf {
            let content = crate::log_guard::read_message_file_strict(mf)?;
            let mut a = args.clone();
            a["message"] = json!(content);
            owned_args = a;
            &owned_args
        } else {
            args
        }
    } else {
        args
    };
    if matches!(name, "cat" | "cat_many" | "ls" | "compare" | "find_paths") {
        let _ = engine.wc_index.ensure_loaded(&[]);
    }
    match name {
        "ping" | "status" => Ok(json!({
            "ok": true,
            "repo_root": engine.repo_root,
            "head_rev": engine.head_rev(false).ok(),
            "default_url": default_target(engine),
            "message_rule": crate::config::message_rule_json(&engine.config),
            "stats": engine.stats_snapshot(),
        })),
        "stats" => Ok(engine.stats_snapshot()),
        "info" => {
            let target = target_or_default(engine, args, &["url", "target"]);
            if b_arg(args, "fingerprint", false) {
                return engine.file_fingerprint(&target, i_arg(args, "rev", -1));
            }
            engine.info(&target, i_arg(args, "rev", -1))
        }
        "ls" | "list" => {
            let target = target_or_default(engine, args, &["url", "path", "target"]);
            engine.ls(&target, i_arg(args, "rev", -1))
        }
        "cat" => {
            let target = target_or_default(engine, args, &["url", "path", "target"]);
            if target.is_empty() { return Err("cat requires 'url' or 'path' (or configure default_url in config.json)".into()); }
            let rev = i_arg(args, "rev", -1);
            let (bytes, eff_rev, meta, source) = engine.cat(&target, rev)?;
            if s_arg(args, "encoding") == Some("base64") {
                use base64::Engine;
                return Ok(json!({
                    "url": engine.normalize_url(&target),
                    "rev": eff_rev,
                    "committed_rev": meta.get("committed_rev").and_then(|v| v.as_i64()).unwrap_or(eff_rev),
                    "size": bytes.len(),
                    "source": source,
                    "encoding": "base64",
                    "content_base64": base64::engine::general_purpose::STANDARD.encode(&bytes),
                }));
            }
            let text = String::from_utf8_lossy(&bytes).into_owned();
            let line_start = i_arg(args, "line_start", 1).max(1) as usize;
            let line_count = i_arg(args, "line_count", 0).max(0) as usize;
            let content_out = if line_count > 0 || line_start > 1 {
                let lines: Vec<&str> = text.split('\n').collect();
                let start_idx = (line_start - 1).min(lines.len());
                let end_idx = if line_count > 0 { (start_idx + line_count).min(lines.len()) } else { lines.len() };
                lines[start_idx..end_idx].join("\n")
            } else {
                text
            };
            Ok(json!({
                "url": engine.normalize_url(&target),
                "rev": eff_rev,
                "committed_rev": meta.get("committed_rev").and_then(|v| v.as_i64()).unwrap_or(eff_rev),
                "size": bytes.len(),
                "source": source,
                "line_start": line_start,
                "content": content_out,
            }))
        }
        "cat_many" | "cat_batch" => {
            let targets: Vec<String> = args
                .get("urls")
                .or_else(|| args.get("targets"))
                .and_then(|v| v.as_array())
                .map(|arr| arr.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
                .ok_or("cat_many requires 'urls' array")?;
            let results = engine.cat_many(&targets, i_arg(args, "rev", -1), i_arg(args, "concurrency", 16) as usize);
            Ok(json!({"count": results.len(), "results": results}))
        }
        "log" => {
            let target = target_or_default(engine, args, &["url", "target"]);
            let limit = i_arg(args, "limit", 20) as i32;
            let with_paths = b_arg(args, "with_paths", false);
            engine.log(&target, i_arg(args, "start_rev", -1), i_arg(args, "end_rev", -1), limit, with_paths)
        }
        "proplist" | "props" => {
            let target = target_or_default(engine, args, &["url", "target"]);
            engine.proplist(&target, i_arg(args, "rev", -1))
        }
        "diff" => {
            let url1 = target_or_default(engine, args, &["url1", "url"]);
            let url2 = s_arg(args, "url2");
            let rev1 = if args.get("change_rev").is_some() {
                i_arg(args, "change_rev", -1) - 1
            } else {
                i_arg(args, "rev1", -1)
            };
            let rev2 = if args.get("change_rev").is_some() {
                i_arg(args, "change_rev", -1)
            } else {
                i_arg(args, "rev2", -1)
            };
            let depth = i_arg(args, "depth", 3) as i32;
            // git_format defaults to false for directory/cross-URL comparisons (libsvn git+ignore_ancestry produces false add/delete blocks)
            let git = b_arg(args, "git", false);
            let ignore_props = b_arg(args, "ignore_props", false);
            if b_arg(args, "review", false) {
                let mut a = args.clone();
                if url2.is_none() {
                    return Err("diff review 需要 url2（或使用 svn_compare）".into());
                }
                a["url1"] = json!(url1);
                a["url2"] = json!(url2.unwrap_or_default());
                a["rev1"] = json!(rev1);
                a["rev2"] = json!(rev2);
                a["ignore_props"] = json!(ignore_props);
                a["mode"] = json!("server");
                return crate::review::create_review_tool(engine, &with_kind(&a, "branch_compare"));
            }
            let d = engine.diff(&url1, rev1, url2, rev2, depth, git, ignore_props)?;
            Ok(json!({"url1": url1, "url2": url2, "rev1": rev1, "rev2": rev2, "depth": depth, "git": git, "diff": d}))
        }
        "compare" | "branch_compare" => {
            let url1_raw = s_arg(args, "url1").or_else(|| s_arg(args, "src_url")).ok_or("compare 需要 'url1'")?;
            let url2_raw = s_arg(args, "url2").or_else(|| s_arg(args, "dst_url"));
            let subpath_opt = s_arg(args, "subpath").or_else(|| s_arg(args, "module_name"));
            if url2_raw.is_none() {
                return Err("compare 需要 'url2'（对比基准/右端 URL）。如果只想按名称找目录，请使用 svn_find_paths。".into());
            }
            let url1 = url1_raw;
            let url2 = url2_raw.unwrap_or(url1_raw);
            let depth = crate::compare::parse_depth(args.get("depth"), 3)?;
            let mode = s_arg(args, "mode").unwrap_or("auto");
            let ignore_props = b_arg(args, "ignore_props", false);
            let max_fulltext_files = i_arg(args, "max_fulltext_files", 200).max(1) as usize;
            let timeout_ms = i_arg(args, "timeout_ms", 30000).max(500) as i32;
            let rev1 = i_arg(args, "rev1", -1);
            let rev2 = i_arg(args, "rev2", -1);

            if let Some(sub) = subpath_opt.filter(|s| !s.trim().is_empty()) {
                let align = engine.align_subpath_dirs(url1, url2, sub, i_arg(args, "max_depth", 6).max(1) as usize)?;
                let all_pairs = align.get("pairs").and_then(|p| p.as_array()).cloned().unwrap_or_default();
                // Filter matched pairs that exist in both sides (or either side if no shared pair exists)
                let both: Vec<Value> = all_pairs.iter().filter(|p| {
                    p.get("in_url1").and_then(|b| b.as_bool()).unwrap_or(false)
                        && p.get("in_url2").and_then(|b| b.as_bool()).unwrap_or(false)
                }).cloned().collect();
                let target_pairs = if !both.is_empty() { both } else { all_pairs.iter().filter(|p| p.get("in_url1").and_then(|b| b.as_bool()).unwrap_or(false) || p.get("in_url2").and_then(|b| b.as_bool()).unwrap_or(false)).cloned().collect() };
                let mut cmps: Vec<(String, crate::compare::CompareResult)> = Vec::new();
                for p in target_pairs.iter().take(10) {
                    let pu1 = p.get("url1").and_then(|v| v.as_str()).unwrap_or(url1);
                    let pu2 = p.get("url2").and_then(|v| v.as_str()).unwrap_or(url2);
                    let rel = p.get("rel").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    let cmp = engine.run_compare(pu1, pu2, rev1, rev2, depth, mode, ignore_props, max_fulltext_files, timeout_ms)?;
                    cmps.push((rel, cmp));
                }
                if b_arg(args, "review", false) {
                    if cmps.len() == 1 {
                        let (_, cmp) = cmps.into_iter().next().unwrap();
                        let mut a = args.clone();
                        a["url1"] = json!(cmp.url1);
                        a["url2"] = json!(cmp.url2);
                        return crate::review::create_review_from_compare(engine, cmp, &a);
                    }
                    // Multiple matched directories: combine into ONE read-only review with rel-prefixed paths
                    let store = crate::review::store::ReviewStore::new(engine.clone());
                    let mut drafts = Vec::new();
                    for (rel, cmp) in &cmps {
                        for mut d in cmp.to_drafts() {
                            d.path = format!("{}/{}", rel, d.path);
                            d.url = format!("{}/{}", cmp.url2, d.path);
                            drafts.push(d);
                        }
                    }
                    let spec = json!({
                        "title": format!("跨分支目录对比：{}", sub),
                        "message": "只读对比审阅（不会提交到 SVN）",
                        "kind": "branch_compare",
                        "base_url": url2,
                    });
                    let extra = json!({
                        "readonly": true,
                        "url1": format!("{} 下匹配 {} 的 {} 个目录", url1, sub, cmps.len()),
                        "url2": url2,
                        "rev1": rev1, "rev2": rev2, "depth": depth,
                        "mode_used": "subpath_multi_dir_compare",
                        "matched_dirs": cmps.iter().map(|(r, _)| r.clone()).collect::<Vec<_>>(),
                    });
                    let res = store.create_from_drafts(&spec, drafts, extra.clone())?;
                    if let Some(rid) = res.get("review_id").and_then(|v| v.as_str()) {
                        if let Ok(mut m) = store.get_meta(rid) {
                            m["readonly"] = json!(true);
                            m["extra"] = extra;
                            let mut rbs = args.clone();
                            rbs["kind"] = json!("branch_compare");
                            m["rebuild_spec"] = rbs;
                            m["checks"]["server_dry_run_msg"] = json!("只读对比审阅单：无需也不允许执行写事务预演。");
                            let _ = store.save_meta(&m);
                        }
                        return crate::review::post_process_review_created(&store, res, args);
                    }
                    return Ok(res);
                }
                let comps_json: Vec<Value> = cmps.iter().map(|(rel, c)| {
                    json!({
                        "rel_dir": rel,
                        "comparison": c.to_summary_json(b_arg(args, "include_diffs", true), b_arg(args, "include_unchanged", false)),
                    })
                }).collect();
                return Ok(json!({
                    "subpath": sub,
                    "method": align.get("method"),
                    "align_elapsed_ms": align.get("elapsed_ms"),
                    "matched_pair_count": cmps.len(),
                    "comparisons": comps_json,
                }));
            }

            let cmp = engine.run_compare(
                url1, url2,
                rev1, rev2,
                depth, mode, ignore_props, max_fulltext_files, timeout_ms,
            )?;
            if b_arg(args, "review", false) {
                let mut a = args.clone();
                a["url1"] = json!(url1);
                a["url2"] = json!(url2);
                return crate::review::create_review_from_compare(engine, cmp, &a);
            }
            let include_diffs = b_arg(args, "include_diffs", true);
            let include_unchanged = b_arg(args, "include_unchanged", false);
            Ok(cmp.to_summary_json(include_diffs, include_unchanged))
        }
        "find_paths" | "find" => {
            let base = target_or_default(engine, args, &["url", "base_url", "target"]);
            let pat = s_arg(args, "pattern").or_else(|| s_arg(args, "name_pattern")).ok_or("find_paths 需要 'pattern'（正则匹配文件/目录名）")?;
            let max_depth = i_arg(args, "max_depth", 6).max(0) as usize;
            let max_results = i_arg(args, "max_results", 50).max(1) as usize;
            let max_dirs = i_arg(args, "max_dirs_visited", 4000).max(16) as usize;
            let exclude: Vec<String> = str_list_arg(args, "exclude_dirs");
            engine.find_paths(&base, pat, max_depth, max_results, max_dirs, &exclude, s_arg(args, "ext"))
        }
        "diff_c" => {
            let url = target_or_default(engine, args, &["url", "target"]);
            let rev = i_arg(args, "rev", 0);
            if rev <= 0 {
                return Err("diff_c requires positive rev".into());
            }
            let d = engine.diff_c(&url, rev, i_arg(args, "depth", 3) as i32, b_arg(args, "git", true))?;
            Ok(json!({"url": url, "rev": rev, "diff": d}))
        }
        "blame" => {
            let url = s_arg(args, "url").or_else(|| s_arg(args, "target")).ok_or("blame requires 'url'")?;
            let peg = i_arg(args, "peg_rev", -1);
            let start = i_arg(args, "start_rev", -1);
            let end = i_arg(args, "end_rev", -1);
            engine.blame(url, peg, start, end)
        }
        "grep" | "search" => {
            let target = target_or_default(engine, args, &["url", "target"]);
            let pattern = s_arg(args, "pattern").or_else(|| s_arg(args, "query")).ok_or("grep requires 'pattern'")?;
            // 0 means no hard cap (never silently drop cross-directory matches by default).
            let max_files = i_arg(args, "max_files", 0).max(0) as usize;
            let max_hits = i_arg(args, "max_hits", 200).max(1) as usize;
            let ext = s_arg(args, "ext").or_else(|| s_arg(args, "extension"));
            let max_depth = i_arg(args, "max_depth_dirs", 0).max(0) as usize;
            let path_pat = s_arg(args, "path_pattern").or_else(|| s_arg(args, "glob_like"));
            let ci = b_arg(args, "case_insensitive", false);
            let mut exclude_dirs = str_list_arg(args, "exclude_dirs");
            for e in str_list_arg(args, "exclude_dir") {
                if !exclude_dirs.contains(&e) {
                    exclude_dirs.push(e);
                }
            }
            let opts = crate::search::GrepOptions {
                max_files,
                max_hits,
                file_ext: ext.map(|s| s.to_string()),
                max_depth_dirs: max_depth,
                path_pattern: path_pat.map(|s| s.to_string()),
                case_insensitive: ci,
                rev: i_arg(args, "rev", -1),
                max_file_size: i_arg(args, "max_file_size", 2 * 1024 * 1024).max(0),
                include_binary: b_arg(args, "include_binary", false),
                exclude_dirs,
                enum_time_budget_ms: i_arg(args, "enum_time_budget_ms", 25_000).max(0) as u64,
                use_local_wc: false,
                concurrency: i_arg(args, "concurrency", 16).clamp(1, 16) as usize,
                read_mode: s_arg(args, "read_mode").unwrap_or("auto").to_string(),
                code_only: b_arg(args, "code_only", false),
            };
            engine.grep_with_options(&target, pattern, &opts)
        }
        "edit" | "edit_remote" => {
            if b_arg(args, "review", false) {
                return crate::review::create_review_tool(engine, &merge_kind_arg(args, "edit"));
            }
            let url = s_arg(args, "url").or_else(|| s_arg(args, "path")).ok_or("edit requires 'url'")?;
            let old_text = s_arg(args, "old_text");
            let new_text = s_arg(args, "new_text").unwrap_or("");
            let regex_pattern = s_arg(args, "regex");
            let full_bytes: Option<Vec<u8>> = if let Some(b64) = s_arg(args, "content_base64") {
                Some(base64::engine::general_purpose::STANDARD.decode(b64).map_err(|e| format!("bad base64: {}", e))?)
            } else if let Some(t) = s_arg(args, "content") {
                Some(t.as_bytes().to_vec())
            } else {
                None
            };
            engine.edit_remote(
                url,
                old_text,
                new_text,
                regex_pattern,
                full_bytes.as_deref(),
                i_arg(args, "expected_rev", -1),
                b_arg(args, "dry_run", false),
                &s_arg(args, "message").map(|m| m.to_string()).unwrap_or_else(|| default_message(engine, "edit")),
            )
        }
        "commit" | "commit_ops" => {
            if b_arg(args, "review", false) {
                return crate::review::create_review_tool(engine, &merge_kind_arg(args, "ops"));
            }
            let base_url = target_or_default(engine, args, &["base_url", "url"]);
            let ops = args.get("ops").and_then(|v| v.as_array()).cloned().ok_or("commit requires 'ops' array")?;
            let msg = s_arg(args, "message").map(|m| m.to_string()).unwrap_or_else(|| default_message(engine, "commit"));
            let msg = msg.as_str();
            engine.commit_ops(&base_url, ops, msg, b_arg(args, "dry_run", false))
        }
        "put_files" => {
            // Commit multiple files (url -> content or content_base64) atomically in one revision
            let files_obj = args.get("files").and_then(|v| v.as_object()).ok_or("put_files requires 'files' map of url->content")?;
            let mut files = Vec::new();
            for (url, val) in files_obj {
                let bytes = if let Some(s) = val.as_str() {
                    s.as_bytes().to_vec()
                } else if let Some(b64) = val.get("content_base64").and_then(|v| v.as_str()) {
                    base64::engine::general_purpose::STANDARD.decode(b64).map_err(|e| e.to_string())?
                } else {
                    return Err(format!("invalid entry for {} in files", url));
                };
                files.push((url.clone(), bytes));
            }
            let base_rev = i_arg(args, "base_rev", -1);
            { let m = s_arg(args, "message").map(|x| x.to_string()).unwrap_or_else(|| default_message(engine, "put_files")); engine.commit_files(&files, &m, base_rev, b_arg(args, "dry_run", false)) }
        }
        "merge" => {
            if b_arg(args, "review", false) {
                return crate::review::create_review_tool(engine, args);
            }
            let src = s_arg(args, "src_url").or_else(|| s_arg(args, "source")).ok_or("merge requires 'src_url'")?;
            let dst = s_arg(args, "dst_url").or_else(|| s_arg(args, "target")).ok_or("merge requires 'dst_url'")?;
            let mode = s_arg(args, "mode").unwrap_or("zero_wc");
            let revs: Vec<i64> = match args.get("revs").and_then(|v| v.as_array()) {
                Some(arr) => arr.iter().filter_map(|x| x.as_i64().or_else(|| x.as_str().and_then(|s| s.parse().ok()))).collect(),
                None => {
                    if let Some(cr) = args.get("rev").and_then(|v| v.as_i64()) {
                        vec![cr]
                    } else if let Some(issue) = s_arg(args, "issue") {
                        let found = engine.find_revs_by_issue_range(src, issue, i_arg(args, "scan_limit", 12000) as i32, i_arg(args, "start_rev", -1), i_arg(args, "end_rev", -1))?;
                        found
                            .get("revisions")
                            .and_then(|r| r.as_array())
                            .map(|arr| arr.iter().filter_map(|r| r.get("rev").and_then(|v| v.as_i64())).collect())
                            .unwrap_or_default()
                    } else {
                        return Err("merge requires 'revs' (array), 'rev', or 'issue'".into());
                    }
                }
            };
            if mode == "sparse_wc" || mode == "native" {
                engine.merge_sparse_wc(
                    src,
                    dst,
                    &revs,
                    b_arg(args, "commit", false),
                    b_arg(args, "dry_run", true),
                    &s_arg(args, "message").map(|x| x.to_string()).unwrap_or_else(|| default_message(engine, "merge")),
                    s_arg(args, "branch_key"),
                    b_arg(args, "keep_wc", true),
                )
            } else {
                let mut include_prefixes = str_list_arg(args, "include_prefixes");
                for p in str_list_arg(args, "include") {
                    include_prefixes.push(p);
                }
                let mut exclude_regexes = str_list_arg(args, "exclude_regexes");
                for r in str_list_arg(args, "exclude") {
                    exclude_regexes.push(r);
                }
                let mut overrides = HashMap::new();
                if let Some(obj) = args.get("resolved_overrides").and_then(|v| v.as_object()) {
                    for (k, v) in obj {
                        if let Some(s) = v.as_str() {
                            overrides.insert(k.clone(), s.to_string());
                        }
                    }
                }
                engine.merge_remote(
                    src,
                    dst,
                    &revs,
                    b_arg(args, "commit", false),
                    b_arg(args, "dry_run", true),
                    s_arg(args, "resolve_policy").unwrap_or("postpone"),
                    b_arg(args, "record_mergeinfo", true),
                    &overrides,
                    &s_arg(args, "message").map(|x| x.to_string()).unwrap_or_else(|| default_message(engine, "merge")),
                    &include_prefixes,
                    &exclude_regexes,
                )
            }
        }
        "find_merge_revs" | "find_issue_revs" => {
            let src = s_arg(args, "src_url").ok_or("find_merge_revs requires 'src_url'")?;
            let issue = s_arg(args, "issue").ok_or("find_merge_revs requires 'issue'")?;
            engine.find_revs_by_issue_range(src, issue, i_arg(args, "scan_limit", 12000) as i32, i_arg(args, "start_rev", -1), i_arg(args, "end_rev", -1))
        }
        "local_wcs" => Ok(engine.local_wc_info_json()),
        "scan_local_wcs" => {
            let roots: Vec<PathBuf> = args
                .get("roots")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_str().map(PathBuf::from)).collect())
                .unwrap_or_default();
            let n = engine.scan_local_wcs(&roots);
            Ok(json!({"wcs_found": n, "wcs": engine.local_wc_info_json()}))
        }
        "sparse_wc_status" => {
            let wc = s_arg(args, "wc_path").map(PathBuf::from).unwrap_or_else(|| {
                let key = s_arg(args, "branch_key").unwrap_or("default");
                engine.sparse_wc_dir_for(key)
            });
            let st = crate::ffi::wc_status(&engine.ctx, &wc, 3)?;
            Ok(json!({"wc_path": wc, "status": st}))
        }
        "sparse_wc_resolve" => {
            let wc = s_arg(args, "wc_path").map(PathBuf::from).unwrap_or_else(|| {
                let key = s_arg(args, "branch_key").unwrap_or("default");
                engine.sparse_wc_dir_for(key)
            });
            let choice = s_arg(args, "choice").unwrap_or("working");
            let paths: Vec<PathBuf> = if let Some(arr) = args.get("paths").and_then(|v| v.as_array()) {
                arr.iter().filter_map(|v| v.as_str().map(PathBuf::from)).collect()
            } else {
                vec![wc.clone()]
            };
            // Safety check: must be inside tool sparse_wc_root
            for p in &paths {
                if !p.starts_with(&engine.sparse_wc_root) {
                    return Err(format!("Refusing to resolve path outside tool sparse_wc_root: {:?}", p));
                }
            }
            crate::ffi::wc_resolve_paths(&engine.ctx, &paths, choice)?;
            Ok(json!({"resolved": true, "paths": paths, "choice": choice}))
        }
        "sparse_wc_commit" => {
            let wc = s_arg(args, "wc_path").map(PathBuf::from).unwrap_or_else(|| {
                let key = s_arg(args, "branch_key").unwrap_or("default");
                engine.sparse_wc_dir_for(key)
            });
            let msg_s = s_arg(args, "message").map(|x| x.to_string()).unwrap_or_else(|| default_message(engine, "sparse_wc")); let msg = msg_s.as_str();
            let st = crate::ffi::wc_status(&engine.ctx, &wc, 3)?;
            let mut conflicted = Vec::new();
            let mut targets = Vec::new();
            for item in &st {
                let text_st = item.get("text").and_then(|v| v.as_str()).unwrap_or("");
                let prop_st = item.get("prop").and_then(|v| v.as_str()).unwrap_or("");
                let node_st = item.get("node").and_then(|v| v.as_str()).unwrap_or("");
                let conf = item.get("conflicted").and_then(|v| v.as_bool()).unwrap_or(false);
                let p = item.get("path").and_then(|v| v.as_str()).unwrap_or("");
                if conf || text_st == "conflicted" || node_st == "conflicted" {
                    conflicted.push(p.to_string());
                }
                if (text_st != "normal" && text_st != "none") || prop_st == "modified" || prop_st == "conflicted" || node_st == "added" || node_st == "deleted" || node_st == "replaced" {
                    targets.push(PathBuf::from(p));
                }
            }
            if !conflicted.is_empty() && (b_arg(args, "resolve_working", false) || b_arg(args, "force_with_conflicts", false)) {
                // Resolve conflict flags by accepting current working file content (already edited by Agent)
                let cpaths: Vec<PathBuf> = conflicted.iter().map(PathBuf::from).collect();
                crate::ffi::wc_resolve_paths(&engine.ctx, &cpaths, "working")?;
                conflicted.clear();
            }
            if !conflicted.is_empty() && !b_arg(args, "force_with_conflicts", false) {
                return Err(format!("sparse WC still has {} conflicted item(s): {:?}. Resolve them in the WC files and write resolved content first.", conflicted.len(), conflicted));
            }
            if targets.is_empty() {
                return Ok(json!({"committed": false, "reason": "no changes in sparse WC"}));
            }
            let anchor = targets.first().and_then(|t| engine.resolve_remote_url_for_local_path(t));
            let res = crate::ffi::wc_commit_with_verify(Some(engine), &engine.ctx, &targets, msg, 3, anchor.as_deref())?;
            if b_arg(args, "cleanup_after_commit", true) {
                // Revert remaining mergeinfo/changelist metadata left in WC so it's clean for next merge
                let _ = crate::ffi::wc_revert(&engine.ctx, &wc, true);
            }
            Ok(json!({"committed": res.get("committed").and_then(|v| v.as_bool()).unwrap_or(true), "commit_info": res, "wc_path": wc}))
        }
        "sparse_wc_reset" => {
            let wc = s_arg(args, "wc_path").map(PathBuf::from).unwrap_or_else(|| {
                let key = s_arg(args, "branch_key").unwrap_or("default");
                engine.sparse_wc_dir_for(key)
            });
            // SAFETY: ONLY revert tool-owned WCs inside engine.sparse_wc_root! Never allow touching user's WCs!
            if !wc.starts_with(&engine.sparse_wc_root) {
                return Err(format!("Refusing to reset WC outside tool-owned sparse_wc_root ({:?})", engine.sparse_wc_root));
            }
            if wc.exists() {
                let _ = crate::ffi::wc_revert(&engine.ctx, &wc, true);
                // Also remove untracked leftovers from merge conflict (.mine, .rOLD, .rNEW files)
                cleanup_unversioned_files(&wc);
            }
            Ok(json!({"reset": true, "wc_path": wc}))
        }
        "clear_cache" => {
            engine.cache.clear_caches()?;
            Ok(json!({"cleared": true}))
        }
        "review_create" => crate::review::create_review_tool(engine, args),
        "review_list" => Ok(crate::review::list_reviews_tool(engine, args)),
        "review_get" => crate::review::get_review_tool(engine, args),
        "review_update" => crate::review::update_review_tool(engine, args),
        "review_dry_run" => crate::review::dry_run_review_tool(engine, args),
        "review_open" => crate::review::open_review_tool(engine, args),
        "review_commit" => crate::review::commit_review_tool(engine, args),
        "review_export" => crate::review::bundle::export_review_bundle_tool(engine, args),
        "review_visualize" => crate::review::review_visualize_tool(engine, args),
        "fix_log" => {
            let target = target_or_default(engine, args, &["url", "target", "path"]);
            let rev = i_arg(args, "rev", -1);
            if rev < 0 {
                return Err("fix_log requires 'rev' (>= 0) and repository/subtree 'url'".into());
            }
            let before_raw = engine.get_rev_log_bytes(&target, rev)?;
            let before_bytes = before_raw.clone().unwrap_or_default();
            let before_info = crate::log_guard::inspect_stored_log_bytes(&before_bytes);
            let has_explicit_msg = s_arg(args, "message").is_some() || s_arg(args, "message_file").is_some();
            let (candidate_log, method) = if has_explicit_msg {
                let m = if let Some(mf) = s_arg(args, "message_file").map(str::trim).filter(|s| !s.is_empty()) {
                    crate::log_guard::read_message_file_strict(mf)?
                } else {
                    crate::log_guard::normalize_log_newlines(s_arg(args, "message").unwrap_or(""))
                };
                (m, "explicit_message".to_string())
            } else {
                let b_auto = b_arg(args, "auto", true);
                if !b_auto {
                    return Err("未提供 message / message_file，且 auto=false。请传入新的 UTF-8 提交说明或设置 auto=true 自动还原可逆乱码。".into());
                }
                let before_s = before_info.get("text").and_then(|v| v.as_str()).unwrap_or("");
                match crate::log_guard::attempt_auto_restore(before_s) {
                    Some((restored, how)) => (restored, how),
                    None => {
                        return Ok(json!({
                            "ok": true, "changed": false, "rev": rev, "url": target,
                            "before": before_info,
                            "message": "未能唯一、可逆地自动还原该乱码（可能包含已丢失字节的 U+FFFD 替换或 '?' 截断）。请确认原始提交意图后显式传入 message 或 UTF-8 无 BOM 的 message_file。",
                        }));
                    }
                }
            };
            crate::log_guard::validate_log_text(&candidate_log)?;
            let cand_norm = crate::log_guard::normalize_log_newlines(&candidate_log);
            let cand_trim = cand_norm.trim_end_matches('\n');
            let before_s_norm = before_info.get("text").and_then(|v| v.as_str()).unwrap_or("").replace("\r\n", "\n");
            let already_ok = before_raw.is_some() && before_s_norm.trim_end_matches('\n') == cand_trim;
            let dry_run = b_arg(args, "dry_run", false);
            if already_ok {
                return Ok(json!({
                    "ok": true, "changed": false, "rev": rev, "url": target, "method": method,
                    "looks_mojibake": before_info.get("looks_mojibake").and_then(|v| v.as_bool()).unwrap_or(false),
                    "before": before_info, "after": before_info,
                    "message": format!("r{} 的 svn:log 已经是预期的 UTF-8 文本，无需修改", rev),
                }));
            }
            if dry_run {
                return Ok(json!({
                    "ok": true, "dry_run": true, "would_change": true, "changed": false,
                    "rev": rev, "url": target, "method": method,
                    "before": before_info,
                    "proposed_log": cand_norm,
                    "message": "预演完成（未写入远端 revprop）。确认后去掉 dry_run 执行修复。",
                }));
            }
            engine.set_rev_log_bytes(&target, rev, &cand_norm, before_raw.as_deref())?;
            let after_raw = engine.get_rev_log_bytes(&target, rev)?;
            let after_info = match after_raw {
                Some(ref b) => crate::log_guard::inspect_stored_log_bytes(b),
                None => json!({"missing": true}),
            };
            let verified = after_raw.as_deref().map(|b| {
                String::from_utf8_lossy(b).replace("\r\n", "\n").trim_end_matches('\n') == cand_trim
            }).unwrap_or(false);
            Ok(json!({
                "ok": true, "changed": true, "verified": verified, "dry_run": false,
                "rev": rev, "url": target, "method": method,
                "looks_mojibake": before_info.get("looks_mojibake").and_then(|v| v.as_bool()).unwrap_or(false),
                "encoding": "UTF-8 (native libsvn revprop, locale-independent)",
                "before": before_info,
                "after": after_info,
                "message": if verified {
                    format!("已将 r{} 的 svn:log 修复为正确的 UTF-8 文本并回读确认一致", rev)
                } else {
                    format!("已提交 r{} 的 svn:log 修改，但回读字节与预期不完全一致（可能被 pre-revprop-change 钩子改写）", rev)
                },
            }))
        }
        _ => Err(format!("unknown tool '{}'", name)),
    }
}

fn merge_kind_arg(args: &Value, kind: &str) -> Value {
    let mut a = args.clone();
    a["kind"] = json!(kind);
    a
}

fn with_kind(args: &Value, kind: &str) -> Value {
    merge_kind_arg(args, kind)
}

pub fn tool_specs() -> Value {
    json!([
        {
            "name": "svn_cat",
            "description": "Read a file's content directly from remote SVN URL without checkout (uses keep-alive RA sessions + SHA1 CAS + optional local WC delta-filtered cache). Supports line_start/line_count and rev.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": {"type": "string"},
                    "rev": {"type": "integer", "default": -1},
                    "line_start": {"type": "integer", "default": 1},
                    "line_count": {"type": "integer", "default": 0}
                },
                "required": ["url"]
            }
        },
        {
            "name": "svn_cat_many",
            "description": "Read multiple remote SVN files in parallel in one call. Returns array of {target, content, rev, source, ms}.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "urls": {"type": "array", "items": {"type": "string"}},
                    "rev": {"type": "integer", "default": -1}
                },
                "required": ["urls"]
            }
        },
        {
            "name": "svn_ls",
            "description": "List directory entries of a remote SVN URL without checkout. Non-recursive by default (sub-millisecond from local index when available, ~20ms remote).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": {"type": "string"},
                    "rev": {"type": "integer", "default": -1}
                },
                "required": ["url"]
            }
        },
        {
            "name": "svn_info",
            "description": "Stat a remote SVN file or directory (existence, kind, size, created_rev, author) without checkout.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": {"type": "string"},
                    "rev": {"type": "integer", "default": -1}
                },
                "required": ["url"]
            }
        },
        {
            "name": "svn_log",
            "description": "Fetch remote SVN commit log entries (with optional changed_paths) without checkout. Useful for incremental sync and finding issue revisions.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": {"type": "string"},
                    "start_rev": {"type": "integer", "default": -1},
                    "end_rev": {"type": "integer", "default": -1},
                    "limit": {"type": "integer", "default": 20},
                    "with_paths": {"type": "boolean", "default": false}
                },
                "required": ["url"]
            }
        },
        {
            "name": "svn_diff",
            "description": "Unified diff between two remote SVN revisions or URLs (cross-branch safe: uses ignore_ancestry + non-git format for directories to avoid false delete/add noise), or a single revision (-c). Pass review=true with url2 to generate a read-only branch_compare review sheet.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": {"type": "string"},
                    "url1": {"type": "string"},
                    "url2": {"type": "string"},
                    "rev1": {"type": "integer"},
                    "rev2": {"type": "integer"},
                    "change_rev": {"type": "integer"},
                    "depth": {"type": "integer", "default": 3, "description": "SVN depth: 0=empty, 1=files, 2=immediates, 3=infinity (default)"},
                    "git": {"type": "boolean", "default": false},
                    "ignore_props": {"type": "boolean", "default": false},
                    "review": {"type": "boolean", "default": false, "description": "Produce a read-only branch_compare review artifact instead of raw diff text"}
                }
            }
        },
        {
            "name": "svn_compare",
            "description": "FAST cross-branch / cross-URL diff for files OR directories (zero checkout). 'auto' mode runs server-side diff_summarize (ignore_ancestry=true, so cherry-picked revisions with identical content are ignored) then fetches ONLY genuinely changed files in parallel via pooled RA sessions — avoids git-format false delete/add blocks. Pass review=true to also produce a branch_compare diff-review artifact and open the browser UI.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url1": {"type": "string", "description": "Base/left URL (file or directory, full URL or repo-relative)"},
                    "url2": {"type": "string", "description": "Compare/right URL (file or directory)"},
                    "subpath": {"type": "string", "description": "Optional subdirectory name (e.g. 'file_sync_manager') or relative path inside BOTH base URLs. Auto-aligns relative paths across branches via local wc.db index (if available) + remote stat instead of crawling thousands of remote directories."},
                    "rev1": {"type": "integer", "default": -1},
                    "rev2": {"type": "integer", "default": -1},
                    "depth": {"type": ["string", "integer"], "default": "infinity", "description": "'infinity'|'immediates'|'files'|'empty' or svn depth int 0..3"},
                    "mode": {"type": "string", "enum": ["auto", "server"], "default": "auto"},
                    "ignore_props": {"type": "boolean", "default": false},
                    "max_fulltext_files": {"type": "integer", "default": 200, "description": "Max changed files to fetch fulltext for in auto mode (falls back to server diff above this)"},
                    "include_diffs": {"type": "boolean", "default": true},
                    "include_unchanged": {"type": "boolean", "default": false},
                    "review": {"type": "boolean", "default": false, "description": "Create a read-only branch_compare review sheet and return review_url"}
                },
                "required": ["url1", "url2"]
            }
        },
        {
            "name": "svn_find_paths",
            "description": "Find files or directories by NAME (regex on entry name) using parallel remote directory listing without checkout — much faster and more accurate than content grep when locating a module/package directory.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": {"type": "string", "description": "Base URL to search under"},
                    "pattern": {"type": "string", "description": "Regex matched against entry name (e.g. '^file_sync_manager$')"},
                    "max_depth": {"type": "integer", "default": 6},
                    "max_results": {"type": "integer", "default": 50},
                    "max_dirs_visited": {"type": "integer", "default": 4000},
                    "exclude_dirs": {"type": "array", "items": {"type": "string"}},
                    "ext": {"type": "string", "description": "Optional file suffix filter, e.g. '.py'"}
                },
                "required": ["url", "pattern"]
            }
        },
        {
            "name": "svn_blame",
            "description": "Annotate remote SVN file lines with revision and author without checkout.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": {"type": "string"},
                    "peg_rev": {"type": "integer", "default": -1},
                    "start_rev": {"type": "integer", "default": -1},
                    "end_rev": {"type": "integer", "default": -1}
                },
                "required": ["url"]
            }
        },
        {
            "name": "svn_proplist",
            "description": "List versioned properties of a remote SVN URL without checkout.",
            "inputSchema": {
                "type": "object",
                "properties": {"url": {"type": "string"}, "rev": {"type": "integer", "default": -1}},
                "required": ["url"]
            }
        },
        {
            "name": "svn_grep",
            "description": "Pure-remote zero-checkout regex content search across SVN files (never reads local WC). Pinned to one HEAD rev. path_pattern matches the path RELATIVE to `url` (e.g. ^(pkg_a|pkg_b/sub)/) with zero-false-negative NFA directory pruning, so cross-directory patterns stay fast and complete. Binary extensions and files > max_file_size (default 2MiB) are skipped and reported in skipped_* counts with `complete` flag; check `complete` or `skipped_large_files` if you need exhaustive certainty.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": {"type": "string", "description": "Remote file or directory SVN URL (full URL recommended)"},
                    "pattern": {"type": "string", "description": "Regex matched against each line of file content"},
                    "path_pattern": {"type": "string", "description": "Regex on file path RELATIVE to `url` (POSIX '/', e.g. '^(core|pkg_a)/' or 'config\\.py$'). Prunes irrelevant remote directories before any file download."},
                    "ext": {"type": "string", "description": "file suffix filter e.g. '.py'"},
                    "exclude_dirs": {"type": "array", "items": {"type": "string"}, "description": "Directory names to skip (e.g. ['Lib','Doc'])"},
                    "max_files": {"type": "integer", "default": 0, "description": "Max candidate files to scan (0 = no cap, recommended to avoid silent truncation)"},
                    "max_hits": {"type": "integer", "default": 200},
                    "max_depth_dirs": {"type": "integer", "default": 0, "description": "Max subdirectory depth to descend (0 = unlimited, default unlimited for zero misses)"},
                    "rev": {"type": "integer", "default": -1, "description": "Revision to scan (-1 = current HEAD)"},
                    "max_file_size": {"type": "integer", "default": 2097152, "description": "Skip files larger than this many bytes before downloading (0 = unlimited)"},
                    "include_binary": {"type": "boolean", "default": false, "description": "Include binary-extension files and NUL-containing files in scan"},
                    "code_only": {"type": "boolean", "default": false, "description": "Skip well-known auto-generated data table dirs (data/, Lib, Doc, openspec, pycharm_debug). Default false = never exclude silently."},
                    "read_mode": {"type": "string", "enum": ["auto", "stream"], "default": "auto", "description": "auto = parallel RA per candidate file (fast & predictable); stream = svndiff directory streaming for dense pure-text dirs"},
                    "case_insensitive": {"type": "boolean", "default": false}
                },
                "required": ["url", "pattern"]
            }
        },
        {
            "name": "svn_edit",
            "description": "Edit a remote SVN file WITHOUT checkout: fetch latest content via RA, apply exact old_text->new_text (unique match) or regex replacement or full content, compute diff, and commit atomically with optimistic concurrency lock (created_rev / expected_rev). Supports dry_run. Zero-WC writes automatically enforce svn:eol-style normalization via native libsvn (CRLF->LF for native/LF, CRLF for CRLF; mixed EOL on native is rejected before commit; binary_md5/skipped binary merges keep exact bytes).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": {"type": "string"},
                    "old_text": {"type": "string"},
                    "new_text": {"type": "string"},
                    "regex": {"type": "string"},
                    "content": {"type": "string", "description": "full replacement file text"},
                    "content_base64": {"type": "string"},
                    "expected_rev": {"type": "integer", "default": -1},
                    "dry_run": {"type": "boolean", "default": false},
                    "review": {"type": "boolean", "default": false, "description": "Set true to NOT commit; instead return review_html_path (self-contained simplified diff HTML) for the user to review offline. Commit later via svn_review_commit(review_file=..., approve_first=true) only after user confirms."},
                    "message": {"type": "string", "description": "UTF-8 commit message (passed directly to libsvn as UTF-8, never through console code pages; mojibake/BOM is rejected)"},
                    "message_file": {"type": "string", "description": "Path to a UTF-8 WITHOUT BOM message file (preferred for Chinese commit logs; rejects BOM/GBK/UTF-16/.ps1). Mutually overrides message."}
                },
                "required": ["url"]
            }
        },
        {
            "name": "svn_commit",
            "description": "Atomically commit multiple zero-WC operations (put/mkdir/rm/cp/propset/propdel) in ONE new revision using native RA commit editor. Automatic parent dir creation and optimistic concurrency checks. Enforces svn:eol-style normalization and UTF-8 log encoding guard (mojibake/BOM rejected even with allow_placeholder; non-dry-run commits verify stored svn:log bytes and auto-repair if altered). For Chinese logs prefer message_file (UTF-8 no BOM) or message (native UTF-8); NEVER run `svn commit -m \"中文\"`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "base_url": {"type": "string"},
                    "ops": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "action": {"type": "string", "enum": ["put", "rm", "mkdir", "cp", "propset", "propdel"]},
                                "path": {"type": "string"},
                                "content": {"type": "string"},
                                "content_base64": {"type": "string"},
                                "src_path": {"type": "string"},
                                "src_rev": {"type": "integer"},
                                "name": {"type": "string"},
                                "value": {"type": "string"},
                                "is_dir": {"type": "boolean"},
                                "base_rev": {"type": "integer"}
                            },
                            "required": ["action", "path"]
                        }
                    },
                    "message": {"type": "string", "description": "UTF-8 commit message (native libsvn UTF-8 revprop write; Chinese is safe here, unlike shell `svn commit -m`). Mojibake or U+FEFF BOM is rejected."},
                    "message_file": {"type": "string", "description": "Optional path to a UTF-8 WITHOUT BOM commit message file (preferred for Chinese logs; generated e.g. via Python open(p,'wb').write(msg.encode('utf-8')), never via .ps1). Takes precedence over message. svn-agent reads it in-process as UTF-8 — no svn.exe --encoding needed."},
                    "review": {"type": "boolean", "default": false, "description": "Set true to produce review_html_path (simplified diff HTML bundle) without committing. Give the .html path to the user; commit later via svn_review_commit(review_file=..., approve_first=true)."},
                    "dry_run": {"type": "boolean", "default": false}
                },
                "required": ["base_url", "ops"]
            }
        },
        {
            "name": "svn_merge",
            "description": "Cherry-pick merge from src_url to dst_url with MINIMAL OR ZERO checkout. mode='zero_wc' (default): pure in-memory 3-way merge (libsvn_diff) + mergeinfo tracking + single atomic commit, zero WC touched. mode='sparse_wc': official svn_client merge engine in isolated tool-owned depth-empty sparse WC (pre-expands only touched files, never user's WCs). dry_run defaults to TRUE - inspect result first, then pass commit=true&dry_run=false.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "src_url": {"type": "string"},
                    "dst_url": {"type": "string"},
                    "revs": {"type": "array", "items": {"type": "integer"}},
                    "rev": {"type": "integer"},
                    "issue": {"type": "string", "description": "issue/ticket number e.g. '12345' to look up revisions by keyword in log messages from src_url"},
                    "mode": {"type": "string", "enum": ["zero_wc", "sparse_wc"], "default": "zero_wc"},
                    "resolve_policy": {"type": "string", "enum": ["postpone", "source", "target"], "default": "postpone"},
                    "resolved_overrides": {"type": "object", "additionalProperties": {"type": "string"}},
                    "include_prefixes": {"type": "array", "items": {"type": "string"}, "description": "Only merge paths starting with these relative prefixes (e.g. ['src/client/ui'])"},
                    "exclude_regexes": {"type": "array", "items": {"type": "string"}, "description": "Exclude paths matching these regexes (e.g. ['^src/.*/generated/'])"},
                    "record_mergeinfo": {"type": "boolean", "default": true},
                    "commit": {"type": "boolean", "default": false},
                    "dry_run": {"type": "boolean", "default": true},
                    "review": {"type": "boolean", "default": false, "description": "Set true to produce review_html_path (self-contained simplified diff HTML bundle, conflict markers visible) and NOT commit. Give the .html path to the user; commit via svn_review_commit(review_file=..., approve_first=true, resolved_overrides=...) after review."},
                    "keep_wc": {"type": "boolean", "default": true, "description": "For mode=sparse_wc: keep the isolated tool-owned sparse WC on disk so Agent can edit conflicted files locally and then call svn_sparse_wc_commit. Reset before each merge so merges are clean."},
                    "message": {"type": "string", "description": "UTF-8 commit message (passed natively to libsvn; Chinese safe; mojibake/BOM rejected)"},
                    "message_file": {"type": "string", "description": "Optional UTF-8 WITHOUT BOM commit message file path (takes precedence over message)"}
                },
                "required": ["src_url", "dst_url"]
            }
        },
        {
            "name": "svn_fix_log",
            "description": "Fix an existing garbled or incorrect SVN commit log message (svn:log revision property) directly via native libsvn UTF-8 revprop writes — ZERO temp files, ZERO shell encoding issues. Pass message or message_file (UTF-8 no BOM); or omit both to auto-restore reversible UTF-8/GBK/Latin-1 mojibake. Always reads back raw svn:log bytes to verify UTF-8 integrity.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": {"type": "string", "description": "Readable repository URL or subtree URL for opening the RA session (any URL in the same repository)"},
                    "rev": {"type": "integer", "description": "Revision number whose svn:log to fix (>= 0)"},
                    "message": {"type": "string", "description": "Correct UTF-8 commit message (native in-process UTF-8 write)"},
                    "message_file": {"type": "string", "description": "Path to a UTF-8 WITHOUT BOM file containing the corrected message (preferred for Chinese logs; rejects BOM/GBK/UTF-16)"},
                    "auto": {"type": "boolean", "default": true, "description": "When neither message nor message_file is given, attempt automatic reversible restoration of mojibake"},
                    "dry_run": {"type": "boolean", "default": false, "description": "Preview proposed log and detection details without writing revprop"}
                },
                "required": ["url", "rev"]
            }
        },
        {
            "name": "svn_find_issue_revs",
            "description": "Find revisions on a source branch whose commit message mentions an issue/ticket number (e.g. #12345), returning revisions that touch the source URL.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "src_url": {"type": "string"},
                    "issue": {"type": "string"},
                    "scan_limit": {"type": "integer", "default": 12000, "description": "Max revision-number span to scan backwards from HEAD (parallel bucketed & cached)"}
                },
                "required": ["src_url", "issue"]
            }
        },
        {
            "name": "svn_sparse_wc_resolve",
            "description": "Mark conflicted files in the tool-owned sparse WC as resolved using current working file content (equivalent to `svn resolve --accept working`) after Agent has edited them. Must pass --accept policy choice explicitly or default 'working'.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "wc_path": {"type": "string"},
                    "branch_key": {"type": "string"},
                    "paths": {"type": "array", "items": {"type": "string"}, "description": "Specific conflicted file paths to resolve; omit to resolve all conflicted items under wc_path"},
                    "choice": {"type": "string", "enum": ["working", "mine-full", "theirs-full", "base"], "default": "working"}
                }
            }
        },
        {
            "name": "svn_sparse_wc_commit",
            "description": "Commit the isolated sparse WC used by svn_merge (mode='sparse_wc') after conflicts have been resolved in its files. Fails safely if any conflicts remain unresolved.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "wc_path": {"type": "string"},
                    "branch_key": {"type": "string"},
                    "message": {"type": "string"},
                    "cleanup_after_commit": {"type": "boolean", "default": true}
                }
            }
        },
        {
            "name": "svn_sparse_wc_status",
            "description": "Show svn status (modified/conflicted files, mergeinfo property changes) inside the tool-owned sparse WC.",
            "inputSchema": {
                "type": "object",
                "properties": {"wc_path": {"type": "string"}, "branch_key": {"type": "string"}}
            }
        },
        {
            "name": "svn_sparse_wc_reset",
            "description": "Revert and clean tool-owned sparse WC only (never touches user working copies).",
            "inputSchema": {
                "type": "object",
                "properties": {"wc_path": {"type": "string"}, "branch_key": {"type": "string"}}
            }
        },
        {
            "name": "svn_stats",
            "description": "Get cache hit rates, RA read counters and cache directory stats.",
            "inputSchema": {"type": "object", "properties": {}}
        },
        {
            "name": "svn_local_wcs",
            "description": "List locally discovered SVN working copies and their URLs/base revisions (read-only, never modifies them).",
            "inputSchema": {"type": "object", "properties": {}}
        },
        {
            "name": "svn_review_create",
            "description": "Create a persistent pre-commit review artifact BEFORE committing to SVN. Always returns review_html_path (self-contained simplified-diff HTML bundle); in Codex it also returns codex_visualize_ref for an inline Codex Visualize diff preview — emit that exact string verbatim on its own line in your FINAL response (not in a code block, not in commentary) to render the diff inline in chat. After user confirms in chat, commit via svn_review_commit(review_file=review_html_path, expected_content_sha256=<content_sha256>, approve_first=true). IMPORTANT for multi-branch / multi-directory changes (e.g. branch A + branch B): prefer ONE kind='ops' review containing all desired changes (ops[].path may be full SVN URLs or paths relative to base_url like '/trunk/...', '/branches/...') — commit engine automatically opens authorized subtree transaction roots and splits into separate per-branch revisions ONLY when common parent dirs are authz-restricted, NEVER failing on unreadable '/branches' or '/'. No manual splitting into multiple wc_local reviews needed. For kind='wc_local', pass include_files to restrict which local modified files are included (avoids unrelated dirty files).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "kind": {"type": "string", "enum": ["edit", "ops", "merge", "sparse_wc_merge", "wc_local", "branch_compare"], "description": "Inferred if omitted (ops present -> ops, dst_url present -> merge, wc_path -> wc_local, else edit)"},
                    "title": {"type": "string"},
                    "message": {"type": "string", "description": "UTF-8 commit message (passed natively to libsvn; mojibake/BOM rejected even with allow_placeholder_message=true)"},
                    "message_file": {"type": "string", "description": "Optional UTF-8 WITHOUT BOM commit message file path (takes precedence over message)"},
                    "url": {"type": "string", "description": "For kind='edit': remote file URL"},
                    "old_text": {"type": "string"},
                    "new_text": {"type": "string"},
                    "regex": {"type": "string"},
                    "content": {"type": "string", "description": "Full new file text (kind='edit')"},
                    "content_base64": {"type": "string"},
                    "expected_rev": {"type": "integer"},
                    "base_url": {"type": "string", "description": "For kind='ops': base URL for relative paths (repo root is fine even if unreadable; paths may also be absolute URLs or ^/repo paths)"},
                    "ops": {"type": "array", "items": {"type": "object"}, "description": "Commit ops: put ({action:'put',path,content|content_base64,base_rev}), rm ({action:'rm',path,base_rev}), mkdir, cp, propset, propdel. Cross-branch absolute URLs supported."},
                    "src_url": {"type": "string", "description": "For merge"},
                    "dst_url": {"type": "string", "description": "For merge"},
                    "revs": {"type": "array", "items": {"type": "integer"}},
                    "rev": {"type": "integer"},
                    "issue": {"type": "string"},
                    "mode": {"type": "string", "enum": ["zero_wc", "sparse_wc"], "default": "zero_wc"},
                    "include_prefixes": {"type": "array", "items": {"type": "string"}},
                    "exclude_regexes": {"type": "array", "items": {"type": "string"}},
                    "resolved_overrides": {"type": "object", "additionalProperties": {"type": "string"}},
                    "wc_path": {"type": "string", "description": "For kind='wc_local': local working copy directory"},
                    "include_files": {"type": "array", "items": {"type": "string"}, "description": "For kind='wc_local': only include these local files (relative to wc_path, filenames, or glob patterns) so unrelated dirty files are never included"},
                    "open": {"type": "boolean", "description": "Pass true to force-open review_html_path in the desktop browser. In Codex (default) a Codex Visualize inline preview is generated instead of opening an external browser; outside Codex default is true."},
                    "html_out": {"type": "string", "description": "Optional custom output path for the self-contained .html review bundle"}
                }
            }
        },
        {
            "name": "svn_review_list",
            "description": "List pending and historical SVN review artifacts with state, file counts, comments count, diff stats and commit revision.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "state": {"type": "string", "description": "Filter by state: pending / approved / committed / rejected / discarded"},
                    "limit": {"type": "integer", "default": 50}
                }
            }
        },
        {
            "name": "svn_review_get",
            "description": "Inspect a review artifact by review_id (local store) OR by review_file (path to a self-contained .html review bundle from any session/machine). Returns per-file diff, base_rev, conflicts and integrity status.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "review_id": {"type": "string"},
                    "review_file": {"type": "string", "description": "Path to a self-contained .html review bundle (alternative to review_id)"},
                    "with_diff": {"type": "boolean", "default": false, "description": "Include unified diff text per file"},
                    "file_id": {"type": "string", "description": "Return only a specific file (e.g. 'f3') with full diff"},
                    "expected_content_sha256": {"type": "string", "description": "Optional content_sha256 to verify review content was not modified before inspection"}
                }
            }
        },
        {
            "name": "svn_review_update",
            "description": "Modify an existing review artifact per human feedback and re-export its simplified self-contained HTML bundle (review_html_path): update commit message, set resolved_overrides {path: full_new_content} to resolve conflicts or revise code, or edit a single file via file_id+content. Use rebuild={...} (or rebuild=true) to recompute fresh diffs for the SAME review_id from updated remote code / new edit params (keeps review_html_path stable and bumps iteration).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "review_id": {"type": "string"},
                    "message": {"type": "string"},
                    "message_file": {"type": "string", "description": "Optional UTF-8 WITHOUT BOM message file path (takes precedence over message)"},
                    "review_note": {"type": "string"},
                    "file_id": {"type": "string"},
                    "content": {"type": "string"},
                    "resolved_overrides": {"type": "object", "additionalProperties": {"type": "string"}},
                    "rebuild": {},
                    "action": {"type": "string", "enum": ["reopen", "approve", "reject"]}
                },
                "required": ["review_id"]
            }
        },
        {
            "name": "svn_review_dry_run",
            "description": "Run server-side transaction dry-run preflight (executes all changes on a server transaction then aborts — ZERO changes committed). Pass either review_id or review_file (path to .html review bundle).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "review_id": {"type": "string"},
                    "review_file": {"type": "string"},
                    "included_files": {"type": "array", "items": {"type": "string"}},
                    "message": {"type": "string"},
                    "expected_content_sha256": {"type": "string", "description": "Optional content_sha256 check when inspecting by review_id"}
                }
            }
        },
        {
            "name": "svn_review_open",
            "description": "Open a review's self-contained diff-only HTML in the browser via file://. Pass review_file (recommended) to open a specific .html directly, or review_id to open its exported HTML bundle. Omit both to return pending reviews with their review_html_path paths.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "review_id": {"type": "string"},
                    "review_file": {"type": "string", "description": "Path to a self-contained .html review bundle"},
                    "open": {"type": "boolean", "default": true}
                }
            }
        },
        {
            "name": "svn_review_commit",
            "description": "Commit a reviewed artifact specified by review_file (path to a self-contained .html review bundle, works across sessions after Codex restart with NO local HTTP server needed) OR review_id. For review_file: verifies embedded SHA-256 + per-file blob SHA-1 integrity, enforces read-only gate, enforces commit-message rules and conflict checks, checks duplicate-commit receipts (same HTML content never commits twice unless force_recommit=true), runs server transaction preflight (abort), then commits atomically with base_rev optimistic locks. Pass approve_first=true ONLY when the user explicitly told you in chat to commit this HTML.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "review_id": {"type": "string"},
                    "review_file": {"type": "string", "description": "Path to self-contained .html review bundle (alternative to review_id)"},
                    "approve_first": {"type": "boolean", "default": false, "description": "Set true only when user explicitly instructed to commit this content"},
                    "message": {"type": "string", "description": "Optional UTF-8 commit message override (native libsvn UTF-8 write; mojibake/BOM rejected)"},
                    "message_file": {"type": "string", "description": "Optional UTF-8 WITHOUT BOM commit message file path (takes precedence over message)"},
                    "included_files": {"type": "array", "items": {"type": "string"}, "description": "Optional subset of file IDs or paths to commit (e.g. ['f1','f3'])"},
                    "expected_content_sha256": {"type": "string", "description": "Optional content_sha256 shown on the reviewed HTML/viz card; reject if content differs (supported for both review_file and review_id)"},
                    "allow_placeholder_message": {"type": "boolean", "default": false},
                    "force_recommit": {"type": "boolean", "default": false, "description": "Override duplicate-commit receipt protection (dangerous; only on explicit user instruction)"}
                }
            }
        },
        {
            "name": "svn_review_export",
            "description": "Export (or re-export) a self-contained single-file .html review bundle from a review_id or an existing review_file. The HTML can be opened offline forever and committed later by passing its path to svn_review_commit(review_file=...).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "review_id": {"type": "string"},
                    "review_file": {"type": "string"},
                    "out": {"type": "string", "description": "Optional output .html file path"}
                }
            }
        },
        {
            "name": "svn_review_visualize",
            "description": "Generate a Codex Visualize inline diff preview (interactive split/inline diff, intraline highlights, prev/next diff jump, and a confirm-commit-to-agent action) for an existing review_file (.html bundle) or review_id, and return codex_visualize_ref. After calling it, emit the returned codex_visualize_ref string verbatim ALONE on its own line (with NO other text on that line, never in a code block, never in commentary) in your FINAL response so Codex renders the preview inline in the conversation.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "review_file": {"type": "string", "description": "Path to a self-contained .html review bundle"},
                    "review_id": {"type": "string", "description": "Review ID in local store (alternative to review_file)"},
                    "codex_thread_id": {"type": "string", "description": "Optional Codex thread id override (auto-detected from Codex MCP _meta / env otherwise)"}
                }
            }
        }
    ])
}

pub fn dispatch_tool_name<'a>(name: &'a str, _args: &Value) -> &'a str {
    match name {
        "svn_cat" => "cat",
        "svn_cat_many" => "cat_many",
        "svn_ls" => "ls",
        "svn_info" => "info",
        "svn_log" => "log",
        "svn_diff" => "diff",
        "svn_compare" => "compare",
        "svn_find_paths" => "find_paths",
        "svn_blame" => "blame",
        "svn_proplist" => "proplist",
        "svn_grep" => "grep",
        "svn_edit" => "edit",
        "svn_commit" => "commit",
        "svn_merge" => "merge",
        "svn_find_issue_revs" => "find_merge_revs",
        "svn_sparse_wc_resolve" => "sparse_wc_resolve",
        "svn_sparse_wc_commit" => "sparse_wc_commit",
        "svn_sparse_wc_status" => "sparse_wc_status",
        "svn_sparse_wc_reset" => "sparse_wc_reset",
        "svn_stats" => "stats",
        "svn_local_wcs" => "local_wcs",
        "svn_review_create" => "review_create",
        "svn_review_list" => "review_list",
        "svn_review_get" => "review_get",
        "svn_review_update" => "review_update",
        "svn_review_dry_run" => "review_dry_run",
        "svn_review_open" => "review_open",
        "svn_review_commit" => "review_commit",
        "svn_review_export" => "review_export",
        "svn_review_visualize" => "review_visualize",
        "svn_fix_log" => "fix_log",
        other => other,
    }
}

fn cleanup_unversioned_files(root: &std::path::Path) {
    // Remove standard svn merge conflict leftover files (*.mine, *.r<digits>) inside tool-owned sparse WC
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for ent in rd.flatten() {
                let p = ent.path();
                let name = ent.file_name().to_string_lossy().to_string();
                if name == ".svn" {
                    continue;
                }
                if p.is_dir() {
                    stack.push(p);
                } else if name.ends_with(".mine") || regex_is_svn_rev_file(&name) {
                    let _ = std::fs::remove_file(&p);
                }
            }
        }
    }
}

fn regex_is_svn_rev_file(name: &str) -> bool {
    if let Some(idx) = name.rfind(".r") {
        return idx > 0 && name[idx + 2..].chars().all(|c| c.is_ascii_digit()) && !name[idx + 2..].is_empty();
    }
    false
}

