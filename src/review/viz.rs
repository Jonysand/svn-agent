use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub const MAX_VIZ_BYTES: usize = 980_000;

static MCP_CLIENT_INFO: OnceLock<String> = OnceLock::new();

pub fn record_mcp_client_info(name: &str) {
    if !name.trim().is_empty() {
        let _ = MCP_CLIENT_INFO.set(name.trim().to_string());
    }
}

pub fn is_valid_thread_id(s: &str) -> bool {
    let t = s.trim();
    !t.is_empty()
        && t.len() <= 128
        && t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Extract a Codex thread id from MCP request `params._meta`.
pub fn thread_id_from_meta(meta: &Value) -> Option<String> {
    if let Some(obj) = meta.as_object() {
        for k in [
            "openai/threadId",
            "openai/thread_id",
            "codexThreadId",
            "codex_thread_id",
            "threadId",
            "thread_id",
        ] {
            if let Some(v) = obj.get(k).and_then(|v| v.as_str()).map(str::trim).filter(|v| is_valid_thread_id(v)) {
                return Some(v.to_string());
            }
        }
        if let Some(tm) = obj.get("x-codex-turn-metadata") {
            let owned;
            let tm_val = if let Some(s) = tm.as_str() {
                owned = serde_json::from_str::<Value>(s).ok();
                owned.as_ref()
            } else {
                Some(tm)
            };
            if let Some(tid) = tm_val
                .and_then(|v| v.get("thread_id"))
                .and_then(|x| x.as_str())
                .map(str::trim)
                .filter(|s| is_valid_thread_id(s))
            {
                return Some(tid.to_string());
            }
        }
        for nested in ["thread", "conversation"] {
            if let Some(tid) = obj
                .get(nested)
                .and_then(|n| n.get("id"))
                .and_then(|x| x.as_str())
                .map(str::trim)
                .filter(|s| is_valid_thread_id(s))
            {
                return Some(tid.to_string());
            }
        }
    }
    None
}

fn parent_process_looks_like_codex() -> bool {
    #[cfg(windows)]
    {
        unsafe {
            #[repr(C)]
            struct ProcessEntry32W {
                dwSize: u32,
                cntUsage: u32,
                th32ProcessID: u32,
                th32DefaultHeapID: usize,
                th32ModuleID: u32,
                cntThreads: u32,
                th32ParentProcessID: u32,
                pcPriClassBase: i32,
                dwFlags: u32,
                szExeFile: [u16; 260],
            }
            #[link(name = "kernel32")]
            unsafe extern "system" {
                fn CreateToolhelp32Snapshot(dwFlags: u32, th32ProcessID: u32) -> *mut std::ffi::c_void;
                fn Process32FirstW(hSnapshot: *mut std::ffi::c_void, lppe: *mut ProcessEntry32W) -> i32;
                fn Process32NextW(hSnapshot: *mut std::ffi::c_void, lppe: *mut ProcessEntry32W) -> i32;
                fn CloseHandle(hObject: *mut std::ffi::c_void) -> i32;
            }
            let snap = CreateToolhelp32Snapshot(0x00000002, 0);
            if snap.is_null() || snap as isize == -1 {
                return false;
            }
            let mut me: ProcessEntry32W = std::mem::zeroed();
            me.dwSize = std::mem::size_of::<ProcessEntry32W>() as u32;
            let my_pid = std::process::id();
            let mut parent_pid = 0u32;
            if Process32FirstW(snap, &mut me) != 0 {
                loop {
                    if me.th32ProcessID == my_pid {
                        parent_pid = me.th32ParentProcessID;
                        break;
                    }
                    if Process32NextW(snap, &mut me) == 0 {
                        break;
                    }
                }
            }
            CloseHandle(snap);
            if parent_pid == 0 {
                return false;
            }
            let snap2 = CreateToolhelp32Snapshot(0x00000002, 0);
            if snap2.is_null() || snap2 as isize == -1 {
                return false;
            }
            let mut pe: ProcessEntry32W = std::mem::zeroed();
            pe.dwSize = std::mem::size_of::<ProcessEntry32W>() as u32;
            let mut found = false;
            if Process32FirstW(snap2, &mut pe) != 0 {
                loop {
                    if pe.th32ProcessID == parent_pid {
                        let len = pe.szExeFile.iter().position(|&c| c == 0).unwrap_or(260);
                        let name = String::from_utf16_lossy(&pe.szExeFile[..len]).to_lowercase();
                        found = name.contains("codex");
                        break;
                    }
                    if Process32NextW(snap2, &mut pe) == 0 {
                        break;
                    }
                }
            }
            CloseHandle(snap2);
            found
        }
    }
    #[cfg(not(windows))]
    {
        unsafe {
            unsafe extern "C" {
                fn getppid() -> i32;
            }
            let ppid = getppid();
            if ppid <= 1 {
                return false;
            }
            #[cfg(target_os = "linux")]
            {
                if let Ok(s) = std::fs::read_to_string(format!("/proc/{}/comm", ppid)) {
                    return s.to_lowercase().contains("codex");
                }
            }
            false
        }
    }
}

pub fn is_codex_environment(args: &Value) -> bool {
    if let Some(v) = args.get("codex_thread_id") {
        if v.as_bool() == Some(false) || v.as_str() == Some("false") || v.as_str() == Some("0") {
            return false;
        }
        if v.as_str().map(str::trim).map(|s| !s.is_empty()).unwrap_or(false) {
            return true;
        }
    }
    if let Some(meta) = args.get("_meta") {
        if thread_id_from_meta(meta).is_some() {
            return true;
        }
    }
    if args.get("_codex_thread_id").and_then(|v| v.as_str()).map(|s| is_valid_thread_id(s)).unwrap_or(false) {
        return true;
    }
    for key in ["CODEX_THREAD_ID", "CODEX_SESSION_ID", "CODEX_INTERNAL_ORIGINATOR_OVERRIDE", "CODEX_VERSION"] {
        if std::env::var(key).ok().map(|v| !v.trim().is_empty()).unwrap_or(false) {
            return true;
        }
    }
    if let Some(ci) = MCP_CLIENT_INFO.get() {
        if ci.to_lowercase().contains("codex") {
            return true;
        }
    }
    static PARENT_IS_CODEX: OnceLock<bool> = OnceLock::new();
    *PARENT_IS_CODEX.get_or_init(parent_process_looks_like_codex)
}

pub fn resolve_thread_id(args: &Value) -> Option<String> {
    if let Some(v) = args.get("codex_thread_id").and_then(|v| v.as_str()).map(str::trim).filter(|s| is_valid_thread_id(s)) {
        return Some(v.to_string());
    }
    if let Some(meta) = args.get("_meta") {
        if let Some(tid) = thread_id_from_meta(meta) {
            return Some(tid);
        }
    }
    if let Some(v) = args.get("_codex_thread_id").and_then(|v| v.as_str()).map(str::trim).filter(|s| is_valid_thread_id(s)) {
        return Some(v.to_string());
    }
    for key in ["CODEX_THREAD_ID", "CODEX_SESSION_ID"] {
        if let Ok(v) = std::env::var(key) {
            let v = v.trim();
            if is_valid_thread_id(v) {
                return Some(v.to_string());
            }
        }
    }
    None
}

pub fn codex_home_dir() -> PathBuf {
    if let Ok(h) = std::env::var("CODEX_HOME") {
        let t = h.trim();
        if !t.is_empty() {
            return PathBuf::from(t);
        }
    }
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".into());
    PathBuf::from(home).join(".codex")
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = (if z >= 0 { z } else { z - 146096 }) / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m as i64, d as i64)
}

