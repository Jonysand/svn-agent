use crate::engine::SvnEngine;
use crate::ffi::{diff_strings, diff_summarize, diff_urls};
use crate::review::store::FileDraft;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

pub fn parse_depth(v: Option<&Value>, default_svn_depth: i32) -> Result<i32, String> {
    match v {
        None | Some(Value::Null) => Ok(default_svn_depth),
        Some(Value::Number(n)) => {
            let d = n.as_i64().unwrap_or(default_svn_depth as i64) as i32;
            if (-2..=3).contains(&d) {
                Ok(d)
            } else {
                Err(format!("invalid svn depth number {} (expected -2..=3)", d))
            }
        }
        Some(Value::String(s)) => parse_depth_str(s, default_svn_depth),
        _ => Err("depth must be a string or integer".into()),
    }
}

pub fn parse_depth_str(s: &str, _default_svn_depth: i32) -> Result<i32, String> {
    match s.trim().to_ascii_lowercase().as_str() {
        "empty" => Ok(0),
        "files" => Ok(1),
        "immediates" => Ok(2),
        "infinity" | "inf" | "recursive" | "all" => Ok(3),
        "unknown" | "default" => Ok(-2),
        other => match other.parse::<i32>() {
            Ok(n) if (-2..=3).contains(&n) => Ok(n),
            _ => Err(format!("unknown depth '{}' (use infinity|immediates|files|empty)", s)),
        },
    }
}

pub fn depth_word(d: i32) -> &'static str {
    match d {
        0 => "empty",
        1 => "files",
        2 => "immediates",
        3 => "infinity",
        _ => "unknown",
    }
}

pub struct CompareFile {
    pub path: String,
    pub url1: Option<String>,
    pub url2: Option<String>,
    pub change: String,
    pub prop_changed: bool,
    pub prop_changes: Vec<Value>,
    pub old_bytes: Option<Vec<u8>>,
    pub new_bytes: Option<Vec<u8>>,
    pub diff: String,
}

pub struct CompareResult {
    pub url1: String,
    pub url2: String,
    pub rev1: i64,
    pub rev2: i64,
    pub depth: i32,
    pub is_file: bool,
    pub mode_used: String,
    pub summary_total_items: usize,
    pub props_only_dirs: Vec<String>,
    pub files: Vec<CompareFile>,
    pub timing_ms: f64,
    pub summarize_ms: f64,
    pub fetch_ms: f64,
    pub note: String,
}

impl CompareResult {
    pub fn to_summary_json(&self, include_diffs: bool, include_unchanged: bool) -> Value {
        let server_mode = self.mode_used == "server_diff7";
        let files: Vec<Value> = self.files.iter().filter(|f| {
            include_unchanged || server_mode || f.change != "modified" || f.old_bytes != f.new_bytes || f.prop_changed
        }).map(|f| {
            let has_text_changes = if server_mode { true } else { f.old_bytes != f.new_bytes };
            let mut v = json!({
                "path": f.path,
                "url1": f.url1,
                "url2": f.url2,
                "change": f.change,
                "prop_changed": f.prop_changed,
                "has_text_changes": has_text_changes,
                "old_size": f.old_bytes.as_ref().map(|b| b.len()).unwrap_or(0),
                "new_size": f.new_bytes.as_ref().map(|b| b.len()).unwrap_or(0),
            });
            if include_diffs {
                v["diff"] = json!(f.diff);
            }
            v
        }).collect();
        json!({
            "url1": self.url1,
            "url2": self.url2,
            "rev1": self.rev1,
            "rev2": self.rev2,
            "depth": depth_word(self.depth),
            "is_file": self.is_file,
            "mode_used": self.mode_used,
            "files_count": files.len(),
            "summary_total_items": self.summary_total_items,
            "props_only_dirs": self.props_only_dirs,
            "files": files,
            "timing_ms": (self.timing_ms * 10.0).round() / 10.0,
            "timing_breakdown_ms": {
                "summarize_ms": (self.summarize_ms * 10.0).round() / 10.0,
                "fetch_ms": (self.fetch_ms * 10.0).round() / 10.0,
            },
            "note": self.note,
        })
    }

    pub fn to_drafts(&self) -> Vec<FileDraft> {
        self.files.iter().filter(|f| {
            f.change != "modified" || f.old_bytes != f.new_bytes || f.prop_changed
        }).map(|f| {
            let u2 = f.url2.clone().or_else(|| f.url1.clone()).unwrap_or_default();
            FileDraft {
                path: f.path.clone(),
                url: u2,
                local_path: String::new(),
                is_dir: false,
                change_hint: f.change.clone(),
                old_bytes: f.old_bytes.clone(),
                new_bytes: f.new_bytes.clone(),
                base_rev: self.rev1,
                remote_changed_rev: self.rev2,
                conflicted: false,
                src_path: String::new(),
                src_rev: -1,
                prop_changes: f.prop_changes.clone(),
                comment: format!("url1 (base): {} | url2 (compare): {} | rev1={} rev2={}", self.url1, self.url2, self.rev1, self.rev2),
            
            ..Default::default()
            }
        }).collect()
    }

