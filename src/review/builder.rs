use crate::engine::SvnEngine;
use crate::ffi::{diff_strings, mergeinfo_add_revs, wc_status, CommitOp};
use crate::review::diff::{bytes_to_text, props_diff_from_maps};
use crate::review::store::{FileDraft, ReviewStore};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn resolve_op_url(repo_root: &str, base_url: &str, raw: &str) -> String {
    let r = raw.trim();
    if r.contains("://") {
        return r.trim_end_matches('/').to_string();
    }
    if r.starts_with("^/") {
        return format!("{}{}", repo_root, &r[1..]).trim_end_matches('/').to_string();
    }
    if r.starts_with('/') {
        return format!("{}{}", repo_root, r).trim_end_matches('/').to_string();
    }
    let b = base_url.trim_end_matches('/');
    let rel = r.trim_matches('/');
    if rel.is_empty() {
        b.to_string()
    } else {
        format!("{}/{}", b, rel)
    }
}

fn get_remote_file(engine: &SvnEngine, url: &str) -> Option<(Vec<u8>, i64)> {
    let full_url = engine.normalize_url(url);
    let remote_crev = engine
        .with_read_session_pub(&full_url, |s| s.stat(&full_url, -1))
        .ok()
        .filter(|v| v.get("exists").and_then(|b| b.as_bool()).unwrap_or(false))
        .and_then(|v| v.get("created_rev").and_then(|x| x.as_i64()));
    match engine.with_read_session_pub(&full_url, |s| s.get_file(&full_url, -1)) {
        Ok((bytes, meta)) => {
            let crev = remote_crev
                .or_else(|| meta.get("committed_rev").and_then(|v| v.as_i64()))
                .unwrap_or(-1);
            Some((bytes, crev))
        }
        Err(_) => None,
    }
}

fn get_remote_info(engine: &SvnEngine, url: &str) -> Option<Value> {
    let full_url = engine.normalize_url(url);
    let st = engine.with_read_session_pub(&full_url, |s| s.stat(&full_url, -1)).ok()?;
    if st.get("exists").and_then(|v| v.as_bool()).unwrap_or(false) {
        Some(st)
    } else {
        None
    }
}

fn get_remote_props(engine: &SvnEngine, url: &str) -> HashMap<String, String> {
    match engine.proplist(url, -1) {
        Ok(v) => v
            .as_object()
            .map(|o| {
                o.iter()
                    .filter_map(|(k, val)| val.as_str().map(|s| (k.clone(), s.to_string())))
                    .collect()
            })
            .unwrap_or_default(),
        Err(_) => HashMap::new(),
    }
}

pub fn build_from_ops(store: &ReviewStore, args: &Value) -> Result<Value, String> {
    let engine = &store.engine;
    let base_url = crate::tools::target_or_default(engine, args, &["base_url", "url"]);
    if base_url.is_empty() {
        return Err("ops 审阅需要 base_url（或在 config.json 配置 default_url）".into());
    }
    let base_url = engine.normalize_url(&base_url);
    let ops = args.get("ops").and_then(|v| v.as_array()).cloned().ok_or("create_review(ops) 需要非空 ops 数组")?;
    if ops.is_empty() {
        return Err("ops 数组不能为空".into());
    }

    let mut map: BTreeMap<String, FileDraft> = BTreeMap::new();
    let mut want_remote_read: HashSet<String> = HashSet::new();
    for op in &ops {
        let action = op.get("action").and_then(|v| v.as_str()).unwrap_or("");
        let path_raw = op.get("path").and_then(|v| v.as_str()).unwrap_or("");
        if path_raw.is_empty() {
            return Err("ops 中存在缺少 path 的操作".into());
        }
        let url = resolve_op_url(&engine.repo_root, &base_url, path_raw);
        let path_disp = if url == base_url {
            ".".to_string()
        } else if let Some(s) = url.strip_prefix(&(base_url.clone() + "/")) {
            s.to_string()
        } else {
            url.clone()
        };
        want_remote_read.insert(url.clone());
        map.entry(url.clone()).or_insert_with(|| FileDraft {
            path: path_disp,
            url: url.clone(),
            local_path: String::new(),
            is_dir: false,
            change_hint: String::new(),
            old_bytes: None,
            new_bytes: None,
            base_rev: -1,
            remote_changed_rev: -1,
            conflicted: false,
            src_path: String::new(),
            src_rev: -1,
            prop_changes: Vec::new(),
            comment: String::new(),
        
        ..Default::default()
            });

        let entry = map.get_mut(&url).unwrap();
        match action {
            "put" => {
                let bytes = if let Some(b64) = op.get("content_base64").and_then(|v| v.as_str()) {
                    use base64::Engine;
                    base64::engine::general_purpose::STANDARD.decode(b64).map_err(|e| format!("bad base64: {}", e))?
                } else {
                    op.get("content").and_then(|v| v.as_str()).unwrap_or("").as_bytes().to_vec()
                };
                entry.new_bytes = Some(bytes);
            }
            "rm" => {
                entry.new_bytes = None;
                entry.change_hint = "deleted".to_string();
            }
            "mkdir" => {
                entry.is_dir = true;
                entry.change_hint = "mkdir".to_string();
            }
            "cp" => {
                let src_raw = op.get("src_path").or_else(|| op.get("src_url")).and_then(|v| v.as_str()).unwrap_or("");
                let src_url = resolve_op_url(&engine.repo_root, &base_url, src_raw);
                let src_rev = op.get("src_rev").and_then(|v| v.as_i64()).unwrap_or(-1);
                entry.src_path = src_url.clone();
                entry.src_rev = src_rev;
                if op.get("content").is_none() && op.get("content_base64").is_none() {
                    let fetch_u = src_url.clone();
                    entry.new_bytes = engine
                        .with_read_session_pub(&src_url, |s| {
                            let rel = engine.rel_to_repo(&fetch_u).1;
                            s.get_file(&rel, src_rev).map(|(b, _)| b)
                        })
                        .ok();
                }
            }
            "propset" => {
                let name = op.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let value = op.get("value").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let is_dir = op.get("is_dir").and_then(|v| v.as_bool()).unwrap_or(false);
                entry.is_dir = is_dir;
                entry.prop_changes.push(json!({"name": name, "op": "set", "value": value, "is_dir": is_dir}));
            }
            "propdel" => {
                let name = op.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let is_dir = op.get("is_dir").and_then(|v| v.as_bool()).unwrap_or(false);
                entry.is_dir = is_dir;
                entry.prop_changes.push(json!({"name": name, "op": "del", "is_dir": is_dir}));
            }
            other => return Err(format!("不支持的 action '{}'", other)),
        }
    }

    // Batch remote pre-state fetch (files + props + created_rev), not per-op remote open editor
    let urls: Vec<String> = map.keys().cloned().collect();
    let mut remote_bytes_map: HashMap<String, Option<(Vec<u8>, i64)>> = HashMap::new();
    let mut remote_info_map: HashMap<String, Option<Value>> = HashMap::new();
    let mut remote_props_map: HashMap<String, HashMap<String, String>> = HashMap::new();
    for chunk in urls.chunks(16) {
        std::thread::scope(|sc| {
            let mut handles = Vec::new();
            for u in chunk {
                let uc = u.to_string();
                handles.push(sc.spawn(move || {
                    let fb = get_remote_file(engine, &uc);
                    let inf = get_remote_info(engine, &uc);
                    let props = if inf.is_some() { get_remote_props(engine, &uc) } else { HashMap::new() };
                    (uc, fb, inf, props)
                }));
            }
            for h in handles {
                if let Ok((u, fb, inf, props)) = h.join() {
                    remote_bytes_map.insert(u.clone(), fb);
                    remote_info_map.insert(u.clone(), inf);
                    remote_props_map.insert(u, props);
                }
            }
        });
    }

    let mut drafts = Vec::new();
    for (_, mut d) in map {
        let rb = remote_bytes_map.get(&d.url).cloned().flatten();
        let inf = remote_info_map.get(&d.url).cloned().flatten();
        if inf.is_some() {
            d.old_bytes = rb.as_ref().map(|(b, _)| b.clone());
            d.base_rev = rb.as_ref().map(|(_, r)| *r).unwrap_or_else(|| inf.as_ref().and_then(|i| i.get("created_rev").and_then(|v| v.as_i64())).unwrap_or(-1));
            d.remote_changed_rev = d.base_rev;
            d.is_dir = inf.as_ref().and_then(|i| i.get("kind").and_then(|v| v.as_i64())) == Some(2);
        } else {
            d.old_bytes = None;
            d.base_rev = -1;
            d.remote_changed_rev = -1;
        }
        if let Some(base_rev_in_op) = op_base_rev_override(&ops, &base_url, &engine.repo_root, &d.url) {
            d.base_rev = base_rev_in_op;
        }
        if d.new_bytes.is_none() && d.change_hint != "deleted" {
            // Pure propset/mkdir on existing node keeps file content
            if d.old_bytes.is_some() {
                d.new_bytes = d.old_bytes.clone();
            } else if d.is_dir {
                d.new_bytes = None;
            }
        }
        if d.change_hint.is_empty() {
            if d.old_bytes.is_none() && d.new_bytes.is_some() && !d.is_dir {
                d.change_hint = "added".to_string();
            } else if !d.src_path.is_empty() {
                d.change_hint = "copied".to_string();
            } else if d.old_bytes != d.new_bytes {
                d.change_hint = "modified".to_string();
            } else if !d.prop_changes.is_empty() {
                d.change_hint = "props".to_string();
            }
        }
        if d.is_dir {
            d.path = format!("{}/", d.path.trim_end_matches('/'));
        }
        if !d.prop_changes.is_empty() {
            let old_p = remote_props_map.get(&d.url).cloned().unwrap_or_default();
            let mut new_p = old_p.clone();
            for pc in &d.prop_changes {
                let name = pc.get("name").and_then(|v| v.as_str()).unwrap_or("");
                if pc.get("op").and_then(|v| v.as_str()) == Some("del") {
                    new_p.remove(name);
                } else {
                    new_p.insert(name.to_string(), pc.get("value").and_then(|v| v.as_str()).unwrap_or("").to_string());
                }
            }
            let (pitems, _) = props_diff_from_maps(&old_p, &new_p);
            d.prop_changes = pitems;
        }
        drafts.push(d);
    }

    let kind = if args.get("kind").and_then(|v| v.as_str()) == Some("edit") { "edit" } else { "ops" };
    let spec = json!({
        "title": args.get("title").and_then(|v| v.as_str()).unwrap_or(if kind == "edit" { "远程文件修改" } else { "零 Checkout 批量提交" }),
        "message": args.get("message").map(|v| v.as_str().unwrap_or("").to_string()).unwrap_or_else(|| default_placeholder_or(engine, "commit")),
        "kind": kind,
        "base_url": base_url,
    });
    store.create_from_drafts(&spec, drafts, json!({"raw_ops": ops}))
}