/// Compute `(year, month, day)` in UTC from a UUID thread id exactly like Codex's thread date helper.
pub fn thread_date_parts(thread_id: &str) -> Option<(i64, u32, u32)> {
    let b = thread_id.as_bytes();
    if b.len() != 36 || b[8] != b'-' || b[13] != b'-' || b[18] != b'-' || b[23] != b'-' {
        return None;
    }
    if b[14] != b'7' {
        return None;
    }
    let hex1 = &thread_id[0..8];
    let hex2 = &thread_id[9..13];
    let ms: i64 = i64::from_str_radix(&format!("{}{}", hex1, hex2), 16).ok()?;
    let days = ms.div_euclid(86_400_000);
    let (y, m, d) = civil_from_days(days);
    Some((y, m as u32, d as u32))
}

fn find_existing_thread_viz_dir(codex_home: &Path, thread_id: &str) -> Option<PathBuf> {
    let root = codex_home.join("visualizations");
    let mut matches = Vec::new();
    for year in std::fs::read_dir(&root).ok()?.flatten() {
        if !year.path().is_dir() { continue; }
        for month in std::fs::read_dir(year.path()).ok().into_iter().flatten().flatten() {
            if !month.path().is_dir() { continue; }
            for day in std::fs::read_dir(month.path()).ok().into_iter().flatten().flatten() {
                let cand = day.path().join(thread_id);
                if cand.is_dir() {
                    matches.push(cand);
                }
            }
        }
    }
    matches.sort();
    matches.pop()
}

pub fn thread_viz_dir(codex_home: &Path, thread_id: &str) -> PathBuf {
    if let Some((y, m, d)) = thread_date_parts(thread_id) {
        return codex_home
            .join("visualizations")
            .join(format!("{:04}", y))
            .join(format!("{:02}", m))
            .join(format!("{:02}", d))
            .join(thread_id);
    }
    if let Some(existing) = find_existing_thread_viz_dir(codex_home, thread_id) {
        return existing;
    }
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0) as i64;
    let (y, m, d) = civil_from_days(secs.div_euclid(86_400));
    codex_home
        .join("visualizations")
        .join(format!("{:04}", y))
        .join(format!("{:02}", m))
        .join(format!("{:02}", d))
        .join(thread_id)
}

fn to_char_vec(s: &str, max_chars: usize) -> (Vec<char>, bool) {
    let mut out = Vec::with_capacity(max_chars.min(s.chars().count()));
    let mut truncated = false;
    for (i, c) in s.chars().enumerate() {
        if i >= max_chars {
            truncated = true;
            break;
        }
        out.push(c);
    }
    (out, truncated)
}