    /// Ensure file byte pairs are loaded (needed by Review UI for side-by-side + intraline highlighting).
    pub fn hydrate_bytes(&mut self, engine: &SvnEngine) {
        let tasks: Vec<(usize, Option<String>, Option<String>, String)> = self.files.iter().enumerate()
            .filter(|(_, f)| f.old_bytes.is_none() && f.new_bytes.is_none() && f.change != "deleted")
            .map(|(i, f)| (i, f.url1.clone(), f.url2.clone(), f.change.clone()))
            .collect();
        if tasks.is_empty() {
            return;
        }
        let r1 = self.rev1;
        let r2 = self.rev2;
        let results: Arc<Mutex<HashMap<usize, (Option<Vec<u8>>, Option<Vec<u8>>)>>> = Arc::new(Mutex::new(HashMap::new()));
        let next = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        std::thread::scope(|scope| {
            for _ in 0..tasks.len().min(16) {
                let next = next.clone();
                let results = results.clone();
                let tasks = &tasks;
                scope.spawn(move || loop {
                    let pos = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if pos >= tasks.len() { break; }
                    let (idx, u1, u2, ch) = &tasks[pos];
                    let b1 = match u1 {
                        Some(u) if ch != "added" => engine.with_session_at(u, |ra| ra.get_file(u, r1)).ok().map(|x| x.0),
                        _ => None,
                    };
                    let b2 = match u2 {
                        Some(u) if ch != "deleted" => engine.with_session_at(u, |ra| ra.get_file(u, r2)).ok().map(|x| x.0),
                        _ => None,
                    };
                    results.lock().unwrap().insert(*idx, (b1, b2));
                });
            }
        });
        let g = results.lock().unwrap();
        for (idx, (b1, b2)) in g.iter() {
            self.files[*idx].old_bytes = b1.clone();
            self.files[*idx].new_bytes = b2.clone();
        }
    }
}