fn op_base_rev_override(ops: &[Value], base_url: &str, repo_root: &str, target_url: &str) -> Option<i64> {
    for op in ops {
        let p = op.get("path").and_then(|v| v.as_str()).unwrap_or("");
        if resolve_op_url(repo_root, base_url, p) == target_url {
            if let Some(br) = op.get("base_rev").and_then(|v| v.as_i64()) {
                if br >= 0 {
                    return Some(br);
                }
            }
        }
    }
    None
}

pub fn build_from_edit(store: &ReviewStore, args: &Value) -> Result<Value, String> {
    let engine = &store.engine;
    let url = args
        .get("url")
        .or_else(|| args.get("path"))
        .and_then(|v| v.as_str())
        .ok_or("create_review(edit) 需要 url")?;
    let url = engine.normalize_url(url);
    let (current_bytes, _eff_rev, meta, _src) = engine.cat_inner(&url, -1, false)?;
    let committed_rev = meta.get("committed_rev").and_then(|v| v.as_i64()).unwrap_or(_eff_rev);
    let expected_rev = args.get("expected_rev").and_then(|v| v.as_i64()).unwrap_or(-1);
    let base_for_lock = if expected_rev >= 0 { expected_rev } else { committed_rev };
    if expected_rev >= 0 && committed_rev > expected_rev {
        return Err(format!("文件已被他人修改：当前 created_rev={} > expected_rev={}，请先重读最新代码再改", committed_rev, expected_rev));
    }

    let new_bytes = if let Some(b64) = args.get("content_base64").and_then(|v| v.as_str()) {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD.decode(b64).map_err(|e| format!("bad base64: {}", e))?
    } else if let Some(full) = args.get("content").and_then(|v| v.as_str()) {
        full.as_bytes().to_vec()
    } else if let Some(re) = args.get("regex").and_then(|v| v.as_str()) {
        let new_t = args.get("new_text").and_then(|v| v.as_str()).unwrap_or("");
        let text = String::from_utf8(current_bytes.clone()).map_err(|_| "非 UTF-8 文件请用 content 全文或 content_base64 修改".to_string())?;
        let regex = regex::Regex::new(re).map_err(|e| format!("正则无效: {}", e))?;
        if regex.find_iter(&text).count() == 0 {
            return Err(format!("正则 '{}' 没有匹配到任何内容", re));
        }
        regex.replace_all(&text, new_t).into_owned().into_bytes()
    } else if let Some(old) = args.get("old_text").and_then(|v| v.as_str()) {
        let new_t = args.get("new_text").and_then(|v| v.as_str()).unwrap_or("");
        if old.is_empty() {
            return Err("old_text 不能为空（全文替换请用 content）".into());
        }
        let text = String::from_utf8(current_bytes.clone()).map_err(|_| "非 UTF-8 文件请用 content 全文或 content_base64 修改".to_string())?;
        let cnt = text.matches(old).count();
        if cnt != 1 {
            return Err(format!("old_text 需要唯一匹配，但在文件中出现 {} 次（请补充更多上下文行）", cnt));
        }
        text.replacen(old, new_t, 1).into_bytes()
    } else {
        return Err("edit 审阅需要提供 old_text+new_text / regex / content 之一".into());
    };

    let name_only = url.rsplit('/').next().unwrap_or("file");
    let draft = FileDraft {
        path: name_only.to_string(),
        url: url.clone(),
        local_path: String::new(),
        is_dir: false,
        change_hint: "modified".to_string(),
        old_bytes: Some(current_bytes),
        new_bytes: Some(new_bytes),
        base_rev: base_for_lock,
        remote_changed_rev: committed_rev,
        conflicted: false,
        src_path: String::new(),
        src_rev: -1,
        prop_changes: Vec::new(),
        comment: String::new(),
    
    ..Default::default()
            };
    let spec = json!({
        "title": args.get("title").and_then(|v| v.as_str()).map(|s| s.to_string()).unwrap_or_else(|| format!("修改 {}", name_only)),
        "message": args.get("message").map(|v| v.as_str().unwrap_or("").to_string()).unwrap_or_else(|| default_placeholder_or(engine, "edit")),
        "kind": "edit",
        "base_url": url.rsplit_once('/').map(|(d, _)| d.to_string()).unwrap_or_else(|| url.clone()),
    });
    store.create_from_drafts(&spec, vec![draft], json!({"url": url}))
}