fn compact_spans(spans: &Value, max_chars: usize) -> Vec<Value> {
    spans
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|sp| {
                    let a = sp.get(0).and_then(|x| x.as_u64())? as usize;
                    let b = sp.get(1).and_then(|x| x.as_u64())? as usize;
                    if a >= b || a >= max_chars { return None; }
                    Some(json!([a, b.min(max_chars)]))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn build_hunk_json(hunk: &Value, ctx_keep: Option<usize>) -> (Value, bool) {
    let mut tr = false;
    let raw_lines = hunk.get("lines").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let n = raw_lines.len();
    let mut keep_mask = vec![true; n];
    if let Some(keep) = ctx_keep {
        keep_mask.fill(false);
        for (i, ln) in raw_lines.iter().enumerate() {
            let t = ln.get("t").and_then(|v| v.as_str()).unwrap_or("ctx");
            if t != "ctx" {
                let start = i.saturating_sub(keep);
                let end = (i + keep).min(n.saturating_sub(1));
                for m in keep_mask.iter_mut().take(end + 1).skip(start) {
                    *m = true;
                }
            }
        }
    }
    let mut ls = Vec::new();
    for (idx, ln) in raw_lines.iter().enumerate() {
        if !keep_mask[idx] { continue; }
        let t = ln.get("t").and_then(|v| v.as_str()).unwrap_or("ctx");
        let kind = match t {
            "add" => "add",
            "del" => "del",
            _ => "ctx",
        };
        let (chars, cut) = to_char_vec(ln.get("s").and_then(|v| v.as_str()).unwrap_or(""), 2400);
        if cut { tr = true; }
        let s: String = chars.iter().collect();
        let spans = compact_spans(ln.get("spans").unwrap_or(&Value::Null), chars.len());
        ls.push(json!([kind, ln.get("old").cloned().unwrap_or(Value::Null), ln.get("new").cloned().unwrap_or(Value::Null), s, spans]));
    }
    (
        json!({
            "os": hunk.get("old_start").and_then(|v| v.as_i64()).unwrap_or(1),
            "oc": hunk.get("old_count").and_then(|v| v.as_i64()).unwrap_or(0),
            "ns": hunk.get("new_start").and_then(|v| v.as_i64()).unwrap_or(1),
            "nc": hunk.get("new_count").and_then(|v| v.as_i64()).unwrap_or(0),
            "ls": ls,
        }),
        tr,
    )
}

fn build_files_compact(meta: &Value, ctx_keep: Option<usize>, max_files: usize) -> (Vec<Value>, bool, usize, usize, usize) {
    let mut out = Vec::new();
    let mut any_tr = false;
    let mut total_add = 0usize;
    let mut total_del = 0usize;
    let mut conflicts = 0usize;
    let files = meta.get("files").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    for (idx, f) in files.iter().enumerate() {
        let is_bin = f.get("binary").and_then(|v| v.as_bool()).unwrap_or(false);
        let a = f.get("additions").and_then(|v| v.as_i64()).unwrap_or(0);
        let d = f.get("deletions").and_then(|v| v.as_i64()).unwrap_or(0);
        total_add += a.max(0) as usize;
        total_del += d.max(0) as usize;
        let cf = f.get("conflicted").and_then(|v| v.as_bool()).unwrap_or(false);
        if cf { conflicts += 1; }
        if idx >= max_files {
            any_tr = true;
            continue;
        }
        let pc: Vec<String> = f
            .get("prop_changes")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter().take(20).map(|p| {
                    if let Some(s) = p.as_str() { s.chars().take(300).collect() }
                    else { p.to_string().chars().take(300).collect() }
                }).collect()
            })
            .unwrap_or_default();
        let mut entry = json!({
            "id": f.get("id").and_then(|v| v.as_str()).unwrap_or(""),
            "p": f.get("path").and_then(|v| v.as_str()).or_else(|| f.get("url").and_then(|v| v.as_str())).unwrap_or("(unknown)"),
            "c": f.get("change").and_then(|v| v.as_str()).unwrap_or("modified"),
            "a": a,
            "d": d,
            "inc": f.get("included").and_then(|v| v.as_bool()).unwrap_or(true),
            "cf": cf,
            "b": is_bin,
            "sz": f.get("new_size").and_then(|v| v.as_i64()).or_else(|| f.get("size").and_then(|v| v.as_i64())).unwrap_or(0),
            "md5": f.get("new_md5").and_then(|v| v.as_str()).unwrap_or(""),
            "su": f.get("source_url").and_then(|v| v.as_str()).unwrap_or(""),
            "sr": f.get("source_rev").and_then(|v| v.as_i64()).unwrap_or(0),
            "pc": pc,
            "hs": [],
            "tr": false,
        });
        if !is_bin {
            let hs_raw = f.get("hunks").and_then(|v| v.as_array()).cloned().unwrap_or_default();
            let mut hjs = Vec::new();
            let mut f_tr = false;
            for h in &hs_raw {
                let (hj, tr) = build_hunk_json(h, ctx_keep);
                if tr { f_tr = true; }
                hjs.push(hj);
            }
            entry["hs"] = json!(hjs);
            entry["tr"] = json!(f_tr);
            if f_tr { any_tr = true; }
        }
        out.push(entry);
    }
    (out, any_tr, total_add, total_del, conflicts)
}

fn build_payload_string(
    meta: &Value,
    files_compact: &[Value],
    add: usize,
    del: usize,
    conflicts: usize,
    tr_flag: bool,
    html_path: &Path,
    content_sha: &str,
    iter: i64,
) -> String {
    let extra = meta.get("extra").cloned().unwrap_or(Value::Null);
    let ro = meta.get("readonly").and_then(|v| v.as_bool()).unwrap_or(false)
        || crate::review::is_readonly_kind(meta.get("kind").and_then(|v| v.as_str()).unwrap_or(""));
    let url = if ro {
        let u1 = extra.get("url1").and_then(|v| v.as_str())
            .or_else(|| meta.get("url1").and_then(|v| v.as_str()))
            .unwrap_or("");
        let u2 = extra.get("url2").and_then(|v| v.as_str())
            .or_else(|| meta.get("dst_url").and_then(|v| v.as_str()))
            .unwrap_or_else(|| meta.get("base_url").and_then(|v| v.as_str()).unwrap_or(""));
        if u1.is_empty() { u2.to_string() } else { format!("{}  →  {}", u1, u2) }
    } else {
        meta.get("dst_url").and_then(|v| v.as_str())
            .or_else(|| extra.get("dst_url").and_then(|v| v.as_str()))
            .or_else(|| meta.get("base_url").and_then(|v| v.as_str()))
            .unwrap_or("")
            .to_string()
    };
    let payload = json!({
        "title": meta.get("title").and_then(|v| v.as_str()).unwrap_or("SVN 代码审阅"),
        "add": add,
        "del": del,
        "url": url,
        "msg": meta.get("message").and_then(|v| v.as_str()).unwrap_or(""),
        "ro": ro,
        "hp": html_path.to_string_lossy(),
        "rid": meta.get("id").and_then(|v| v.as_str()).unwrap_or(""),
        "it": iter,
        "cs": content_sha,
        "cf": conflicts,
        "tr": tr_flag,
        "fs": files_compact,
    });
    serde_json::to_string(&payload)
        .unwrap_or_else(|_| "{\"fs\":[]}".into())
        .replace('&', "\\u0026")
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
}

fn render_fragment_html(payload_json: &str, nonce: &str, template: &str, js: &str) -> String {
    let root_id = format!("svn-viz-{}", nonce);
    let data_id = format!("svn-viz-data-{}", nonce);
    let safe_js = js.replace("</script", "<\\/script").replace("<!--", "<\\!--");
    let script_js = safe_js
        .replace("__VIZ_ROOT_ID__", &root_id)
        .replace("__VIZ_DATA_ID__", &data_id);
    template
        .replace("__VIZ_ROOT_ID__", &root_id)
        .replace("__VIZ_DATA_ID__", &data_id)
        .replace("__VIZ_PAYLOAD_JSON__", payload_json)
        .replace("__VIZ_JS__", &script_js)
}