impl SvnEngine {
    pub fn run_compare(
        &self,
        url1: &str,
        url2: &str,
        rev1: i64,
        rev2: i64,
        depth: i32,
        mode: &str,
        ignore_props: bool,
        max_fulltext_files: usize,
        timeout_ms: i32,
    ) -> Result<CompareResult, String> {
        let total_t0 = Instant::now();
        let u1 = self.normalize_url(url1);
        let u2 = self.normalize_url(url2);

        let (st1, st2) = std::thread::scope(|s| {
            let h1 = s.spawn(|| self.with_session_at(&u1, |ra| ra.stat(&u1, rev1)));
            let h2 = s.spawn(|| self.with_session_at(&u2, |ra| ra.stat(&u2, rev2)));
            (h1.join().unwrap_or_else(|_| Err("stat thread panicked".into())), h2.join().unwrap_or_else(|_| Err("stat thread panicked".into())))
        });
        let stat1 = st1.unwrap_or(json!({"exists": false}));
        let stat2 = st2.unwrap_or(json!({"exists": false}));
        let exists1 = stat1.get("exists").and_then(|v| v.as_bool()).unwrap_or(false);
        let exists2 = stat2.get("exists").and_then(|v| v.as_bool()).unwrap_or(false);
        if !exists1 && !exists2 {
            return Err(format!("两个目标在指定 revision 都不存在：{} / {}", u1, u2));
        }
        let kind1 = stat1.get("kind").and_then(|v| v.as_i64()).unwrap_or(0);
        let kind2 = stat2.get("kind").and_then(|v| v.as_i64()).unwrap_or(0);

        let fixed_r1 = if rev1 >= 0 { rev1 } else { self.head_rev_for(&u1, false)? };
        let fixed_r2 = if rev2 >= 0 { rev2 } else { self.head_rev_for(&u2, false)? };

        let single_file = (kind1 == 1 || !exists1) && (kind2 == 1 || !exists2);
        if single_file {
            let b1 = if exists1 {
                Some(self.with_session_at(&u1, |ra| ra.get_file(&u1, fixed_r1).map(|(b, _)| b))?)
            } else { None };
            let b2 = if exists2 {
                Some(self.with_session_at(&u2, |ra| ra.get_file(&u2, fixed_r2).map(|(b, _)| b))?)
            } else { None };
            let change = if !exists1 { "added" } else if !exists2 { "deleted" } else { "modified" };
            let label = single_file_label(&u1, &u2);
            let diff_text = diff_strings(b1.as_deref().unwrap_or(&[]), b2.as_deref().unwrap_or(&[]), &format!("a/{}", label), &format!("b/{}", label)).unwrap_or_default();
            return Ok(CompareResult {
                url1: u1.clone(), url2: u2.clone(), rev1: fixed_r1, rev2: fixed_r2, depth,
                is_file: true, mode_used: "single_file".into(), summary_total_items: 1, props_only_dirs: Vec::new(),
                files: vec![CompareFile {
                    path: label,
                    url1: if exists1 { Some(u1.clone()) } else { None },
                    url2: if exists2 { Some(u2.clone()) } else { None },
                    change: change.into(),
                    prop_changed: false,
                    prop_changes: Vec::new(),
                    old_bytes: b1, new_bytes: b2, diff: diff_text,
                }],
                timing_ms: total_t0.elapsed().as_secs_f64() * 1000.0, summarize_ms: 0.0, fetch_ms: 0.0,
                note: String::new(),
            });
        }

        // For directory comparison, also fetch props diff of directories from unified diff if !ignore_props
        // via server mode, or attach directory props via summarize + proplist diff in auto mode.
        if mode != "server" {
            let sum_t0 = Instant::now();
            let sum_res = diff_summarize(&self.ctx, &u1, fixed_r1, &u2, fixed_r2, depth, true, timeout_ms);
            if let Ok(sum_v) = sum_res {
                let summarize_ms = sum_t0.elapsed().as_secs_f64() * 1000.0;
                let items = sum_v.get("items").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                let file_items: Vec<Value> = items.iter().filter(|it| {
                    it.get("node_kind").and_then(|v| v.as_i64()).unwrap_or(0) != 2
                }).cloned().collect();
                let dir_items: Vec<Value> = items.iter().filter(|it| {
                    it.get("node_kind").and_then(|v| v.as_i64()).unwrap_or(0) == 2
                }).cloned().collect();

                if file_items.len() <= max_fulltext_files {
                    let fetch_t0 = Instant::now();
                    let fetched = self.fetch_compare_pairs(&u1, &u2, fixed_r1, fixed_r2, &file_items, !ignore_props);
                    let fetch_ms = fetch_t0.elapsed().as_secs_f64() * 1000.0;
                    let mut props_only_dirs: Vec<String> = Vec::new();
                    let mut dir_prop_changes: HashMap<String, Vec<Value>> = HashMap::new();
                    if !ignore_props && !dir_items.is_empty() {
                        // Fetch props only for the (usually few) directories reported by summarize
                        let pairs: Vec<Value> = dir_items.clone();
                        let dres = self.fetch_dir_props_diff(&u1, &u2, fixed_r1, fixed_r2, &pairs);
                        for (p, items_p) in dres {
                            if !items_p.is_empty() {
                                dir_prop_changes.insert(p.clone(), items_p);
                                props_only_dirs.push(p);
                            }
                        }
                    }
                    return Ok(CompareResult {
                        url1: u1, url2: u2, rev1: fixed_r1, rev2: fixed_r2, depth,
                        is_file: false, mode_used: "summarize_then_parallel_fulltext".into(),
                        summary_total_items: items.len(),
                        props_only_dirs,
                        files: fetched,
                        timing_ms: total_t0.elapsed().as_secs_f64() * 1000.0,
                        summarize_ms, fetch_ms,
                        note: if dir_prop_changes.is_empty() { String::new() } else { format!("{} 个目录存在属性差异（如 svn:mergeinfo），见 props_only_dirs", dir_prop_changes.len()) },
                    });
                }
            }
        }

        // Server-side unified diff (git=false + ignore_ancestry=true avoids libsvn git-format false add/delete bug).
        let srv_t0 = Instant::now();
        let raw_diff = diff_urls(&self.ctx, &u1, fixed_r1, &u2, fixed_r2, depth, false, ignore_props, Some(true))?;
        let srv_ms = srv_t0.elapsed().as_secs_f64() * 1000.0;
        let sections = split_unified_diff_sections(&raw_diff);
        let mut files_out = Vec::new();
        let mut props_only_dirs = Vec::new();
        for (name, sec, prop_block) in sections {
            let has_hunk = sec.contains("\n@@");
            if name == u1 || name.is_empty() || !has_hunk {
                if !ignore_props && !prop_block.trim().is_empty() {
                    props_only_dirs.push(format!("{}: {}", name, prop_block.trim().chars().take(160).collect::<String>()));
                }
                continue;
            }
            let change = if section_is_deleted(&sec) { "deleted" } else if section_is_added(&sec) { "added" } else { "modified" };
            let diff_clean = clean_server_section(&sec);
            files_out.push(CompareFile {
                path: name.clone(),
                url1: if change == "added" { None } else { Some(join_url(&u1, &name)) },
                url2: if change == "deleted" { None } else { Some(join_url(&u2, &name)) },
                change: change.into(),
                prop_changed: !prop_block.trim().is_empty(),
                prop_changes: Vec::new(),
                old_bytes: None,
                new_bytes: None,
                diff: diff_clean,
            });
        }
        Ok(CompareResult {
            url1: u1, url2: u2, rev1: fixed_r1, rev2: fixed_r2, depth,
            is_file: false, mode_used: "server_diff7".into(),
            summary_total_items: files_out.len(), props_only_dirs,
            files: files_out,
            timing_ms: total_t0.elapsed().as_secs_f64() * 1000.0,
            summarize_ms: srv_ms, fetch_ms: 0.0,
            note: "mode=server_diff7 直接输出服务端统一 diff（未拉取逐文件完整字节用于行内比对；审阅单构建时会按需补齐）".into(),
        })
    }