pub fn build_from_merge(store: &ReviewStore, args: &Value) -> Result<Value, String> {
    let engine = &store.engine;
    let src = args.get("src_url").or_else(|| args.get("src")).and_then(|v| v.as_str()).ok_or("merge review 需要 src_url")?;
    let dst = args.get("dst_url").or_else(|| args.get("dst")).and_then(|v| v.as_str()).ok_or("merge review 需要 dst_url")?;
    let revs: Vec<i64> = match args.get("revs").and_then(|v| v.as_array()) {
        Some(arr) => arr.iter().filter_map(|x| x.as_i64().or_else(|| x.as_str().and_then(|s| s.parse().ok()))).collect(),
        None => {
            if let Some(r) = args.get("rev").and_then(|v| v.as_i64()) {
                vec![r]
            } else if let Some(issue) = args.get("issue").and_then(|v| v.as_str()) {
                let found = engine.find_revs_by_issue_range(src, issue, args.get("scan_limit").and_then(|v| v.as_i64()).unwrap_or(12000) as i32, args.get("start_rev").and_then(|v| v.as_i64()).unwrap_or(-1), args.get("end_rev").and_then(|v| v.as_i64()).unwrap_or(-1))?;
                found.get("revisions").and_then(|r| r.as_array()).map(|a| a.iter().filter_map(|x| x.get("rev").and_then(|v| v.as_i64())).collect()).unwrap_or_default()
            } else {
                return Err("merge review 需要 revs 数组或 rev 或 issue".into());
            }
        }
    };
    if revs.is_empty() {
        return Err("没有可合并的 revision（可能已被 mergeinfo 记录或输入为空）".into());
    }
    let src_url = engine.normalize_url(src);
    let dst_url = engine.normalize_url(dst);
    let mode = args.get("mode").and_then(|v| v.as_str()).unwrap_or("zero_wc");
    let message = args.get("message").and_then(|v| v.as_str()).map(|s| s.to_string()).unwrap_or_else(|| {
        let list = revs.iter().map(|r| r.to_string()).collect::<Vec<_>>().join(",");
        let pfx = engine.config.message_placeholder.as_deref().map(|p| format!("{} ", p)).unwrap_or_default();
        format!("{}merge r{} from {}", pfx, list, src_url.rsplit('/').next().unwrap_or("branch"))
    });
    let title = args
        .get("title")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("合并 r{} ({} → {})", format_revs_short(&revs), short_branch(&src_url), short_branch(&dst_url)));

    if mode == "sparse_wc" || mode == "native" {
        let res = engine.merge_sparse_wc(&src_url, &dst_url, &revs, false, true, &message, args.get("branch_key").and_then(|v| v.as_str()), true)?;
        let wc_path_str = res.get("wc_path").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let wc_path = PathBuf::from(&wc_path_str);
        let mut drafts = Vec::new();
        let status_list = wc_status(&engine.ctx, &wc_path, 3)?;
        for st in &status_list {
            let pstr = st.get("path").and_then(|v| v.as_str()).unwrap_or("");
            let text_st = st.get("text").and_then(|v| v.as_str()).unwrap_or("");
            let prop_st = st.get("prop").and_then(|v| v.as_str()).unwrap_or("");
            let node_st = st.get("node").and_then(|v| v.as_str()).unwrap_or("");
            let is_conf = st.get("conflicted").and_then(|v| v.as_bool()).unwrap_or(false) || text_st == "conflicted";
            if pstr.ends_with(".mine") || is_svn_rev_tmp(pstr) || pstr.contains("\\.svn\\") || pstr.contains("/.svn/") {
                continue;
            }
            let changed = (text_st != "normal" && text_st != "none" && text_st != "unversioned")
                || prop_st == "modified"
                || node_st == "added"
                || node_st == "deleted"
                || node_st == "replaced";
            if !changed && !is_conf {
                continue;
            }
            if st.get("versioned").and_then(|v| v.as_bool()).unwrap_or(true) == false {
                continue;
            }
            let full_p = absolutize(&PathBuf::from(pstr));
            let rel = full_p
                .strip_prefix(&wc_path)
                .map(|r| r.to_string_lossy().replace('\\', "/"))
                .unwrap_or_else(|_| pstr.to_string());
            if rel.is_empty() || rel == ".svn" {
                continue;
            }
            let is_dir = st.get("kind").and_then(|v| v.as_i64()) == Some(2) || full_p.is_dir();
            if is_dir {
                // Only include dir for svn:mergeinfo property change
                let new_props = props_of_local_dir(&full_p);
                let old_props = dir_base_props(engine, &dst_url, &rel);
                if new_props.get("svn:mergeinfo") == old_props.get("svn:mergeinfo") {
                    continue;
                }
                let (pitems, _) = props_diff_from_maps(&old_props, &new_props);
                drafts.push(FileDraft {
                    path: rel.clone(),
                    url: format!("{}/{}", dst_url, rel),
                    local_path: pstr.to_string(),
                    is_dir: true,
                    change_hint: "props".to_string(),
                    old_bytes: None,
                    new_bytes: None,
                    base_rev: -1,
                    remote_changed_rev: -1,
                    conflicted: false,
                    src_path: String::new(),
                    src_rev: -1,
                    prop_changes: pitems,
                    comment: "目录属性变更（svn:mergeinfo）".to_string(),
                
                ..Default::default()
            });
                continue;
            }
            let old_bytes = if node_st == "added" {
                None
            } else {
                let rel_repo = engine.rel_to_repo(&format!("{}/{}", dst_url, rel)).1;
                engine.with_read_session_pub("", |s| s.get_file(&rel_repo, -1).map(|(b, _)| b)).ok()
            };
            let new_bytes = if node_st == "deleted" || text_st == "deleted" {
                None
            } else {
                std::fs::read(&full_p).ok()
            };
            let change_hint = if node_st == "added" {
                "added"
            } else if new_bytes.is_none() {
                "deleted"
            } else {
                "modified"
            };
            drafts.push(FileDraft {
                path: rel.clone(),
                url: format!("{}/{}", dst_url, rel),
                local_path: pstr.to_string(),
                is_dir: false,
                change_hint: change_hint.to_string(),
                old_bytes,
                new_bytes,
                base_rev: -1,
                remote_changed_rev: -1,
                conflicted: is_conf,
                src_path: String::new(),
                src_rev: -1,
                prop_changes: Vec::new(),
                comment: String::new(),
            
            ..Default::default()
            });
        }
        let extra = json!({
            "src_url": src_url,
            "dst_url": dst_url,
            "revs": revs,
            "mode": "sparse_wc",
            "wc_path": wc_path_str,
            "merge_backend": res,
            "sparse_wc_commit": true,
        });
        return store.create_from_drafts(
            &json!({"title": title, "message": message, "kind": "sparse_wc_merge", "base_url": dst_url}),
            drafts,
            extra,
        );
    }

    let mut include_prefixes = str_vec(args.get("include_prefixes")).into_iter().chain(str_vec(args.get("include"))).collect::<Vec<_>>();
    include_prefixes.dedup();
    let mut exclude_regexes = str_vec(args.get("exclude_regexes")).into_iter().chain(str_vec(args.get("exclude"))).collect::<Vec<_>>();
    exclude_regexes.dedup();

    // Run merge in preview mode (commit=false, dry_run=true) which computes work_files + mergeinfo but never touches disk/remote
    let res = engine.merge_remote(
        &src_url,
        &dst_url,
        &revs,
        false,
        true,
        args.get("resolve_policy").and_then(|v| v.as_str()).unwrap_or("postpone"),
        args.get("record_mergeinfo").and_then(|v| v.as_bool()).unwrap_or(true),
        &HashMap::new(),
        &message,
        &include_prefixes,
        &exclude_regexes,
    )?;

    let mut overrides = HashMap::new();
    if let Some(obj) = args.get("resolved_overrides").and_then(|v| v.as_object()) {
        for (k, v) in obj {
            if let Some(s) = v.as_str() {
                overrides.insert(k.clone(), s.as_bytes().to_vec());
            }
        }
    }

    let mut files_map: BTreeMap<String, FileDraft> = BTreeMap::new();
    // Collect all items that need a remote base fetch (including conflict items) and fetch them in parallel.
    let mut base_fetch_urls: Vec<String> = Vec::new();
    if let Some(arr) = res.get("changed_files").and_then(|v| v.as_array()) {
        for item in arr {
            if let Some(u) = item.get("url").and_then(|v| v.as_str()) {
                if !base_fetch_urls.contains(&u.to_string()) {
                    base_fetch_urls.push(u.to_string());
                }
            }
        }
    }
    if let Some(arr) = res.get("conflict_details").and_then(|v| v.as_array()) {
        for c in arr {
            if let Some(rel) = c.get("path").and_then(|v| v.as_str()) {
                let u = format!("{}/{}", dst_url, rel);
                if !base_fetch_urls.contains(&u) {
                    base_fetch_urls.push(u);
                }
            }
        }
    }
    let mut base_map: HashMap<String, Option<(Vec<u8>, i64)>> = HashMap::new();
    let mut bin_base_sizes: HashMap<String, (i64, i64)> = HashMap::new(); // url -> (size, stat_created_rev)
    for chunk in base_fetch_urls.chunks(16) {
        let got: Vec<(String, Option<(Vec<u8>, i64)>, Option<(i64, i64)>)> = std::thread::scope(|scope| {
            let handles: Vec<_> = chunk
                .iter()
                .map(|u| {
                    let uu = u.clone();
                    scope.spawn(move || {
                        let fp = engine.file_fingerprint(&uu, -1).unwrap_or_else(|_| json!({"exists": false}));
                        let exists = fp.get("exists").and_then(|v| v.as_bool()).unwrap_or(false);
                        let size = fp.get("size").and_then(|v| v.as_i64()).unwrap_or(0);
                        let crev = fp.get("stat_created_rev").and_then(|v| v.as_i64()).filter(|r| *r >= 0)
                            .or_else(|| fp.get("created_rev").and_then(|v| v.as_i64()))
                            .unwrap_or(-1);
                        if !exists {
                            return (uu, None, None);
                        }
                        let is_bin = looks_like_binary_path(&uu) || fp.get("mime_type").and_then(|v| v.as_str()).map(|m| m.starts_with("application/octet-stream")).unwrap_or(false);
                        if is_bin {
                            return (uu, None, Some((size, crev)));
                        }
                        let b = engine.cat(&uu, -1).ok().map(|x| x.0);
                        (uu, b.map(|bb| (bb, crev)), Some((size, crev)))
                    })
                })
                .collect();
            handles.into_iter().filter_map(|h| h.join().ok()).collect()
        });
        for (u, v, bs) in got {
            base_map.insert(u.clone(), v);
            if let Some(b) = bs { bin_base_sizes.insert(u, b); }
        }
    }

    if let Some(arr) = res.get("changed_files").and_then(|v| v.as_array()) {
        for item in arr {
            let rel = item.get("path").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let url = item.get("url").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let change = item.get("change").and_then(|v| v.as_str()).unwrap_or("modified");
            let is_bin_item = item.get("binary").and_then(|v| v.as_bool()).unwrap_or(false);
            let last_rev = item.get("meta").and_then(|m| m.get("last_rev")).and_then(|v| v.as_i64()).unwrap_or(-1);
            if is_bin_item {
                let base_rev = item.get("base_rev").and_then(|v| v.as_i64()).unwrap_or(-1);
                let old_sz = item.get("old_size").and_then(|v| v.as_i64()).unwrap_or(0);
                let new_sz = item.get("new_size").and_then(|v| v.as_i64()).unwrap_or(0);
                let s_u = item.get("source_url").and_then(|v| v.as_str()).unwrap_or(&src_url).to_string();
                let s_r = item.get("source_rev").and_then(|v| v.as_i64()).unwrap_or(last_rev);
                files_map.insert(rel.clone(), FileDraft {
                    path: rel,
                    url,
                    is_dir: false,
                    change_hint: change.to_string(),
                    base_rev,
                    remote_changed_rev: base_rev,
                    conflicted: false,
                    src_path: s_u.clone(),
                    src_rev: s_r,
                    comment: format!("二进制文件合并（源 r{}），大小 {} → {} 字节", last_rev, old_sz, new_sz),
                    binary_meta: Some(json!({
                        "is_binary": true,
                        "old_size": old_sz,
                        "new_size": new_sz,
                        "source_url": s_u,
                        "source_rev": s_r,
                    })),
                    ..Default::default()
                });
                continue;
            }
            let base_pair = base_map.get(&url).cloned().flatten();
            let old_bytes = base_pair.as_ref().map(|x| x.0.clone());
            let new_bytes = if change == "deleted" {
                None
            } else if let Some(ov) = overrides.get(&rel) {
                Some(ov.clone())
            } else if let Some(b64) = item.get("new_content_base64").and_then(|v| v.as_str()) {
                use base64::Engine;
                base64::engine::general_purpose::STANDARD.decode(b64).ok()
            } else {
                None
            };
            let base_rev = item.get("base_rev").and_then(|v| v.as_i64()).unwrap_or_else(|| base_pair.as_ref().map(|x| x.1).unwrap_or(-1));
            let comment = if change == "added" {
                format!("源 r{} 新增，合并到目标分支（目标当前不存在此文件）", last_rev)
            } else {
                format!("源 r{} 合并（目标 base_rev r{}）", last_rev, base_rev)
            };
            files_map.insert(
                rel.clone(),
                FileDraft {
                    path: rel,
                    url,
                    local_path: String::new(),
                    is_dir: false,
                    change_hint: change.to_string(),
                    old_bytes,
                    new_bytes,
                    base_rev,
                    remote_changed_rev: base_rev,
                    conflicted: false,
                    src_path: src_url.clone(),
                    src_rev: last_rev,
                    prop_changes: Vec::new(),
                    comment,
                    ..Default::default()
                },
            );
        }
    }
    for (rel, bytes) in &overrides {
        let url = format!("{}/{}", dst_url, rel);
        let base_pair = base_map.get(&url).cloned().flatten();
        let base_rev = base_pair.as_ref().map(|x| x.1).unwrap_or(-1);
        let old_b = base_pair.as_ref().map(|x| x.0.clone());
        let entry = files_map.entry(rel.clone()).or_insert_with(|| FileDraft {
            path: rel.clone(),
            url: url.clone(),
            local_path: String::new(),
            is_dir: false,
            change_hint: "modified".to_string(),
            old_bytes: old_b,
            new_bytes: Some(bytes.clone()),
            base_rev,
            remote_changed_rev: base_rev,
            conflicted: false,
            src_path: String::new(),
            src_rev: -1,
            prop_changes: Vec::new(),
            comment: "手动解决的冲突内容".to_string(),
        
        ..Default::default()
            });
        entry.new_bytes = Some(bytes.clone());
        entry.conflicted = false;
        entry.base_rev = base_rev;
    }

    // Conflict details: never silently auto-commit conflicted items (builder marks them conflicted + included=false
    // for missing-target/binary conflicts so explicit opt-in is required after review).
    let sibling_binary_conflict_dirs: HashSet<String> = res.get("conflict_details").and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter(|c| c.get("is_binary").and_then(|v| v.as_bool()).unwrap_or(false))
                .filter_map(|c| c.get("path").and_then(|v| v.as_str()))
                .map(|p| p.rsplit_once('/').map(|(d, _)| d).unwrap_or("").to_string())
                .collect()
        })
        .unwrap_or_default();
    if let Some(arr) = res.get("conflict_details").and_then(|v| v.as_array()) {
        for c in arr {
            let rel = c.get("path").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if overrides.contains_key(&rel) {
                continue;
            }
            let kind = c.get("kind").and_then(|v| v.as_str()).unwrap_or("text_conflict_markers");
            let is_binary = c.get("is_binary").and_then(|v| v.as_bool()).unwrap_or(false);
            let missing_target = c.get("missing_target").and_then(|v| v.as_bool()).unwrap_or(false);
            let note = c.get("note").and_then(|v| v.as_str()).unwrap_or("合并冲突，请先解决再提交").to_string();
            let url = format!("{}/{}", dst_url, rel);
            let base_pair = base_map.get(&url).cloned().flatten();
            let old_bytes = base_pair.as_ref().map(|x| x.0.clone());
            let (bin_old_sz, bin_base_rev_opt) = bin_base_sizes.get(&url).map(|t| (t.0, Some(t.1))).unwrap_or((old_bytes.as_ref().map(|b| b.len()).unwrap_or(0) as i64, None));
            let base_rev = base_pair.as_ref().map(|x| x.1).filter(|r| *r >= 0).or(bin_base_rev_opt.filter(|r| *r >= 0)).unwrap_or(-1);

            let opt_in_item = is_binary || missing_target;
            let engine_version_companion = !opt_in_item && !is_binary
                && !rel.ends_with(".py")
                && sibling_binary_conflict_dirs.contains(
                    &rel.rsplit_once('/').map(|(d, _)| d).unwrap_or("").to_string(),
                );
            let opt_in_final = opt_in_item || engine_version_companion;
            let last_rev_c = c.get("last_rev").and_then(|v| v.as_i64()).unwrap_or_else(|| c.get("source_rev").and_then(|v| v.as_i64()).unwrap_or(-1));
            let src_url_bin = c.get("source_url").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let src_rev_bin = c.get("source_rev").and_then(|v| v.as_i64()).unwrap_or(last_rev_c);
            let src_sz_bin = c.get("source_size").and_then(|v| v.as_i64()).unwrap_or(0);
            let bmeta = if is_binary {
                Some(json!({
                    "is_binary": true,
                    "old_size": bin_old_sz,
                    "new_size": src_sz_bin,
                    "source_url": if src_url_bin.is_empty() { format!("{}/{}", src_url, rel) } else { src_url_bin },
                    "source_rev": if src_rev_bin >= 0 { src_rev_bin } else { last_rev_c },
                }))
            } else { None };

            let (new_bytes, change_hint) = if engine_version_companion {
                let src_txt = c.get("source_text").and_then(|v| v.as_str()).unwrap_or("").as_bytes().to_vec();
                (if src_txt.is_empty() { old_bytes.clone() } else { Some(src_txt) }, "modified".to_string())
            } else if is_binary {
                (None, "modified".to_string())
            } else if missing_target {
                let src_txt = c.get("source_text").and_then(|v| v.as_str()).unwrap_or("").as_bytes().to_vec();
                (Some(src_txt), "added".to_string())
            } else {
                let content = c.get("content_with_markers").and_then(|v| v.as_str()).unwrap_or("");
                (Some(content.as_bytes().to_vec()), "modified".to_string())
            };
            files_map.insert(rel.clone(), FileDraft {
                path: rel.clone(),
                url: url.clone(),
                local_path: String::new(),
                is_dir: false,
                change_hint,
                old_bytes: if is_binary { None } else { old_bytes.clone() },
                new_bytes,
                base_rev: if missing_target { -1 } else { base_rev },
                remote_changed_rev: base_rev,
                conflicted: !opt_in_final,
                src_path: String::new(),
                src_rev: last_rev_c,
                prop_changes: Vec::new(),
                comment: if engine_version_companion {
                    format!("【待选择·默认未勾选·与同目录二进制配套】同目录二进制文件存在冲突默认未纳入，本配置/版本文件右侧暂显示目标当前内容以保持与目标现有二进制一致。若确认一并切换二进制，请在审阅后告诉 Agent 同时勾选本项与对应二进制文件。")
                } else if is_binary {
                    format!("【待选择·默认未勾选】二进制文件（仅展示变更标记，不内嵌字节）。源 r{}，大小 {} 字节。若确认一并切换为源二进制，请告诉 Agent 勾选此项；若改用本地其他二进制，把本地文件路径告诉 Agent 指定。", src_rev_bin, src_sz_bin)
                } else if opt_in_item {
                    format!("【待选择·默认未勾选】{}（右侧为源对应版本内容，可直接对比；审阅后告诉 Agent 用 included_files 勾选此项即可一并提交）", note)
                } else {
                    format!("【冲突·{}】{}", kind, note)
                },
                binary_meta: bmeta,
                ..Default::default()
            });
        }
    }

    let mut prop_drafts = Vec::new();
    if let Some(mi_new) = res.get("new_mergeinfo").and_then(|v| v.as_str()) {
        let pitems = res
            .get("mergeinfo_prop_changes")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_else(|| {
                let mut old_p = HashMap::new();
                let existing_mi = get_existing_mi_string(engine, &dst_url);
                if !existing_mi.is_empty() {
                    old_p.insert("svn:mergeinfo".to_string(), existing_mi);
                }
                let mut new_p = old_p.clone();
                new_p.insert("svn:mergeinfo".to_string(), mi_new.to_string());
                props_diff_from_maps(&old_p, &new_p).0
            });
        prop_drafts.push(FileDraft {
            path: ".".to_string(),
            url: dst_url.clone(),
            local_path: String::new(),
            is_dir: true,
            change_hint: "props".to_string(),
            old_bytes: None,
            new_bytes: None,
            base_rev: -1,
            remote_changed_rev: -1,
            conflicted: false,
            src_path: String::new(),
            src_rev: -1,
            prop_changes: pitems,
            comment: format!("记录 svn:mergeinfo（已合入版本：{}）", format_revs_short(&revs)),
        
        ..Default::default()
            });
    }
    if let Some(arr) = res.get("extra_dir_props").and_then(|v| v.as_array()) {
        for dp in arr {
            prop_drafts.push(FileDraft {
                path: dp.get("path").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                url: dp.get("url").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                local_path: String::new(),
                is_dir: true,
                change_hint: "props".to_string(),
                old_bytes: None,
                new_bytes: None,
                base_rev: -1,
                remote_changed_rev: -1,
                conflicted: false,
                src_path: String::new(),
                src_rev: -1,
                prop_changes: dp.get("prop_changes").and_then(|v| v.as_array()).cloned().unwrap_or_default(),
                comment: dp.get("comment").and_then(|v| v.as_str()).unwrap_or("目录属性变更").to_string(),
            
            ..Default::default()
            });
        }
    }

    let mut drafts: Vec<FileDraft> = files_map
        .into_values()
        .filter(|d| d.old_bytes != d.new_bytes || d.conflicted || d.binary_meta.is_some() || d.comment.starts_with("【待选择"))
        .collect();
    drafts.extend(prop_drafts);
    let merge_summary = res.get("merge_summary").cloned().unwrap_or_else(|| json!({
        "applied_revs": res.get("applied_revs"),
        "skipped_revs": res.get("skipped_revs"),
        "conflicts": res.get("conflicts"),
        "has_conflicts": res.get("has_conflicts"),
    }));
    let extra = json!({
        "src_url": src_url,
        "dst_url": dst_url,
        "revs": revs,
        "mode": "zero_wc",
        "merge_backend": merge_summary,
        "sparse_wc_commit": false,
    });
    let mut created = store.create_from_drafts(&json!({"title": title, "message": message, "kind": "zero_wc_merge", "base_url": dst_url}), drafts, extra)?;
    if let Ok(mut meta) = store.get_meta(created.get("review_id").and_then(|v| v.as_str()).unwrap_or("")) {
        let mut changed = false;
        if let Some(files) = meta.get_mut("files").and_then(|v| v.as_array_mut()) {
            for f in files.iter_mut() {
                if f.get("comment").and_then(|v| v.as_str()).unwrap_or("").starts_with("【待选择") {
                    f["included"] = json!(false);
                    f["auto_excluded_conflict"] = json!(true);
                    f["conflicted"] = json!(false);
                    changed = true;
                }
            }
        }
        if changed {
            crate::review::store::recompute_flags(&mut meta);
            let _ = store.save_meta(&meta);
        }
    }
    if let Some(obj) = created.as_object_mut() {
        obj.insert("merge_backend".into(), merge_summary);
    }
    Ok(created)
}