fn trim_files_for_budget(files: &[Value], max_files: usize, line_cap: usize) -> Vec<Value> {
    files.iter().take(max_files).map(|f| {
        let mut c = f.clone();
        let hs = f.get("hs").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let mut new_hs = Vec::new();
        for h in hs {
            let ls = h.get("ls").and_then(|v| v.as_array()).cloned().unwrap_or_default();
            let mut new_ls = ls;
            if new_ls.len() > line_cap {
                let head = line_cap / 2;
                let tail = line_cap - head;
                let mut kept: Vec<Value> = new_ls[..head].to_vec();
                kept.extend_from_slice(&new_ls[new_ls.len() - tail..]);
                new_ls = kept;
                c["tr"] = json!(true);
            }
            let mut hc = h.clone();
            hc["ls"] = json!(new_ls);
            new_hs.push(hc);
        }
        c["hs"] = json!(new_hs);
        c
    }).collect()
}

pub fn build_viz_fragment_html(meta: &Value, html_path: &Path, content_sha: &str) -> (String, bool, usize) {
    let template = VIZ_FRAGMENT_TEMPLATE;
    let js = include_str!("viz_ui.js");
    let iter = meta.get("iteration").and_then(|v| v.as_i64()).unwrap_or(1);
    let sha_prefix: String = content_sha.chars().take(10).collect();
    let nonce = format!("{}-{}", sha_prefix, iter);

    let (full_files, full_tr, add, del, conflicts) = build_files_compact(meta, None, 600);
    let p = build_payload_string(meta, &full_files, add, del, conflicts, full_tr, html_path, content_sha, iter);
    if render_fragment_html(&p, &nonce, template, js).len() <= MAX_VIZ_BYTES {
        return (render_fragment_html(&p, &nonce, template, js), false, 0);
    }

    let (ctx_files, _, _, _, _) = build_files_compact(meta, Some(2), 200);
    let p = build_payload_string(meta, &ctx_files, add, del, conflicts, true, html_path, content_sha, iter);
    if render_fragment_html(&p, &nonce, template, js).len() <= MAX_VIZ_BYTES {
        return (render_fragment_html(&p, &nonce, template, js), true, 1);
    }

    for max_files in [200usize, 100, 50, 24, 12, 6, 3, 1] {
        for line_cap in [160usize, 80, 40, 20, 10, 5, 2, 1, 0] {
            let candidate = trim_files_for_budget(&ctx_files, max_files, line_cap);
            let payload = build_payload_string(meta, &candidate, add, del, conflicts, true, html_path, content_sha, iter);
            let frag = render_fragment_html(&payload, &nonce, template, js);
            if frag.len() <= MAX_VIZ_BYTES {
                return (frag, true, 2);
            }
        }
    }
    // Ultimate fallback: metadata-only summary (still tiny and complete).
    let stripped: Vec<Value> = trim_files_for_budget(&full_files, 200, 0);
    let payload = build_payload_string(meta, &stripped, add, del, conflicts, true, html_path, content_sha, iter);
    (render_fragment_html(&payload, &nonce, template, js), true, 3)
}

pub fn export_review_visualize_for_html(html_path: &Path, thread_id: &str) -> Result<Value, String> {
    if !is_valid_thread_id(thread_id) {
        return Err(format!("无效的 Codex thread_id: {:?}", thread_id));
    }
    let html_str = std::fs::read_to_string(html_path)
        .map_err(|e| format!("读取审阅 HTML 失败 ({}): {}", html_path.display(), e))?;
    let payload = crate::review::bundle::extract_json_from_html(&html_str)?;
    let meta = payload.get("review").cloned().unwrap_or(Value::Null);
    let content_sha = payload
        .get("content_sha256")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let short_sha: String = content_sha.to_lowercase().chars().take(12).collect();
    let short_sha = if short_sha.len() >= 8 { short_sha } else { "bundle000000".into() };
    let iter = meta.get("iteration").and_then(|v| v.as_i64()).unwrap_or(1);
    let fname = format!("svn-review-{}-{}.html", short_sha, iter);

    let codex_home = codex_home_dir();
    let dir = thread_viz_dir(&codex_home, thread_id);
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建可视化目录失败 {:?}: {}", dir, e))?;
    let out_path = dir.join(&fname);

    let (fragment_html, truncated, strategy) = build_viz_fragment_html(&meta, html_path, &content_sha);
    write_atomic(&out_path, fragment_html.as_bytes())?;

    // Use forward-slash absolute path inside the reference JSON so models never drop
    // doubled backslash escapes when echoing the token verbatim.
    let ref_path_str = out_path.to_string_lossy().replace('\\', "/");
    let ref_obj = json!({ "path": ref_path_str, "mode": "wide" });
    let visualize_ref = format!(
        "\u{e200}visualize\u{e202}{}\u{e201}",
        serde_json::to_string(&ref_obj).unwrap_or_default()
    );
    Ok(json!({
        "ok": true,
        "codex_context": true,
        "delivery_mode": "codex_visualize",
        "codex_thread_id": thread_id,
        "codex_visualize_path": out_path.to_string_lossy(),
        "codex_visualize_ref": visualize_ref,
        "codex_visualize_bytes": fragment_html.len(),
        "codex_visualize_truncated": truncated,
        "codex_visualize_strategy": strategy,
        "content_sha256": content_sha,
    }))
}

pub fn attach_codex_visualize(out: &mut Value, thread_id: &str, html_path: &Path) {
    if let Ok(viz) = export_review_visualize_for_html(html_path, thread_id) {
        if let Some(obj) = out.as_object_mut() {
            for k in [
                "codex_context",
                "delivery_mode",
                "codex_visualize_ref",
                "codex_visualize_path",
                "codex_visualize_bytes",
                "codex_visualize_truncated",
            ] {
                if let Some(v) = viz.get(k) {
                    obj.insert(k.to_string(), v.clone());
                }
            }
        }
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建目录失败 {:?}: {}", parent, e))?;
    }
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp.{}.{}", std::process::id(), seq));
    std::fs::write(&tmp, bytes).map_err(|e| format!("写入临时可视化文件失败: {}", e))?;
    std::fs::rename(&tmp, path).or_else(|_| {
        std::fs::copy(&tmp, path).and_then(|_| std::fs::remove_file(&tmp)).map(|_| ())
    }).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("替换可视化文件失败 {:?}: {}", path, e)
    })?;
    Ok(())
}