    fn fetch_dir_props_diff(&self, u1: &str, u2: &str, r1: i64, r2: i64, dirs: &[Value]) -> Vec<(String, Vec<Value>)> {
        let n = dirs.len();
        let results: Arc<Mutex<Vec<(String, Vec<Value>)>>> = Arc::new(Mutex::new(Vec::new()));
        let next = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        std::thread::scope(|scope| {
            for _ in 0..n.min(8) {
                let next = next.clone();
                let results = results.clone();
                scope.spawn(move || loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if i >= n { break; }
                    let path = dirs[i].get("path").and_then(|v| v.as_str()).unwrap_or("");
                    let fu1 = join_url(u1, path);
                    let fu2 = join_url(u2, path);
                    let p1 = self.with_session_at(&fu1, |ra| ra.proplist(&fu1, r1)).ok().and_then(|v| v.as_object().map(|o| o.iter().filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string()))).collect::<HashMap<_, _>>())).unwrap_or_default();
                    let p2 = self.with_session_at(&fu2, |ra| ra.proplist(&fu2, r2)).ok().and_then(|v| v.as_object().map(|o| o.iter().filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string()))).collect::<HashMap<_, _>>())).unwrap_or_default();
                    let (pitems, _) = crate::review::diff::props_diff_from_maps(&p1, &p2);
                    results.lock().unwrap().push((path.to_string(), pitems));
                });
            }
        });
        let mut g = results.lock().unwrap();
        g.drain(..).collect()
    }

    fn fetch_compare_pairs(
        &self,
        u1: &str,
        u2: &str,
        r1: i64,
        r2: i64,
        items: &[Value],
        include_props: bool,
    ) -> Vec<CompareFile> {
        let n = items.len();
        let slots: Arc<Mutex<Vec<Option<CompareFile>>>> = Arc::new(Mutex::new((0..n).map(|_| None).collect()));
        let next = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let workers = n.min(16);
        std::thread::scope(|scope| {
            for _ in 0..workers {
                let slots = slots.clone();
                let next = next.clone();
                scope.spawn(move || loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if i >= n { break; }
                    let path = items[i].get("path").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    let kind = items[i].get("kind").and_then(|v| v.as_str()).unwrap_or("modified");
                    let prop_changed = items[i].get("prop_changed").and_then(|v| v.as_bool()).unwrap_or(false);
                    let fu1 = join_url(u1, &path);
                    let fu2 = join_url(u2, &path);

                    // Fetch both sides concurrently using two distinct pool slots
                    let (b1, b2) = std::thread::scope(|s| {
                        let h1 = if kind != "added" { Some(s.spawn(|| self.with_session_at(&fu1, |ra| ra.get_file(&fu1, r1)))) } else { None };
                        let h2 = if kind != "deleted" { Some(s.spawn(|| self.with_session_at(&fu2, |ra| ra.get_file(&fu2, r2)))) } else { None };
                        let r1v = h1.map(|h| h.join().unwrap_or_else(|_| Err("thread panic".into()))).and_then(|r| r.ok()).map(|x| x.0);
                        let r2v = h2.map(|h| h.join().unwrap_or_else(|_| Err("thread panic".into()))).and_then(|r| r.ok()).map(|x| x.0);
                        (r1v, r2v)
                    });
                    let diff_text = diff_strings(b1.as_deref().unwrap_or(&[]), b2.as_deref().unwrap_or(&[]), &format!("a/{}", path), &format!("b/{}", path)).unwrap_or_default();
                    let prop_diffs = if include_props && prop_changed {
                        let p1 = self.with_session_at(&fu1, |ra| ra.proplist(&fu1, r1)).ok().and_then(|v| v.as_object().map(|o| o.iter().filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string()))).collect::<HashMap<_, _>>())).unwrap_or_default();
                        let p2 = self.with_session_at(&fu2, |ra| ra.proplist(&fu2, r2)).ok().and_then(|v| v.as_object().map(|o| o.iter().filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string()))).collect::<HashMap<_, _>>())).unwrap_or_default();
                        crate::review::diff::props_diff_from_maps(&p1, &p2).0
                    } else { Vec::new() };
                    slots.lock().unwrap()[i] = Some(CompareFile {
                        path,
                        url1: if kind == "added" { None } else { Some(fu1) },
                        url2: if kind == "deleted" { None } else { Some(fu2) },
                        change: kind.to_string(),
                        prop_changed,
                        prop_changes: prop_diffs,
                        old_bytes: b1,
                        new_bytes: b2,
                        diff: diff_text,
                    });
                });
            }
        });
        let mut g = slots.lock().unwrap();
        g.drain(..).filter_map(|x| x).collect()
    }

    /// Search remote entries by file/directory NAME using parallel `get_dir2` waves (not fulltext grep).
    pub fn find_paths(
        &self,
        base_url: &str,
        name_pattern: &str,
        max_depth: usize,
        max_results: usize,
        max_dirs_visited: usize,
        exclude_dirs: &[String],
        file_ext: Option<&str>,
    ) -> Result<Value, String> {
        let t0 = Instant::now();
        let base = self.normalize_url(base_url);
        let re = regex::Regex::new(name_pattern).map_err(|e| format!("invalid name_pattern regex '{}': {}", name_pattern, e))?;
        let mut excludes: Vec<String> = exclude_dirs.iter().map(|s| s.to_ascii_lowercase()).collect();
        for def in [".svn", ".git", "node_modules"] {
            if !excludes.iter().any(|x| x == def) {
                excludes.push(def.to_string());
            }
        }

        let mut matches: Vec<Value> = Vec::new();
        // Fast path: local WC wc.db metadata index (read-only SQLite, zero network) when target is covered by a local WC.
        if let Some(wc) = self.wc_index.find_covering_wc(&base) {
            let rel_wc = base.strip_prefix(&(wc.wc_url.clone() + "/")).unwrap_or("").trim_end_matches('/');
            if let Ok(conn_arc) = self.wc_index.get_conn(&wc.wc_db) {
                let conn = conn_arc.lock().unwrap();
                let like_base = if rel_wc.is_empty() {
                    "%".to_string()
                } else {
                    format!("{}/%", rel_wc.replace('%', "\\%").replace('_', "\\_"))
                };
                if let Ok(mut stmt) = conn.prepare(
                    "SELECT local_relpath, kind FROM NODES WHERE op_depth=0 AND presence='normal' \
                     AND local_relpath LIKE ?1 ESCAPE '\\' AND local_relpath != '' LIMIT ?2"
                ) {
                    let rows = stmt.query_map(rusqlite::params![like_base, 300000i64], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                    });
                    if let Ok(rows) = rows {
                        let wc_prefix_len = if rel_wc.is_empty() { 0 } else { rel_wc.len() + 1 };
                        let base_depth_prefix_slashes = rel_wc.matches('/').count();
                        for r in rows.flatten() {
                            let (lp, kind_s) = r;
                            let sub = if rel_wc.is_empty() {
                                lp.as_str()
                            } else if lp.starts_with(&(rel_wc.to_string() + "/")) {
                                &lp[wc_prefix_len..]
                            } else {
                                continue;
                            };
                            let rel_depth = sub.matches('/').count(); // 0 = immediate child (depth 1)
                            let _ = base_depth_prefix_slashes;
                            let depth = rel_depth + 1;
                            if depth > max_depth {
                                continue;
                            }
                            let name = sub.rsplit('/').next().unwrap_or(sub);
                            let lower = name.to_ascii_lowercase();
                            if excludes.contains(&lower) || sub.split('/').any(|seg| excludes.contains(&seg.to_ascii_lowercase())) {
                                continue;
                            }
                            let kind = if kind_s == "file" { 1 } else if kind_s == "dir" { 2 } else { 0 };
                            let ext_ok = if kind == 1 {
                                file_ext.map(|ext| name.ends_with(ext)).unwrap_or(true)
                            } else { true };
                            if re.is_match(name) && ext_ok {
                                matches.push(json!({
                                    "name": name,
                                    "url": format!("{}/{}", wc.wc_url, lp),
                                    "kind": if kind == 1 { "file" } else if kind == 2 { "dir" } else { "other" },
                                    "depth": depth,
                                    "source": "local_wc_db_metadata",
                                }));
                                if matches.len() >= max_results {
                                    break;
                                }
                            }
                        }
                    }
                }
                if !matches.is_empty() {
                    matches.sort_by_key(|m| m.get("depth").and_then(|d| d.as_i64()).unwrap_or(99));
                    return Ok(json!({
                        "base_url": base,
                        "name_pattern": name_pattern,
                        "count": matches.len(),
                        "source": "local_wc_db_metadata",
                        "wc_base_rev": wc.base_rev,
                        "note": "来自本地只读 wc.db 元数据（目录结构索引，内容仍以远端 RA 读取为准）",
                        "truncated": matches.len() >= max_results,
                        "elapsed_ms": (t0.elapsed().as_secs_f64() * 10000.0).round() / 10.0,
                        "matches": matches,
                    }));
                }
            }
        }

        self.find_paths_remote(&base, name_pattern, max_depth, max_results, max_dirs_visited, &excludes, file_ext, t0)
    }

    /// Locate a module/subtree directory name inside TWO base URLs (e.g. two branches' Python roots) by:
    /// 1) Querying local read-only wc.db metadata index (if any covers url1 or url2) for relative directory paths;
    /// 2) Probing those relative paths on BOTH remote URLs in parallel via `stat` (~2 RTTs per candidate);
    /// 3) Falling back to parallel remote `find_paths` on url1/url2 only when no local WC covers them.
    pub fn align_subpath_dirs(
        &self,
        url1: &str,
        url2: &str,
        name: &str,
        max_depth: usize,
    ) -> Result<Value, String> {
        let t0 = Instant::now();
        let u1 = self.normalize_url(url1);
        let u2 = self.normalize_url(url2);

        if name.contains('/') {
            let p = self.probe_pair(&u1, &u2, name.trim_matches('/'));
            return Ok(json!({
                "name": name, "elapsed_ms": (t0.elapsed().as_secs_f64() * 1000.0),
                "pairs": [p], "method": "direct_relative_path",
            }));
        }

        let _ = self.wc_index.ensure_loaded(&[]);
        let mut rel_candidates: Vec<String> = Vec::new();
        for base in [&u1, &u2] {
            if let Some(wc) = self.wc_index.find_covering_wc(base) {
                let rel_wc = base.strip_prefix(&(wc.wc_url.clone() + "/")).unwrap_or("").trim_end_matches('/');
                if let Ok(conn_arc) = self.wc_index.get_conn(&wc.wc_db) {
                    let conn = conn_arc.lock().unwrap();
                    let tail = format!("/{}", name.replace('%', "\\%").replace('_', "\\_"));
                    if let Ok(mut stmt) = conn.prepare(
                        "SELECT local_relpath FROM NODES WHERE op_depth=0 AND presence='normal' AND kind='dir' \
                         AND local_relpath LIKE ?1 ESCAPE '\\' LIMIT 100"
                    ) {
                        if let Ok(rows) = stmt.query_map(rusqlite::params![format!("%{}", tail)], |r| r.get::<_, String>(0)) {
                            for r in rows.flatten() {
                                let bn = r.rsplit('/').next().unwrap_or("");
                                if bn != name {
                                    continue;
                                }
                                let rel_under_base = if rel_wc.is_empty() {
                                    r.clone()
                                } else if let Some(rem) = r.strip_prefix(&(rel_wc.to_string() + "/")) {
                                    rem.to_string()
                                } else {
                                    continue;
                                };
                                let d = rel_under_base.matches('/').count() + 1;
                                if d <= max_depth && !rel_candidates.contains(&rel_under_base) {
                                    rel_candidates.push(rel_under_base);
                                }
                            }
                        }
                    };
                }
            }
        }

        if rel_candidates.is_empty() {
            let (f1, f2) = std::thread::scope(|s| {
                let h1 = s.spawn(|| self.find_paths(&u1, &format!("^{}$", regex::escape(name)), max_depth, 20, 2000, &["Lib".into()], None));
                let h2 = s.spawn(|| self.find_paths(&u2, &format!("^{}$", regex::escape(name)), max_depth, 20, 2000, &["Lib".into()], None));
                (h1.join().ok().and_then(|r| r.ok()), h2.join().ok().and_then(|r| r.ok()))
            });
            let mut rels: Vec<String> = Vec::new();
            for (fv, b) in [(f1, &u1), (f2, &u2)] {
                if let Some(m) = fv.as_ref().and_then(|v| v.get("matches")).and_then(|m| m.as_array()) {
                    for item in m {
                        if item.get("kind").and_then(|k| k.as_str()) != Some("dir") { continue; }
                        let u = item.get("url").and_then(|u| u.as_str()).unwrap_or("");
                        if let Some(r) = u.strip_prefix(&(b.clone() + "/")) {
                            if !rels.contains(&r.to_string()) { rels.push(r.to_string()); }
                        }
                    }
                }
            }
            let mut pairs = Vec::new();
            for rel in rels {
                pairs.push(self.probe_pair(&u1, &u2, &rel));
            }
            pairs.sort_by(|a, b| score_pair(b).cmp(&score_pair(a)));
            return Ok(json!({
                "name": name, "elapsed_ms": (t0.elapsed().as_secs_f64() * 1000.0),
                "method": "parallel_remote_find_paths", "pairs": pairs,
            }));
        }

        rel_candidates.sort();
        let n = rel_candidates.len();
        let results: Arc<Mutex<Vec<Option<Value>>>> = Arc::new(Mutex::new((0..n).map(|_| None).collect()));
        let next = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let u1_ref = &u1;
        let u2_ref = &u2;
        std::thread::scope(|scope| {
            for _ in 0..n.min(8) {
                let next = next.clone();
                let results = results.clone();
                let rels = &rel_candidates;
                scope.spawn(move || loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if i >= n { break; }
                    let p = self.probe_pair(u1_ref, u2_ref, &rels[i]);
                    results.lock().unwrap()[i] = Some(p);
                });
            }
        });
        let mut pairs: Vec<Value> = results.lock().unwrap().drain(..).flatten().collect();
        pairs.sort_by(|a, b| score_pair(b).cmp(&score_pair(a)));
        Ok(json!({
            "name": name,
            "elapsed_ms": (t0.elapsed().as_secs_f64() * 1000.0),
            "method": "local_wc_rel_candidates_plus_remote_stat",
            "pairs": pairs,
        }))
    }

    fn probe_pair(&self, u1: &str, u2: &str, rel: &str) -> Value {
        let p1 = join_url(u1, rel);
        let p2 = join_url(u2, rel);
        let (e1, e2) = std::thread::scope(|s| {
            let h1 = s.spawn(|| self.with_session_at(&p1, |ra| ra.stat(&p1, -1)));
            let h2 = s.spawn(|| self.with_session_at(&p2, |ra| ra.stat(&p2, -1)));
            (h1.join().ok().and_then(|r| r.ok()), h2.join().ok().and_then(|r| r.ok()))
        });
        let ok1 = e1.as_ref().map(|v| v.get("exists").and_then(|b| b.as_bool()).unwrap_or(false)).unwrap_or(false);
        let ok2 = e2.as_ref().map(|v| v.get("exists").and_then(|b| b.as_bool()).unwrap_or(false)).unwrap_or(false);
        json!({
            "rel": rel,
            "url1": if ok1 { json!(p1) } else { Value::Null },
            "url2": if ok2 { json!(p2) } else { Value::Null },
            "in_url1": ok1,
            "in_url2": ok2,
        })
    }

    fn find_paths_remote(
        &self,
        base: &str,
        name_pattern: &str,
        max_depth: usize,
        max_results: usize,
        max_dirs_visited: usize,
        excludes: &[String],
        file_ext: Option<&str>,
        t0: Instant,
    ) -> Result<Value, String> {
        let re = regex::Regex::new(name_pattern).map_err(|e| format!("invalid regex: {}", e))?;
        let mut matches: Vec<Value> = Vec::new();
        let mut visited_dirs = 0usize;
        let mut level: Vec<(String, usize)> = vec![(base.to_string(), 0)];
        let mut truncated = false;
        let mut timed_out = false;
        let budget_ms = 20000.0;

        while !level.is_empty() {
            if t0.elapsed().as_secs_f64() * 1000.0 > budget_ms {
                timed_out = true;
                break;
            }
            // Work-stealing dynamic task queue over a persistent worker pool (no per-chunk barrier).
            // Each worker borrows a dedicated stream pool slot once and reuses that keep-alive RA session
            // via session-relative paths (zero per-request reparenting).
            let work = Arc::new(Mutex::new(std::collections::VecDeque::from(level)));
            let next_level: Arc<Mutex<Vec<(String, usize)>>> = Arc::new(Mutex::new(Vec::new()));
            let level_matches: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
            let level_stats: Arc<Mutex<(usize, bool)>> = Arc::new(Mutex::new((0, false)));
            let stop_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));

            std::thread::scope(|scope| {
                let nw = 16usize.min(work.lock().unwrap().len().max(1));
                for w in 0..nw {
                    let work = work.clone();
                    let next_level = next_level.clone();
                    let level_matches = level_matches.clone();
                    let level_stats = level_stats.clone();
                    let stop_flag = stop_flag.clone();
                    let re = &re;
                    let excludes = excludes;
                    scope.spawn(move || {
                        let _ = w;
                        let _ = self.with_pooled_raw_session(base, |ws| {
                            if ws.get_url().map(|u| u.trim_end_matches('/') != base.trim_end_matches('/')).unwrap_or(true) {
                                if ws.reparent(base).is_err() {
                                    return Ok(());
                                }
                            }
                            loop {
                                if stop_flag.load(std::sync::atomic::Ordering::Relaxed) {
                                    break;
                                }
                                let task = { work.lock().unwrap().pop_front() };
                                let (dir_u, depth) = match task {
                                    Some(t) => t,
                                    None => break,
                                };
                                let prefix = format!("{}/", base.trim_end_matches('/'));
                                let rel = dir_u.strip_prefix(&prefix).unwrap_or("");
                                let v = match ws.get_dir(rel, -1) {
                                    Ok(v) => v,
                                    Err(_) => continue,
                                };
                                let mut found_local: Vec<Value> = Vec::new();
                                let mut children_local: Vec<(String, usize)> = Vec::new();
                                let mut local_stop = false;
                                if let Some(obj) = v.get("entries").and_then(|e| e.as_object()) {
                                    let mut names: Vec<&String> = obj.keys().collect();
                                    names.sort();
                                    for name in names {
                                        let lower = name.to_ascii_lowercase();
                                        if excludes.contains(&lower) {
                                            continue;
                                        }
                                        let info = &obj[name];
                                        let kind = info.get("kind").and_then(|k| k.as_i64()).unwrap_or(0);
                                        let child_url = format!("{}/{}", dir_u, name);
                                        let ext_ok = if kind == 1 {
                                            file_ext.map(|ext| name.ends_with(ext)).unwrap_or(true)
                                        } else {
                                            true
                                        };
                                        if re.is_match(name) && ext_ok {
                                            found_local.push(json!({
                                                "name": name,
                                                "url": child_url,
                                                "kind": if kind == 1 { "file" } else if kind == 2 { "dir" } else { "other" },
                                                "depth": depth + 1,
                                                "size": info.get("size").and_then(|v| v.as_i64()).unwrap_or(0),
                                            }));
                                        }
                                        if kind == 2 && depth < max_depth {
                                            children_local.push((child_url, depth + 1));
                                        }
                                    }
                                }
                                {
                                    let mut st = level_stats.lock().unwrap();
                                    st.0 += 1;
                                    if st.0 >= max_dirs_visited {
                                        st.1 = true;
                                        local_stop = true;
                                    }
                                }
                                if !found_local.is_empty() {
                                    let mut ml = level_matches.lock().unwrap();
                                    ml.extend(found_local);
                                    if ml.len() >= max_results {
                                        ml.truncate(max_results);
                                        local_stop = true;
                                        level_stats.lock().unwrap().1 = true;
                                    }
                                }
                                if !children_local.is_empty() && !local_stop {
                                    next_level.lock().unwrap().extend(children_local);
                                }
                                if local_stop {
                                    stop_flag.store(true, std::sync::atomic::Ordering::Relaxed);
                                    break;
                                }
                            }
                            Ok(())
                        });
                    });
                }
            });
            matches.extend(level_matches.lock().unwrap().drain(..));
            {
                let st = level_stats.lock().unwrap();
                visited_dirs += st.0;
                if st.1 {
                    truncated = true;
                    break;
                }
            }
            level = next_level.lock().unwrap().drain(..).collect();
            if level.len() > 1 {
                // Prioritize shallower/small directories? Keep BFS order (FIFO already preserved via push order)
            }
        }

        Ok(json!({
            "base_url": base,
            "name_pattern": name_pattern,
            "count": matches.len(),
            "dirs_visited": visited_dirs,
            "max_depth": max_depth,
            "truncated": truncated,
            "timed_out": timed_out,
            "elapsed_ms": (t0.elapsed().as_secs_f64() * 10000.0).round() / 10.0,
            "matches": matches,
        }))
    }
}