pub fn build_from_branch_compare(store: &ReviewStore, args: &Value) -> Result<Value, String> {
    let engine = &store.engine;
    let url1 = args.get("url1").or_else(|| args.get("src_url")).and_then(|v| v.as_str()).ok_or("branch_compare review 需要 url1")?;
    let url2 = args.get("url2").or_else(|| args.get("dst_url")).and_then(|v| v.as_str()).ok_or("branch_compare review 需要 url2")?;
    let depth = crate::compare::parse_depth(args.get("depth"), 3)?;
    let mode = args.get("mode").and_then(|v| v.as_str()).unwrap_or("auto");
    let ignore_props = args.get("ignore_props").and_then(|v| v.as_bool()).unwrap_or(false);
    let max_fulltext = args.get("max_fulltext_files").and_then(|v| v.as_i64()).unwrap_or(200).max(1) as usize;
    let timeout_ms = args.get("timeout_ms").and_then(|v| v.as_i64()).unwrap_or(30000) as i32;
    let cmp = engine.run_compare(
        url1, url2,
        args.get("rev1").and_then(|v| v.as_i64()).unwrap_or(-1),
        args.get("rev2").and_then(|v| v.as_i64()).unwrap_or(-1),
        depth, mode, ignore_props, max_fulltext, timeout_ms,
    )?;
    crate::review::create_review_from_compare(engine, cmp, args)
}