const VIZ_FRAGMENT_TEMPLATE: &str = r##"<div id="__VIZ_ROOT_ID__" class="sv-wrap">
<style>
#__VIZ_ROOT_ID__ {
  --sv-add-bg: light-dark(rgba(46, 160, 67, 0.14), rgba(46, 160, 67, 0.20));
  --sv-del-bg: light-dark(rgba(248, 81, 73, 0.13), rgba(248, 81, 73, 0.20));
  --sv-add-solid: light-dark(rgb(233, 245, 236), rgb(24, 45, 31));
  --sv-del-solid: light-dark(rgb(250, 235, 235), rgb(50, 26, 28));
  --sv-ctx-solid: var(--background, light-dark(rgb(255,255,255), rgb(24,24,24)));
  --sv-empty-solid: light-dark(rgb(244, 244, 245), rgb(28, 28, 30));
  --sv-add-hl: light-dark(rgba(46, 160, 67, 0.32), rgba(63, 185, 80, 0.40));
  --sv-del-hl: light-dark(rgba(248, 81, 73, 0.30), rgba(248, 81, 73, 0.42));
  --sv-gutter-bg: light-dark(rgb(246, 246, 248), rgb(28, 28, 32));
  --sv-hunk-bg: light-dark(rgba(56, 139, 253, 0.12), rgba(56, 139, 253, 0.16));
  --sv-font-mono: "SF Mono", Consolas, "Cascadia Mono", Menlo, "Liberation Mono", "Microsoft YaHei", monospace;
  color: var(--foreground, #eee);
  font-size: var(--font-size-base, 14px);
  line-height: 1.45;
  width: 100% !important;
  max-width: 100% !important;
  min-width: 0 !important;
  box-sizing: border-box !important;
  margin: 0 !important;
  padding: 0 !important;
}
#__VIZ_ROOT_ID__ *, #__VIZ_ROOT_ID__ *::before, #__VIZ_ROOT_ID__ *::after { box-sizing: border-box !important; }
#__VIZ_ROOT_ID__ div, #__VIZ_ROOT_ID__ span, #__VIZ_ROOT_ID__ button, #__VIZ_ROOT_ID__ select { font-family: inherit; }
#__VIZ_ROOT_ID__ .sv-top { display: flex !important; flex-wrap: wrap; align-items: baseline; gap: 8px 12px; margin: 0 0 6px !important; padding: 0 !important; }
#__VIZ_ROOT_ID__ .sv-title { font-weight: 600; font-size: 15px; line-height: 1.4; margin: 0 !important; padding: 0 !important; overflow-wrap: anywhere; }
#__VIZ_ROOT_ID__ .sv-counts { font-variant-numeric: tabular-nums; font-size: 13px; font-weight: 600; white-space: nowrap; }
#__VIZ_ROOT_ID__ .sv-add { color: var(--green, #2ea043) !important; }
#__VIZ_ROOT_ID__ .sv-del { color: var(--red, #e5534b) !important; }
#__VIZ_ROOT_ID__ .sv-url { font-family: var(--sv-font-mono); font-size: 12px; line-height: 18px; color: var(--muted-foreground, #999); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; margin: 0 0 4px !important; padding: 0 !important; }
#__VIZ_ROOT_ID__ .sv-msg { font-size: 13px; line-height: 20px; color: var(--foreground, #eee); margin: 0 0 8px !important; padding: 0 !important; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
#__VIZ_ROOT_ID__ .sv-trunc-banner { display: none; font-size: 12px; line-height: 20px; padding: 4px 8px !important; margin: 0 0 6px !important; border-radius: 6px; background: var(--sv-hunk-bg); color: var(--muted-foreground, #aaa); }
#__VIZ_ROOT_ID__ .sv-toolbar { display: flex !important; flex-direction: row !important; flex-wrap: wrap; align-items: center; gap: 6px; padding: 6px 0 !important; margin: 0 !important; border-top: 1px solid var(--border, #333); border-bottom: 1px solid var(--border, #333); background: transparent !important; }
#__VIZ_ROOT_ID__ .sv-sep { flex: 1 1 auto; min-width: 4px; }
#__VIZ_ROOT_ID__ .sv-select-wrap { display: flex !important; flex-direction: row !important; align-items: center; gap: 6px; flex: 1 1 240px; min-width: 160px; max-width: 100%; }
#__VIZ_ROOT_ID__ .sv-select-wrap select { flex: 1 1 auto; min-width: 0; max-width: 100%; font-size: 12px !important; height: 28px !important; min-height: 28px !important; padding: 0 8px !important; }
#__VIZ_ROOT_ID__ .sv-file-counter { font-size: 12px; color: var(--muted-foreground, #999); font-variant-numeric: tabular-nums; white-space: nowrap; }
#__VIZ_ROOT_ID__ .sv-filebar { display: flex !important; flex-direction: row !important; gap: 4px; overflow-x: auto; padding: 6px 0 4px !important; margin: 0 !important; border: 0 !important; scrollbar-width: thin; }
#__VIZ_ROOT_ID__ .sv-chip { white-space: nowrap; font-size: 12px !important; min-height: 26px !important; height: 26px !important; padding: 0 8px !important; flex: 0 0 auto; }
#__VIZ_ROOT_ID__ .sv-chip.is-selected { background: color-mix(in srgb, var(--primary, #339cff) 22%, transparent) !important; color: var(--foreground, #fff) !important; border-color: var(--primary, #339cff) !important; }