fn join_url(base: &str, rel: &str) -> String {
    if rel.is_empty() { base.to_string() } else { format!("{}/{}", base.trim_end_matches('/'), rel.trim_matches('/')) }
}

fn score_pair(p: &Value) -> i32 {
    let in1 = p.get("in_url1").and_then(|b| b.as_bool()).unwrap_or(false);
    let in2 = p.get("in_url2").and_then(|b| b.as_bool()).unwrap_or(false);
    let rel = p.get("rel").and_then(|s| s.as_str()).unwrap_or("");
    let depth = rel.matches('/').count();
    let base_score = if in1 && in2 { 100 } else if in1 || in2 { 30 } else { 0 };
    base_score - (depth as i32)
}

fn single_file_label(u1: &str, u2: &str) -> String {
    let n1 = u1.rsplit('/').next().unwrap_or(u1);
    let n2 = u2.rsplit('/').next().unwrap_or(u2);
    if n1 == n2 { n1.to_string() } else { format!("{} -> {}", n1, n2) }
}

fn section_is_deleted(sec: &str) -> bool {
    if let Some(p) = sec.find("\n--- ") {
        let tail = &sec[p + 1..];
        let line = tail.split('\n').next().unwrap_or("");
        let next_line = tail.split('\n').nth(1).unwrap_or("");
        return !line.contains("(nonexistent)") && next_line.contains("(nonexistent)");
    }
    false
}