pub fn build_from_wc_local(store: &ReviewStore, args: &Value) -> Result<Value, String> {
    let engine = &store.engine;
    let wc_raw = args.get("wc_path").and_then(|v| v.as_str()).ok_or("wc_local review 需要 wc_path")?;
    let wc_path = PathBuf::from(wc_raw);
    if !wc_path.exists() {
        return Err(format!("路径不存在: {}", wc_raw));
    }
    // Never touch user's WC: only read-only status + read files + read-only wc.db pristine via remote base rev
    let status_list = wc_status(&engine.ctx, &wc_path, 3)?;
    let canonical_wc = absolutize(&wc_path);
    let include_files = str_vec(args.get("include_files")).into_iter().chain(str_vec(args.get("files_filter"))).collect::<Vec<_>>();
    let mut drafts = Vec::new();
    let mut root_url = String::new();
    for st in &status_list {
        let pstr = st.get("path").and_then(|v| v.as_str()).unwrap_or("");
        if pstr.ends_with(".mine") || is_svn_rev_tmp(pstr) {
            continue;
        }
        if st.get("versioned").and_then(|v| v.as_bool()).unwrap_or(true) == false {
            continue;
        }
        let text_st = st.get("text").and_then(|v| v.as_str()).unwrap_or("");
        let node_st = st.get("node").and_then(|v| v.as_str()).unwrap_or("");
        let prop_st = st.get("prop").and_then(|v| v.as_str()).unwrap_or("");
        let is_conf = st.get("conflicted").and_then(|v| v.as_bool()).unwrap_or(false);
        let prop_normal = prop_st == "normal" || prop_st == "none";
        let text_normal = text_st == "normal" || text_st == "none";
        if text_normal && prop_normal && node_st == "normal" && !is_conf {
            continue;
        }
        let full_p = absolutize(&PathBuf::from(pstr));
        let rel = full_p
            .strip_prefix(&canonical_wc)
            .map(|r| r.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| pstr.to_string());
        let rel_clean = if rel == "." { String::new() } else { rel.clone() };
        if !include_files.is_empty() && !matches_include_files(&rel_clean, &full_p.to_string_lossy(), &include_files) {
            continue;
        }
        if root_url.is_empty() && !rel_clean.is_empty() {
            let info = engine.info(pstr, -1);
            let _ = info;
        }
        let (old_bytes, url, base_rev, is_dir) = local_wc_base_and_url(&engine, &full_p, &wc_path);
        if root_url.is_empty() && !url.is_empty() {
            root_url = url.trim_end_matches(&rel_clean).trim_end_matches('/').to_string();
        }
        let new_bytes = if node_st == "deleted" || text_st == "deleted" {
            None
        } else if full_p.is_dir() {
            None
        } else {
            std::fs::read(&full_p).ok()
        };
        let is_dir_flag = full_p.is_dir() || is_dir;
        let change_hint = if is_dir_flag && prop_st != "normal" {
            "props"
        } else if node_st == "added" || text_st == "added" {
            "added"
        } else if new_bytes.is_none() && old_bytes.is_some() {
            "deleted"
        } else {
            "modified"
        };
        let mut prop_items = Vec::new();
        if prop_st == "modified" || prop_st == "conflicted" {
            prop_items.push(json!({"name": "(local WC props)", "action": "modified", "old": "", "new": "本地工作副本属性有改动（提交时由 svn_client_commit 保留）"}));
        }
        drafts.push(FileDraft {
            path: if rel_clean.is_empty() { ".".to_string() } else { rel_clean },
            url,
            local_path: full_p.to_string_lossy().to_string(),
            is_dir: is_dir_flag,
            change_hint: change_hint.to_string(),
            old_bytes,
            new_bytes,
            base_rev,
            remote_changed_rev: base_rev,
            conflicted: is_conf || text_st == "conflicted",
            src_path: String::new(),
            src_rev: -1,
            prop_changes: prop_items,
            comment: String::new(),
        
        ..Default::default()
            });
    }
    let msg = args.get("message").map(|v| v.as_str().unwrap_or("").to_string()).unwrap_or_else(|| default_placeholder_or(engine, "local WC commit"));
    let title = args.get("title").and_then(|v| v.as_str()).map(|s| s.to_string()).unwrap_or_else(|| format!("本地 WC 审阅 ({})", wc_raw));
    store.create_from_drafts(
        &json!({"title": title, "message": msg, "kind": "wc_local", "base_url": root_url}),
        drafts,
        json!({"wc_path": wc_path.to_string_lossy(), "wc_commit": true, "include_files": include_files}),
    )
}