#__VIZ_ROOT_ID__ .sv-stage { margin: 4px 0 0 !important; padding: 0 !important; width: 100% !important; }
#__VIZ_ROOT_ID__ .sv-file-block { border: 1px solid var(--border, #333); border-radius: 10px; overflow: hidden !important; margin: 0 0 10px !important; padding: 0 !important; background: var(--background, #181818); width: 100% !important; display: block !important; }
#__VIZ_ROOT_ID__ .sv-file-head { display: flex !important; flex-direction: row !important; flex-wrap: wrap; align-items: center; gap: 8px; padding: 6px 10px !important; margin: 0 !important; background: var(--card, #222); border-bottom: 1px solid var(--border, #333); font-size: 12px; line-height: 18px; }
#__VIZ_ROOT_ID__ .sv-file-path { font-family: var(--sv-font-mono); font-weight: 600; color: var(--foreground, #eee); overflow-wrap: anywhere; min-width: 0; flex: 1 1 180px; }
#__VIZ_ROOT_ID__ .sv-meta-tag { font-size: 11px; line-height: 16px; padding: 1px 6px !important; border-radius: 4px; background: light-dark(rgba(128,128,128,0.12), rgba(128,128,128,0.2)); color: var(--muted-foreground, #aaa); white-space: nowrap; }
#__VIZ_ROOT_ID__ .sv-conflict-tag { font-size: 11px; line-height: 16px; padding: 1px 6px !important; border-radius: 4px; background: light-dark(rgba(248,81,73,0.16), rgba(248,81,73,0.25)); color: var(--red, #e5534b); white-space: nowrap; }
#__VIZ_ROOT_ID__ .sv-prop { padding: 5px 10px !important; font-size: 12px; line-height: 18px; font-family: var(--sv-font-mono); color: var(--muted-foreground, #aaa); border-bottom: 1px solid var(--border, #333); white-space: pre-wrap; }
#__VIZ_ROOT_ID__ .sv-binary { padding: 10px 12px !important; font-size: 12px; line-height: 20px; font-family: var(--sv-font-mono); color: var(--muted-foreground, #aaa); white-space: pre-wrap; }
#__VIZ_ROOT_ID__ .sv-empty { padding: 20px 12px !important; text-align: center; color: var(--muted-foreground, #aaa); font-size: 13px; }