fn section_is_added(sec: &str) -> bool {
    if let Some(p) = sec.find("\n--- ") {
        let tail = &sec[p + 1..];
        let line = tail.split('\n').next().unwrap_or("");
        return line.contains("(nonexistent)");
    }
    false
}

fn clean_server_section(sec: &str) -> String {
    let mut out = String::new();
    for line in sec.lines() {
        if line.starts_with("--- ") || line.starts_with("+++ ") {
            continue;
        }
        if line.starts_with("Property changes on:") || line.starts_with("Modified:") || line.starts_with("Added:") {
            break;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

fn split_unified_diff_sections(diff_text: &str) -> Vec<(String, String, String)> {
    let mut out: Vec<(String, String, String)> = Vec::new();
    let mut cur_name: Option<String> = None;
    let mut buf = String::new();
    let mut prop = String::new();
    let mut in_prop = false;
    for raw in diff_text.split_inclusive('\n') {
        let line = raw.trim_end_matches(['\r', '\n']);
        if let Some(rest) = line.strip_prefix("Index: ") {
            if let Some(name) = cur_name.take() {
                out.push((name, std::mem::take(&mut buf), std::mem::take(&mut prop)));
            }
            cur_name = Some(rest.trim().to_string());
            buf.push_str(raw);
            in_prop = false;
            continue;
        }
        if cur_name.is_some() {
            if line.starts_with("Property changes on:") {
                in_prop = true;
            }
            if in_prop {
                prop.push_str(line);
                prop.push('\n');
            } else {
                buf.push_str(raw);
            }
        }
    }
    if let Some(name) = cur_name.take() {
        out.push((name, buf, prop));
    }
    out
}