fn matches_include_files(rel: &str, abs_local: &str, filters: &[String]) -> bool {
    let rel_norm = rel.replace('\\', "/").trim_start_matches("./").to_string();
    let rel_lower = rel_norm.to_ascii_lowercase();
    let abs_norm = abs_local.replace('\\', "/");
    let abs_lower = abs_norm.to_ascii_lowercase();
    let base_name = rel_norm.rsplit('/').next().unwrap_or(&rel_norm).to_string();
    for f in filters {
        let ft = f.replace('\\', "/");
        let ft_norm = ft.trim_start_matches("./").trim_end_matches('/');
        if ft_norm.is_empty() { continue; }
        let ftl = ft_norm.to_ascii_lowercase();
        if rel_lower == ftl || rel_lower.ends_with(&format!("/{}", ftl)) || abs_lower.ends_with(&ftl) || base_name.eq_ignore_ascii_case(ft_norm) {
            return true;
        }
        if ftl.contains('*') {
            let pat = ftl.replace('.', "\\.").replace('*', ".*");
            if let Ok(re) = regex::Regex::new(&format!("^{}$", pat)) {
                if re.is_match(&rel_lower) || re.is_match(&abs_lower) { return true; }
            }
        }
    }
    false
}

fn pristine_lookup_direct(full_p: &Path, wc_root_hint: &Path) -> Option<(Option<Vec<u8>>, String, i64, bool)> {
    use rusqlite::{params, Connection, OpenFlags};
    let start = full_p.parent();
    let mut cur = start.map(|p| p.to_path_buf()).or_else(|| wc_root_hint.parent().map(|p| p.to_path_buf()));
    while let Some(d) = cur {
        let wc_db = d.join(".svn").join("wc.db");
        if wc_db.is_file() {
            let real_uri = crate::cache::wc_db_uri(&wc_db);
            if let Ok(conn) = Connection::open_with_flags(&real_uri, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX) {
                conn.busy_timeout(std::time::Duration::from_millis(150)).ok();
                let rel_local = full_p.strip_prefix(&d).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or_default();
                let rel_q = if rel_local == "." { "".to_string() } else { rel_local };
                let row: rusqlite::Result<(String, String, i64, String)> = conn.query_row(
                    "SELECT kind, repos_path, revision, COALESCE(checksum, '') FROM NODES WHERE local_relpath=?1 AND op_depth=0 AND presence='normal' LIMIT 1",
                    params![rel_q],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                );
                let repo_root: String = conn.query_row("SELECT root FROM REPOSITORY LIMIT 1", [], |r| r.get(0)).unwrap_or_default();
                if let Ok((kind, repos_path, revision, checksum)) = row {
                    let url = if repos_path.is_empty() { repo_root.trim_end_matches('/').to_string() } else { format!("{}/{}", repo_root.trim_end_matches('/'), repos_path.trim_start_matches('/')) };
                    if kind == "dir" {
                        return Some((None, url, revision, true));
                    }
                    let sha1 = checksum.strip_prefix("$sha1$").unwrap_or(&checksum).to_string();
                    if sha1.len() == 40 {
                        let pristine = d.join(".svn").join("pristine").join(&sha1[..2]).join(format!("{}.svn-base", sha1));
                        if let Ok(bytes) = std::fs::read(&pristine) {
                            return Some((Some(bytes), url, revision, false));
                        }
                    }
                    return Some((None, url, revision, false));
                } else {
                    let url = if !repo_root.is_empty() {
                        format!("{}/{}", repo_root.trim_end_matches('/'), rel_q)
                    } else { String::new() };
                    return Some((None, url, -1, full_p.is_dir()));
                }
            }
        }
        cur = d.parent().map(|p| p.to_path_buf());
    }
    None
}