#__VIZ_ROOT_ID__ .sv-vscroll {
  display: block !important;
  position: relative !important;
  width: 100% !important;
  max-height: min(56vh, 560px) !important;
  overflow-y: auto !important;
  overflow-x: hidden !important;
  overscroll-behavior: contain;
  margin: 0 !important; padding: 0 !important;
  border: 0 !important;
  font-family: var(--sv-font-mono) !important;
  background: var(--background, #181818);
  font-size: inherit;
  line-height: 1.5;
}
#__VIZ_ROOT_ID__ .sv-split-row, #__VIZ_ROOT_ID__ .sv-pane, #__VIZ_ROOT_ID__ .sv-lines {
  font-family: var(--sv-font-mono) !important;
  margin: 0 !important; padding: 0 !important;
}
#__VIZ_ROOT_ID__ .sv-hbar {
  display: block !important;
  position: relative !important;
  height: 24px !important;
  line-height: 24px !important;
  width: 100% !important;
  margin: 0 !important;
  padding: 0 12px !important;
  border-top: 1px solid var(--border, #333) !important;
  border-bottom: 1px solid var(--border, #333) !important;
  background: var(--sv-hunk-bg, rgba(64, 128, 200, 0.12)) !important;
  color: var(--muted-foreground, #aaa) !important;
  font-family: var(--sv-font-mono) !important;
  font-size: 12px !important;
  white-space: nowrap !important;
  overflow: hidden !important;
  text-overflow: ellipsis !important;
  user-select: none !important;
  box-sizing: border-box !important;
}
#__VIZ_ROOT_ID__ .sv-vscroll > .sv-hbar:first-child { border-top: 0 !important; }
#__VIZ_ROOT_ID__ .sv-code-body { background: transparent !important; }
#__VIZ_ROOT_ID__ .sv-split-hunk, #__VIZ_ROOT_ID__ .sv-inline-hunk, #__VIZ_ROOT_ID__ .sv-side, #__VIZ_ROOT_ID__ .sv-gut-col, #__VIZ_ROOT_ID__ .sv-code-scroll {
  margin: 0 !important; padding: 0 !important;
  font-family: var(--sv-font-mono) !important;
}
#__VIZ_ROOT_ID__ .sv-gut-col {
  background: var(--sv-gutter-bg) !important;
  flex-shrink: 0 !important;
  user-select: none !important;
}
#__VIZ_ROOT_ID__ .sv-gut-col:not(.sv-gut-dual) {
  width: 44px !important;
  min-width: 44px !important;
  max-width: 44px !important;
  flex: 0 0 44px !important;
}
#__VIZ_ROOT_ID__ .sv-gut-col.sv-gut-dual {
  width: 84px !important;
  min-width: 84px !important;
  max-width: 84px !important;
  flex: 0 0 84px !important;
}
#__VIZ_ROOT_ID__ .sv-num-cell {
  display: block !important;
  width: 100% !important;
  height: var(--sv-lh, 21px) !important;
  min-height: var(--sv-lh, 21px) !important;
  max-height: var(--sv-lh, 21px) !important;
  line-height: var(--sv-lh, 21px) !important;
  font-size: var(--sv-gfs, 12px) !important;
  margin: 0 !important;
  padding: 0 8px 0 2px !important;
  border: 0 !important;
  text-align: right !important;
  white-space: nowrap !important;
  overflow: hidden !important;
  font-family: var(--sv-font-mono) !important;
  font-variant-numeric: tabular-nums !important;
  color: var(--muted-foreground, #888) !important;
  background: var(--sv-gutter-bg) !important;
  box-sizing: border-box !important;
}
#__VIZ_ROOT_ID__ .sv-num-cell.sv-dual-cell {
  display: flex !important;
  flex-direction: row !important;
  width: 100% !important;
  padding: 0 !important;
}
#__VIZ_ROOT_ID__ .sv-dual-cell .sv-on, #__VIZ_ROOT_ID__ .sv-dual-cell .sv-nn { display: inline-block !important; flex: 0 0 42px !important; width: 42px !important; height: var(--sv-lh, 21px) !important; line-height: var(--sv-lh, 21px) !important; text-align: right !important; padding: 0 5px 0 0 !important; margin: 0 !important; border: 0 !important; background: transparent !important; font-family: inherit !important; font-size: inherit !important; }
#__VIZ_ROOT_ID__ .sv-dual-cell .sv-nn { border-left: 1px solid var(--border, #333); }
#__VIZ_ROOT_ID__ .sv-gut-col { border-right: 1px solid var(--border, #333) !important; }
#__VIZ_ROOT_ID__ .sv-side-l .sv-code-scroll { border-right: 1px solid var(--border, #333) !important; }
#__VIZ_ROOT_ID__ .sv-code-scroll {
  display: block !important;
  flex: 1 1 auto !important;
  min-width: 0 !important;
  border: 0 !important;
  overflow-x: auto !important;
  overflow-y: hidden !important;
  scrollbar-width: thin;
  background: var(--background, #181818) !important;
  position: relative !important;
}
#__VIZ_ROOT_ID__ .sv-code-body {
  display: block !important;
  min-width: 0 !important;
  margin: 0 !important;
  padding: 0 !important;
  border: 0 !important;
  height: auto !important;
  background: transparent !important;
}
#__VIZ_ROOT_ID__ .sv-split-hunk, #__VIZ_ROOT_ID__ .sv-inline-hunk, #__VIZ_ROOT_ID__ .sv-side {
  margin: 0 !important; padding: 0 !important; border: 0 !important; height: auto !important;
}
#__VIZ_ROOT_ID__ .sv-side {
  width: 50% !important; min-width: 0 !important; max-width: 50% !important;
  display: flex !important; flex-direction: row !important;
}
#__VIZ_ROOT_ID__ .sv-inline-hunk { display: flex !important; flex-direction: row !important; width: 100% !important; }
#__VIZ_ROOT_ID__ .sv-split-hunk { display: flex !important; flex-direction: row !important; align-items: flex-start !important; width: 100% !important; }
#__VIZ_ROOT_ID__ .sv-side-r { border-left: 0 !important; }
#__VIZ_ROOT_ID__ .sv-code-line {
  display: block !important;
  width: 100% !important;
  min-width: 0 !important;
  max-width: 100% !important;
  height: var(--sv-lh, 21px) !important;
  min-height: var(--sv-lh, 21px) !important;
  max-height: var(--sv-lh, 21px) !important;
  line-height: var(--sv-lh, 21px) !important;
  padding: 0 16px 0 6px !important;
  margin: 0 !important;
  border: 0 !important;
  white-space: pre !important;
  overflow: visible !important;
  word-break: normal !important;
  overflow-wrap: normal !important;
  font-family: var(--sv-font-mono) !important;
  font-size: inherit !important;
  color: var(--foreground, #eee) !important;
  background: transparent !important;
  box-sizing: border-box !important;
}
#__VIZ_ROOT_ID__ .sv-code-line span { margin: 0 !important; padding: 0 !important; border: 0 !important; font-family: inherit !important; font-size: inherit !important; line-height: inherit !important; display: inline !important; }
#__VIZ_ROOT_ID__ .sv-code-line .sv-hl { background: var(--sv-add-hl, rgba(63, 185, 80, 0.4)) !important; border-radius: 2px !important; }
#__VIZ_ROOT_ID__ .sv-code-line.sv-del-line .sv-hl { background: var(--sv-del-hl, rgba(248, 81, 73, 0.42)) !important; }
#__VIZ_ROOT_ID__ .sv-code-line.sv-add-line { background: var(--sv-add-bg) !important; }
#__VIZ_ROOT_ID__ .sv-code-line.sv-del-line { background: var(--sv-del-bg) !important; }
#__VIZ_ROOT_ID__ .sv-code-line.sv-code-empty {
  background-color: light-dark(rgba(128, 128, 128, 0.10), rgba(255, 255, 255, 0.05)) !important;
  background-image: repeating-linear-gradient(135deg, transparent, transparent 5px, light-dark(rgba(128,128,128,0.05), rgba(255,255,255,0.025)) 5px, light-dark(rgba(128,128,128,0.05), rgba(255,255,255,0.025)) 10px) !important;
}
#__VIZ_ROOT_ID__ .sv-toolbar .btn { white-space: nowrap !important; flex-shrink: 0 !important; }
#__VIZ_ROOT_ID__ .sv-code-line .sv-sg { display: inline-block !important; width: 1.25em !important; color: var(--muted-foreground, #999) !important; user-select: none; }
#__VIZ_ROOT_ID__ .sv-trunc-note { padding: 5px 10px !important; font-size: 12px; line-height: 18px; color: var(--muted-foreground, #aaa); background: var(--card, #222); border-top: 1px solid var(--border, #333); }
#__VIZ_ROOT_ID__ .sv-footer { display: flex !important; flex-direction: row !important; flex-wrap: wrap; align-items: center; gap: 6px; padding: 8px 0 0 !important; margin: 0 !important; border-top: 1px solid var(--border, #333); }
#__VIZ_ROOT_ID__ .sv-status { flex: 1 1 100%; font-size: 12px; line-height: 18px; color: var(--muted-foreground, #aaa); min-height: 1.2em; }
#__VIZ_ROOT_ID__ .sv-dialog-backdrop { position: fixed !important; inset: 0; background: rgba(0,0,0,0.45); z-index: 9999; display: flex !important; align-items: center; justify-content: center; padding: 16px; }
#__VIZ_ROOT_ID__ .sv-dialog { width: 100% !important; max-width: 620px; display: flex !important; flex-direction: column !important; gap: 10px; }
#__VIZ_ROOT_ID__ .sv-dialog-title { font-weight: 600; font-size: 15px; }
#__VIZ_ROOT_ID__ .sv-ta { width: 100% !important; font-family: var(--sv-font-mono) !important; font-size: 12px !important; resize: vertical; }
#__VIZ_ROOT_ID__ .sv-dialog-actions { justify-content: flex-end; gap: 8px; }
#__VIZ_ROOT_ID__ .sv-dialog-hint { font-size: 12px; }
@media (max-width: 640px) {

  #__VIZ_ROOT_ID__ .sv-vscroll { max-height: 58vh !important; }
  #__VIZ_ROOT_ID__ .sv-toolbar .btn { font-size: 12px !important; padding-inline: 8px !important; }
  #__VIZ_ROOT_ID__ .sv-split-hunk { flex-direction: column !important; }
  #__VIZ_ROOT_ID__ .sv-side { width: 100% !important; flex: 1 1 100% !important; }
  #__VIZ_ROOT_ID__ .sv-side-r { border-left: 0 !important; border-top: 1px dashed var(--border, #333) !important; }
}
</style>