fn local_wc_base_and_url(engine: &SvnEngine, full_p: &Path, wc_root: &Path) -> (Option<Vec<u8>>, String, i64, bool) {
    // Direct, zero-network pristine lookup by walking up from full_p to the nearest .svn/wc.db.
    if let Some(res) = pristine_lookup_direct(full_p, wc_root) {
        return res;
    }
    let _ = engine.wc_index.ensure_loaded(&[]);
    let wcs = engine.wc_index.list_wcs();
    for wc in &wcs {
        let wc_root_abs = absolutize(&wc.wc_root);
        let fp_abs = absolutize(full_p);
        if fp_abs.starts_with(&wc_root_abs) {
            let sub_rel = fp_abs.strip_prefix(&wc_root_abs).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or_default();
            let clean = sub_rel.trim_matches('/');
            if full_p.is_dir() {
                let url = if clean.is_empty() { wc.wc_url.clone() } else { format!("{}/{}", wc.wc_url.trim_end_matches('/'), clean) };
                return (None, url, -1, true);
            }
            if let Some(row) = engine.wc_index.query_file(wc, clean) {
                let url = format!("{}/{}", wc.wc_url.trim_end_matches('/'), clean);
                // Fetch exact pristine at file's base revision (changed_revision is last commit rev; wc base_rev or HEAD before local edit)
                let base_rel = engine.rel_to_repo(&url).1;
                let fetched = engine.with_read_session_pub("", |s| {
                    let st = s.stat(&base_rel, -1);
                    let head_rev = st.as_ref().ok().and_then(|v| v.get("created_rev").and_then(|c| c.as_i64())).unwrap_or(-1);
                    s.get_file(&base_rel, if head_rev > 0 { head_rev } else { -1 }).map(|(b, m)| (b, m.get("committed_rev").and_then(|c| c.as_i64()).unwrap_or(-1)))
                });
                if let Ok((bytes, committed_rev)) = fetched {
                    // Only treat remote HEAD content as base when no remote change since checkout? Better: read pristine from .svn/pristine via sha1 hex!
                    let sha1 = row.sha1_hex.clone();
                    if sha1.len() == 40 {
                        let pristine = wc.wc_root.join(".svn").join("pristine").join(&sha1[..2]).join(format!("{}.svn-base", sha1));
                        if let Ok(pbytes) = std::fs::read(&pristine) {
                            return (Some(pbytes), url, committed_rev, false);
                        }
                    }
                    return (Some(bytes), url, committed_rev, false);
                }
                return (None, url, -1, false);
            }
        }
    }
    (None, String::new(), -1, full_p.is_dir())
}

fn absolutize(p: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().map(|c| c.join(p)).unwrap_or_else(|_| p.to_path_buf())
    }
}

fn props_of_local_dir(p: &Path) -> HashMap<String, String> {
    // Read svn:mergeinfo via proplist on a temporary non-WC? Avoid; handled by native wc_commit at submit time.
    let _ = p;
    HashMap::new()
}

fn dir_base_props(engine: &SvnEngine, dst_url: &str, rel: &str) -> HashMap<String, String> {
    get_remote_props(engine, &format!("{}/{}", dst_url, rel))
}

fn get_existing_mi_string(engine: &SvnEngine, dst_url: &str) -> String {
    engine
        .proplist(dst_url, -1)
        .ok()
        .and_then(|v| v.get("svn:mergeinfo").and_then(|s| s.as_str()).map(|s| s.to_string()))
        .unwrap_or_default()
}

fn str_vec(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::Array(a)) => a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect(),
        Some(Value::String(s)) => vec![s.clone()],
        _ => Vec::new(),
    }
}

fn is_svn_rev_tmp(name: &str) -> bool {
    if let Some(idx) = name.rfind(".r") {
        let tail = &name[idx + 2..];
        return !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit());
    }
    false
}

fn short_branch(url: &str) -> String {
    let parts: Vec<&str> = url.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() >= 2 {
        format!("{}/{}", parts[parts.len() - 2], parts[parts.len() - 1])
    } else {
        url.to_string()
    }
}

fn format_revs_short(revs: &[i64]) -> String {
    if revs.len() <= 4 {
        revs.iter().map(|r| r.to_string()).collect::<Vec<_>>().join(", ")
    } else {
        format!("{} 等 {} 个版本", revs[..3].iter().map(|r| r.to_string()).collect::<Vec<_>>().join(", "), revs.len())
    }
}

pub fn apply_unified_diff(base: &[u8], diff_text: &str) -> Vec<u8> {
    if diff_text.trim().is_empty() {
        return base.to_vec();
    }
    let orig: Vec<String> = String::from_utf8_lossy(base).split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l).to_string()).collect();
    let orig = if orig.len() == 1 && orig[0].is_empty() && base.is_empty() { Vec::new() } else { orig };
    let mut out: Vec<String> = Vec::new();
    let mut cursor = 0usize;
    let mut old_no = 0usize;
    let mut in_hunk = false;
    for raw in diff_text.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if line.starts_with("@@") {
            if let Some((os, _, _, _)) = crate::review::diff::parse_hunk_header(line) {
                let target = os.saturating_sub(1);
                while cursor < target && cursor < orig.len() {
                    out.push(orig[cursor].clone());
                    cursor += 1;
                }
                old_no = target;
                in_hunk = true;
            }
            continue;
        }
        if !in_hunk || line.starts_with("--- ") || line.starts_with("+++ ") || line.starts_with("Index:") || line.starts_with("Property changes") {
            continue;
        }
        if line.starts_with('\\') {
            continue;
        }
        if let Some(rest) = line.strip_prefix('+') {
            out.push(rest.to_string());
        } else if line.strip_prefix('-').is_some() {
            if old_no < orig.len() {
                old_no += 1;
            }
            cursor = cursor.max(old_no);
        } else {
            let body = line.strip_prefix(' ').unwrap_or(line);
            out.push(body.to_string());
            if old_no < orig.len() {
                old_no += 1;
            }
            cursor = cursor.max(old_no);
        }
    }
    while cursor < orig.len() {
        out.push(orig[cursor].clone());
        cursor += 1;
    }
    out.join("\n").into_bytes()
}

fn default_placeholder_or(engine: &SvnEngine, kind: &str) -> String {
    crate::tools::default_message(engine, if kind.is_empty() { "change" } else { kind })
}

fn looks_like_binary_path(u: &str) -> bool {
    let l = u.to_lowercase();
    let ext = l.rsplit('.').next().unwrap_or("");
    matches!(ext, "exe" | "dll" | "pdb" | "lib" | "so" | "png" | "jpg" | "jpeg" | "dds" | "zip" | "7z" | "pak" | "bin" | "dat" | "ttf" | "woff" | "woff2" | "fbx" | "csb" | "fcsb" | "anim")
}