<div class="sv-top">
  <h3 class="sv-title" data-role="title">SVN 代码审阅</h3>
  <span class="sv-counts"><span class="sv-add" data-role="add-total">+0</span> <span class="sv-del" data-role="del-total">-0</span></span>
</div>
<div class="sv-url" data-role="url-line"></div>
<div class="sv-msg" data-role="msg-line"></div>
<div class="sv-trunc-banner" data-role="trunc-banner">部分超大 diff 在内嵌预览中做了压缩展示；完整逐行内容请复制 HTML 路径用浏览器打开查看。</div>

<div class="sv-toolbar">
  <button type="button" class="btn btn-sm" data-role="btn-mode" aria-pressed="true">并排视图</button>
  <button type="button" class="btn btn-sm btn-ghost" data-role="btn-all" aria-pressed="false">连续看全部</button>
  <button type="button" class="btn btn-sm btn-ghost" data-role="btn-toggle-files">文件条</button>
  <button type="button" class="btn btn-sm btn-ghost" data-role="btn-link-scroll" aria-pressed="true">联动横滑</button>
  <span class="sv-sep"></span>
  <button type="button" class="btn btn-sm btn-ghost" data-role="btn-prev-hunk" data-tooltip="上一处变更 (k)">↑ 上一处</button>
  <button type="button" class="btn btn-sm btn-ghost" data-role="btn-next-hunk" data-tooltip="下一处变更 (j)">↓ 下一处</button>
  <span class="sv-sep"></span>
  <button type="button" class="btn btn-sm btn-ghost" data-role="btn-font-dec" data-tooltip="减小字号">A-</button>
  <span class="text-small text-muted tabular-nums" data-role="font-label">14px</span>
  <button type="button" class="btn btn-sm btn-ghost" data-role="btn-font-inc" data-tooltip="增大字号">A+</button>
</div>

<div class="sv-filebar" data-role="filebar"></div>

<div class="sv-toolbar" style="border-top:0">
  <button type="button" class="btn btn-sm btn-ghost" data-role="btn-prev-file" data-tooltip="上一个文件 ([)">◀</button>
  <div class="sv-select-wrap">
    <select class="form-select" data-role="file-select" aria-label="选择文件"></select>
  </div>
  <button type="button" class="btn btn-sm btn-ghost" data-role="btn-next-file" data-tooltip="下一个文件 (])">▶</button>
  <span class="sv-file-counter" data-role="file-counter">1 / 1</span>
</div>

<div class="sv-stage" data-role="stage" aria-live="polite"></div>

<div class="sv-footer">
  <button type="button" class="btn btn-primary btn-sm" data-role="btn-commit">确认提交给 Agent</button>
  <button type="button" class="btn btn-sm" data-role="btn-resolve" style="display:none">让 Agent 处理冲突</button>
  <button type="button" class="btn btn-sm" data-role="btn-copy-cmd">复制提交指令</button>
  <button type="button" class="btn btn-sm btn-ghost" data-role="btn-copy-path">复制 HTML 路径</button>
  <button type="button" class="btn btn-sm btn-ghost" data-role="btn-expand">放大查看</button>
  <div class="sv-status" data-role="status" aria-live="polite"></div>
</div>

<script id="__VIZ_DATA_ID__" type="application/json">__VIZ_PAYLOAD_JSON__</script>
<script>__VIZ_JS__</script>
</div>
"##;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uuidv7_date_matches_codex_module() {
        let tid = "01a2b234-51d1-73f0-a74b-8944644ac8f9";
        let (y, m, d) = thread_date_parts(tid).unwrap();
        assert_eq!((y, m, d), (2026, 12, 26));
    }

    #[test]
    fn thread_id_validation_and_meta_extraction() {
        assert!(is_valid_thread_id("01a2b234-51d1-73f0-a74b-8944644ac8f9"));
        assert!(!is_valid_thread_id("../evil"));
        assert!(!is_valid_thread_id(""));
        let meta = json!({"x-codex-turn-metadata": "{\"thread_id\":\"01a2b234-51d1-73f0-a74b-8944644ac8f9\"}"});
        assert_eq!(thread_id_from_meta(&meta).unwrap(), "01a2b234-51d1-73f0-a74b-8944644ac8f9");
    }

    #[test]
    fn viz_fragment_respects_budget_and_escapes_html() {
        let big_line = "<script>alert('xss')</script> & ".repeat(50);
        let mut lines = Vec::new();
        for i in 0..40000 {
            lines.push(json!({"t": if i % 3 == 0 { "del" } else { "add" }, "old": i, "new": i, "s": format!("{} line {}", big_line, i), "spans": [[0, 5]]}));
        }
        let meta = json!({
            "id": "rv-test",
            "title": "测试审阅",
            "kind": "edit",
            "files": [{"id": "f1", "path": "src/a.py", "change": "modified", "additions": 30000, "deletions": 10000, "binary": false, "hunks": [{"old_start": 1, "old_count": 1, "new_start": 1, "new_count": 1, "lines": lines}]}]
        });
        let (frag, tr, _) = build_viz_fragment_html(&meta, Path::new("D:\\review\\test.html"), "abcdef1234567890");
        assert!(frag.len() <= MAX_VIZ_BYTES, "fragment too large: {}", frag.len());
        assert!(tr);
        assert!(frag.contains("\\u003cscript\\u003e"), "script tag must be escaped inside JSON");
        assert!(!frag.contains("<!doctype"));
        assert!(!frag.contains("<html"));
    }
}
