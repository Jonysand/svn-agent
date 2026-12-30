use crate::engine::SvnEngine;
use crate::review::diff::{bytes_to_text, has_conflict_markers};
use crate::review::store::{now_secs, ReviewStore};
use base64::Engine;
use serde_json::{json, Value};
use sha1::{Digest, Sha1};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const BUNDLE_SCHEMA: &str = "svn-agent/review-bundle/v1";
pub const DATA_ELEMENT_ID: &str = "svn-agent-review-data";

// ---------------- Pure Rust SHA-256 (FIPS 180-4, no external crate needed) ----------------
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([chunk[i * 4], chunk[i * 4 + 1], chunk[i * 4 + 2], chunk[i * 4 + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let mut a = h[0]; let mut b = h[1]; let mut c = h[2]; let mut d = h[3];
        let mut e = h[4]; let mut f = h[5]; let mut g = h[6]; let mut hh = h[7];
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g; g = f; f = e; e = d.wrapping_add(temp1);
            d = c; c = b; b = a; a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a); h[1] = h[1].wrapping_add(b); h[2] = h[2].wrapping_add(c); h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e); h[5] = h[5].wrapping_add(f); h[6] = h[6].wrapping_add(g); h[7] = h[7].wrapping_add(hh);
    }
    let mut out = String::with_capacity(64);
    for v in h {
        out.push_str(&format!("{:08x}", v));
    }
    out
}

fn sha1_hex(data: &[u8]) -> String {
    format!("{:x}", Sha1::digest(data))
}

// ---------------- Payload / Hash computation ----------------
fn file_commit_entry(f: &Value) -> Value {
    json!({
        "path": f.get("path").and_then(|v| v.as_str()).unwrap_or(""),
        "url": f.get("url").and_then(|v| v.as_str()).unwrap_or(""),
        "local_path": f.get("local_path").and_then(|v| v.as_str()).unwrap_or(""),
        "change": f.get("change").and_then(|v| v.as_str()).unwrap_or(""),
        "is_dir": f.get("is_dir").and_then(|v| v.as_bool()).unwrap_or(false),
        "base_rev": f.get("base_rev").and_then(|v| v.as_i64()).unwrap_or(-1),
        "new_blob": f.get("new_blob").and_then(|v| v.as_str()).unwrap_or(""),
        "old_blob": f.get("old_blob").and_then(|v| v.as_str()).unwrap_or(""),
        "prop_changes": f.get("prop_changes").cloned().unwrap_or(json!([])),
    })
}

pub fn content_digest_input(meta: &Value) -> String {
    // Length-prefixed fields: unambiguous across JS and Rust, immune to JSON key ordering / number formatting.
    let mut fields: Vec<String> = Vec::new();
    let s_of = |k: &str| meta.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    fields.push(s_of("kind"));
    fields.push(s_of("base_url"));
    fields.push(s_of("dst_url"));
    fields.push(s_of("src_url"));
    fields.push(s_of("mergeinfo_new_value"));
    let wc_path = s_of("wc_path");
    let extra_wc = meta.get("extra").and_then(|e| e.get("wc_path")).and_then(|v| v.as_str()).unwrap_or("");
    fields.push(if wc_path.is_empty() { extra_wc.to_string() } else { wc_path });
    let sparse_flag = meta.get("extra").and_then(|e| e.get("sparse_wc_commit")).and_then(|v| v.as_bool()).unwrap_or(true);
    fields.push(if sparse_flag { "1" } else { "0" }.to_string());
    fields.push(if meta.get("extra").and_then(|e| e.get("wc_commit")).and_then(|v| v.as_bool()).unwrap_or(false) { "1" } else { "0" }.to_string());

    // Append each file's fields individually into the flat field list (preserving array order).
    if let Some(files) = meta.get("files").and_then(|v| v.as_array()) {
        fields.push(files.len().to_string());
        for f in files {
            fields.push(f.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string());
            let fe = file_commit_entry(f);
            fields.push(fe["path"].as_str().unwrap_or("").to_string());
            fields.push(fe["url"].as_str().unwrap_or("").to_string());
            fields.push(fe["local_path"].as_str().unwrap_or("").to_string());
            fields.push(fe["change"].as_str().unwrap_or("").to_string());
            fields.push(if fe["is_dir"].as_bool().unwrap_or(false) { "1" } else { "0" }.to_string());
            fields.push(fe["base_rev"].as_i64().unwrap_or(-1).to_string());
            fields.push(fe["new_blob"].as_str().unwrap_or("").to_string());
            fields.push(fe["old_blob"].as_str().unwrap_or("").to_string());
            let is_bin_f = f.get("binary").and_then(|v| v.as_bool()).unwrap_or(false);
            if is_bin_f {
                fields.push(f.get("new_md5").and_then(|v| v.as_str()).unwrap_or("").to_string());
                fields.push(f.get("new_size").and_then(|v| v.as_i64()).unwrap_or(-1).to_string());
                fields.push(f.get("source_url").and_then(|v| v.as_str()).unwrap_or("").to_string());
                fields.push(f.get("source_rev").and_then(|v| v.as_i64()).unwrap_or(-1).to_string());
            }
            // Bind displayed diff rows (type + old_lineno + new_lineno + text) to integrity hash so hunks cannot lie about bytes.
            let mut hline_count = 0usize;
            let mut hline_fields: Vec<String> = Vec::new();
            if let Some(hunks) = f.get("hunks").and_then(|v| v.as_array()) {
                hline_fields.push(format!("H{}:", hunks.len()));
                for h in hunks {
                    let hdr = h.get("header").and_then(|x| x.as_str()).unwrap_or("").to_string();
                    hline_fields.push(hdr);
                    hline_count += 1;
                    let lines = h.get("lines").and_then(|x| x.as_array()).cloned().unwrap_or_default();
                    hline_fields.push(format!("L{}:", lines.len()));
                    for ln in lines {
                        let t = ln.get("t").and_then(|x| x.as_str()).unwrap_or("ctx").to_string();
                        let o = ln.get("old").and_then(|x| x.as_i64()).unwrap_or(0).to_string();
                        let n = ln.get("new").and_then(|x| x.as_i64()).unwrap_or(0).to_string();
                        let s = ln.get("s").and_then(|x| x.as_str()).unwrap_or("").to_string();
                        hline_fields.push(t); hline_fields.push(o); hline_fields.push(n); hline_fields.push(s);
                        hline_count += 1;
                    }
                }
            }
            fields.push(hline_count.to_string());
            fields.extend(hline_fields);
            // prop_changes canonical string (sorted by name+action)
            let mut pcs: Vec<(String, String, String)> = Vec::new();
            if let Some(arr) = f.get("prop_changes").and_then(|v| v.as_array()) {
                for p in arr {
                    let n = p.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    let act = p.get("action").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    let val = p.get("new").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    if n == "(local WC props)" { continue; }
                    pcs.push((n, act, val));
                }
            }
            pcs.sort();
            fields.push(pcs.len().to_string());
            for (n, act, val) in pcs {
                fields.push(n); fields.push(act); fields.push(val);
            }
        }
    } else {
        fields.push("0".to_string());
    }

    let mut out = String::new();
    for f in fields {
        out.push_str(&format!("{}:{}|", f.len(), f));
    }
    out
}

pub fn compute_content_sha256(meta: &Value) -> String {
    sha256_hex(content_digest_input(meta).as_bytes())
}

/// Compute the exact same `content_sha256` as an exported HTML bundle for a local store review.
/// Store `review.json` omits `hunks` (rebuilt from blobs at export time), so we hydrate them identically here.
pub fn content_sha256_for_store_meta(store: &ReviewStore, meta: &Value) -> String {
    compute_content_sha256(&hydrate_meta_hunks(store, meta))
}

pub fn hydrate_meta_hunks(store: &ReviewStore, meta: &Value) -> Value {
    let id = meta.get("id").and_then(|v| v.as_str()).unwrap_or("");
    let mut enriched = meta.clone();
    if let Some(files) = enriched.get_mut("files").and_then(|v| v.as_array_mut()) {
        for f in files.iter_mut() {
            let is_bin = f.get("binary").and_then(|v| v.as_bool()).unwrap_or(false);
            if is_bin {
                f["hunks"] = json!([]);
            } else {
                let ok = f.get("old_blob").and_then(|v| v.as_str()).unwrap_or("");
                let nk = f.get("new_blob").and_then(|v| v.as_str()).unwrap_or("");
                let ob = if ok.is_empty() { Vec::new() } else { store.load_blob(id, ok).unwrap_or_default() };
                let nb = if nk.is_empty() { Vec::new() } else { store.load_blob(id, nk).unwrap_or_default() };
                let rel = f.get("path").and_then(|v| v.as_str()).unwrap_or("file");
                let ch = f.get("change").and_then(|v| v.as_str()).unwrap_or("modified");
                let la = if ch == "added" { format!("a/{} (nonexistent)", rel) } else { format!("a/{}", rel) };
                let lb = if ch == "deleted" { format!("b/{} (deleted)", rel) } else { format!("b/{}", rel) };
                let dt = crate::ffi::diff_strings(&ob, &nb, &la, &lb).unwrap_or_default();
                let (hunks, _, _) = crate::review::diff::build_diff_model(&dt);
                f["hunks"] = json!(hunks);
            }
        }
    }
    enriched
}

pub fn commit_digest_input(meta: &Value) -> String {
    // Commits are bound to content digest + exact message + exact ordered list of included file IDs.
    let mut included_ids: Vec<String> = Vec::new();
    if let Some(files) = meta.get("files").and_then(|v| v.as_array()) {
        for f in files {
            if f.get("included").and_then(|v| v.as_bool()).unwrap_or(true) {
                included_ids.push(f.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string());
            }
        }
    }
    let mut out = content_digest_input(meta);
    let msg = meta.get("message").and_then(|v| v.as_str()).unwrap_or("");
    out.push_str(&format!("MSG{}:{}|", msg.len(), msg));
    out.push_str(&format!("INC{}:", included_ids.join(",").len()));
    out.push_str(&included_ids.join(","));
    out.push('|');
    out
}

pub fn compute_commit_sha256(meta: &Value) -> String {
    sha256_hex(commit_digest_input(meta).as_bytes())
}

// ---------------- HTML Export ----------------
pub fn default_html_filename(meta: &Value) -> String {
    let id = meta.get("id").and_then(|v| v.as_str()).unwrap_or("review");
    let kind = meta.get("kind").and_then(|v| v.as_str()).unwrap_or("ops");
    let tag = if meta.get("readonly").and_then(|v| v.as_bool()).unwrap_or(false) || crate::review::is_readonly_kind(kind) {
        "readonly"
    } else {
        "commit"
    };
    format!("svn-review-{}-{}.html", tag, sanitize_file_part(id))
}

pub fn default_html_path(store: &ReviewStore, meta: &Value) -> PathBuf {
    if let Some(p) = meta.get("bundle_file_path").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
        return PathBuf::from(p);
    }
    store
        .reviews_dir()
        .join(sanitize_file_part(meta.get("id").and_then(|v| v.as_str()).unwrap_or("review")))
        .join(default_html_filename(meta))
}

fn sanitize_file_part(s: &str) -> String {
    let out: String = s
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
        .collect();
    out.trim_matches('-').chars().take(80).collect()
}

/// Expand Windows 8.3 short path components into long paths for readable user-facing paths.
pub fn long_path_string(p: &Path) -> String {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        unsafe extern "system" {
            fn GetLongPathNameW(lpszShortPath: *const u16, lpszLongPath: *mut u16, cchBuffer: u32) -> u32;
        }
        // Canonicalize (lexically, after file exists OR via parent canonicalize) to get real casing too.
        let input_wide: Vec<u16> = p.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        unsafe {
            let n = GetLongPathNameW(input_wide.as_ptr(), std::ptr::null_mut(), 0);
            if n > 0 {
                let mut buf = vec![0u16; n as usize + 2];
                let m = GetLongPathNameW(input_wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32);
                if m > 0 && (m as usize) < buf.len() {
                    let os = std::ffi::OsString::from_wide(&buf[..m as usize]);
                    let s = os.to_string_lossy().to_string();
                    let s2 = s.strip_prefix(r"\\?\").unwrap_or(&s).to_string();
                    return s2;
                }
            }
        }
    }
    p.to_string_lossy().to_string()
}

pub fn export_review_bundle_html(store: &ReviewStore, review_id: &str, out_path: Option<&Path>) -> Result<Value, String> {
    let mut meta = store.get_meta(review_id)?;
    let readonly = meta.get("readonly").and_then(|v| v.as_bool()).unwrap_or(false)
        || crate::review::is_readonly_kind(meta.get("kind").and_then(|v| v.as_str()).unwrap_or(""));

    // Build hunks in parallel for text files only; binary files embed ZERO bytes (metadata marker only).
    let files_meta = meta.get("files").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let n_files = files_meta.len();
    let mut slots: Vec<Option<Value>> = (0..n_files).map(|_| None).collect();
    let workers = 8usize.min(n_files.max(1));
    let mut worker_outputs: Vec<Vec<(usize, Value)>> = Vec::new();
    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for w in 0..workers {
            let fm_slice = &files_meta;
            let store_ref = store;
            handles.push(scope.spawn(move || {
                let mut local = Vec::new();
                let mut idx = w;
                while idx < n_files {
                    let fm = &fm_slice[idx];
                    let is_bin = fm.get("binary").and_then(|v| v.as_bool()).unwrap_or(false);
                    let mut one = fm.clone();
                    if is_bin {
                        one["hunks"] = json!([]);
                        one["old_b64"] = json!("");
                        one["new_b64"] = json!("");
                        one["old_bytes_omitted"] = json!(true);
                        one["new_bytes_omitted"] = json!(true);
                    } else {
                        let ok = fm.get("old_blob").and_then(|v| v.as_str()).unwrap_or("");
                        let nk = fm.get("new_blob").and_then(|v| v.as_str()).unwrap_or("");
                        let ob = if ok.is_empty() { Vec::new() } else { store_ref.load_blob(review_id, ok).unwrap_or_default() };
                        let nb = if nk.is_empty() { Vec::new() } else { store_ref.load_blob(review_id, nk).unwrap_or_default() };
                        let rel = fm.get("path").and_then(|v| v.as_str()).unwrap_or("file");
                        let ch = fm.get("change").and_then(|v| v.as_str()).unwrap_or("modified");
                        let la = if ch == "added" { format!("a/{} (nonexistent)", rel) } else { format!("a/{}", rel) };
                        let lb = if ch == "deleted" { format!("b/{} (deleted)", rel) } else { format!("b/{}", rel) };
                        let dt = crate::ffi::diff_strings(&ob, &nb, &la, &lb).unwrap_or_default();
                        let (hunks, st, _) = crate::review::diff::build_diff_model(&dt);
                        one["hunks"] = json!(hunks);
                        one["additions"] = json!(st.additions);
                        one["deletions"] = json!(st.deletions);
                        one["old_b64"] = json!(if ok.is_empty() { String::new() } else { base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &ob) });
                        one["new_b64"] = json!(if nk.is_empty() { String::new() } else { base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &nb) });
                    }
                    if let Some(obj) = one.as_object_mut() {
                        obj.remove("old_text");
                        obj.remove("new_text");
                        obj.remove("diff_preview");
                        obj.remove("files_view");
                    }
                    local.push((idx, one));
                    idx += workers;
                }
                local
            }));
        }
        for h in handles {
            if let Ok(local) = h.join() {
                worker_outputs.push(local);
            }
        }
    });
    for chunk in worker_outputs {
        for (idx, val) in chunk {
            if idx < slots.len() {
                slots[idx] = Some(val);
            }
        }
    }
    let bundle_files: Vec<Value> = slots.into_iter().flatten().collect();

    // Preserve top-level fields needed for exact commit behavior.
    meta["files"] = json!(bundle_files);
    let final_out_path = out_path.map(|p| p.to_path_buf()).unwrap_or_else(|| default_html_path(store, &meta));
    if let Some(parent) = final_out_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    meta["bundle_file_path"] = json!(long_path_string(&final_out_path));
    if readonly {
        meta["readonly"] = json!(true);
    }

    let content_sha256 = compute_content_sha256(&meta);
    let commit_sha256 = compute_commit_sha256(&meta);
    meta["content_sha256"] = json!(content_sha256);
    meta["commit_sha256"] = json!(commit_sha256);

    let payload = json!({
        "schema": BUNDLE_SCHEMA,
        "exported_at": now_secs(),
        "exported_at_str": crate::review::store::now_iso_local(),
        "source_review_id": review_id,
        "content_sha256": content_sha256,
        "commit_sha256": commit_sha256,
        "readonly": readonly,
        "message_rule": crate::config::message_rule_json(&store.engine.config),
        "commit": build_commit_instructions_summary(&meta),
        "review": meta,
    });

    let mut json_text = serde_json::to_string(&payload).map_err(|e| e.to_string())?;
    // Escape '<', '>', '&' so '</script>' or '<!--' inside code can never break HTML parsing.
    json_text = json_text
        .replace('&', "\\u0026")
        .replace('<', "\\u003c")
        .replace('>', "\\u003e");

    let data_tag = format!(
        "<script id=\"{}\" type=\"application/json\">{}</script>",
        DATA_ELEMENT_ID, json_text
    );
    let html = format!(
        "{}\n<!-- Generated by svn-agent review bundle v1 | commit_sha256={} | content_sha256={} -->\n",
        crate::review::ui_html().trim_start_matches('\u{feff}').replace("<head>", &format!("<head>\n{}", data_tag)),
        commit_sha256,
        content_sha256
    );

    let path = final_out_path;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建 HTML 输出目录失败 {:?}: {}", parent, e))?;
    }
    write_atomic(&path, html.as_bytes())?;

    // Keep store metadata pointing at the canonical exported HTML path (without embedding base64 in review.json).
    if let Ok(mut clean_meta) = store.get_meta(review_id) {
        let pstr = long_path_string(&path);
        if clean_meta.get("bundle_file_path").and_then(|v| v.as_str()) != Some(pstr.as_str()) {
            clean_meta["bundle_file_path"] = json!(pstr);
            let _ = store.save_meta(&clean_meta);
        }
    }

    Ok(json!({
        "ok": true,
        "review_id": review_id,
        "review_html_path": long_path_string(&path),
        "schema": BUNDLE_SCHEMA,
        "readonly": readonly,
        "content_sha256": content_sha256,
        "commit_sha256": commit_sha256,
        "size_bytes": html.len(),
        "self_contained": true,
    }))
}

fn build_commit_instructions_summary(meta: &Value) -> Value {
    let files = meta.get("files").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let included: Vec<Value> = files
        .iter()
        .filter(|f| f.get("included").and_then(|v| v.as_bool()).unwrap_or(true))
        .map(|f| json!({
            "id": f.get("id"),
            "path": f.get("path"),
            "change": f.get("change"),
            "base_rev": f.get("base_rev"),
        }))
        .collect();
    json!({
        "kind": meta.get("kind"),
        "base_url": meta.get("base_url"),
        "dst_url": meta.get("dst_url"),
        "message": meta.get("message"),
        "included_count": included.len(),
        "included_files": included,
        "commit_command": "svn-agent review commit --file <html_path>",
        "mcp_call": {"name": "svn_review_commit", "arguments": {"review_file": "<html_path>", "approve_first": true}},
        "dry_run_command": "svn-agent review dry-run --file <html_path>",
    })
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp{}.{}", std::process::id(), seq));
    std::fs::write(&tmp, bytes).map_err(|e| format!("写入临时文件失败 {:?}: {}", tmp, e))?;
    if path.exists() {
        let _ = std::fs::remove_file(path);
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("重命名写入 {:?} 失败: {}", path, e));
    }
    Ok(())
}

// ---------------- HTML Parse / Verify / Import ----------------
pub struct LoadedBundle {
    pub payload: Value,
    pub meta: Value,
    pub html_path: PathBuf,
}

pub fn extract_json_from_html(html: &str) -> Result<Value, String> {
    // Locate the specific script tag by id (attribute order independent).
    let mut search_from = 0usize;
    while let Some(rel) = html[search_from..].find("<script") {
        let s_start = search_from + rel;
        let tag_end = html[s_start..]
            .find('>')
            .map(|x| s_start + x)
            .ok_or("HTML <script> 标签未闭合")?;
        let open_tag = &html[s_start..=tag_end];
        if open_tag.contains(&format!("id=\"{}\"", DATA_ELEMENT_ID))
            || open_tag.contains(&format!("id='{}'", DATA_ELEMENT_ID))
        {
            let content_start = tag_end + 1;
            let close_rel = html[content_start..]
                .find("</script>")
                .ok_or("HTML 中 review bundle JSON 缺少 </script> 闭合标签")?;
            let raw = &html[content_start..content_start + close_rel];
            return serde_json::from_str(raw.trim())
                .map_err(|e| format!("HTML 内嵌审阅数据 JSON 解析失败: {}", e));
        }
        search_from = tag_end + 1;
    }
    Err("该文件不是 svn-agent 审阅单 HTML（未找到内嵌审阅数据标签）".into())
}

pub fn load_bundle_from_file(path_str: &str) -> Result<LoadedBundle, String> {
    let path = crate::review::local_path_from_input(path_str);
    if !path.is_file() {
        return Err(format!("审阅 HTML 文件不存在: {}", path.display()));
    }
    let bytes = std::fs::read(&path).map_err(|e| format!("读取审阅 HTML 失败: {}", e))?;
    let html = String::from_utf8(bytes).map_err(|_| "审阅 HTML 不是有效的 UTF-8 编码".to_string())?;
    let payload = extract_json_from_html(&html)?;
    if payload.get("schema").and_then(|v| v.as_str()) != Some(BUNDLE_SCHEMA) {
        return Err(format!("不支持的审阅包 schema（期望 {}）", BUNDLE_SCHEMA));
    }
    let meta = payload
        .get("review")
        .cloned()
        .ok_or("审阅包缺少 review 字段")?;

    // Verify hashes + raw blob byte integrity (SHA-1 address check).
    let expect_content = payload.get("content_sha256").and_then(|v| v.as_str()).unwrap_or("");
    let actual_content = compute_content_sha256(&meta);
    if expect_content != actual_content {
        return Err(format!(
            "审阅包内容完整性校验失败：文件内嵌字节或元数据被修改过（期望 content_sha256={}，实际计算={}）。请重新导出审阅单。",
            expect_content, actual_content
        ));
    }

    let files = meta.get("files").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    for f in &files {
        let new_key = f.get("new_blob").and_then(|v| v.as_str()).unwrap_or("");
        let old_key = f.get("old_blob").and_then(|v| v.as_str()).unwrap_or("");
        let new_b64 = f.get("new_b64").and_then(|v| v.as_str()).unwrap_or("");
        let old_b64 = f.get("old_b64").and_then(|v| v.as_str()).unwrap_or("");
        let is_bin_entry = f.get("binary").and_then(|v| v.as_bool()).unwrap_or(false);
        if is_bin_entry {
            let surl = f.get("source_url").and_then(|v| v.as_str()).unwrap_or("");
            let srev = f.get("source_rev").and_then(|v| v.as_i64()).unwrap_or(-1);
            let nmd5 = f.get("new_md5").and_then(|v| v.as_str()).unwrap_or("");
            if surl.is_empty() && nmd5.is_empty() {
                return Err(format!("二进制文件 {} 缺少源标记（source_url 或 new_md5 至少提供一项）", f.get("path").and_then(|v| v.as_str()).unwrap_or("")));
            }
            if surl.is_empty() || srev < 0 {
                if nmd5.is_empty() {
                    return Err(format!("二进制文件 {} 缺少有效的新内容标记", f.get("path").and_then(|v| v.as_str()).unwrap_or("")));
                }
            }
            continue;
        }
        if !new_key.is_empty() {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(new_b64)
                .map_err(|e| format!("文件 {} 的 new_b64 解码失败: {}", f.get("path").and_then(|v| v.as_str()).unwrap_or(""), e))?;
            if sha1_hex(&bytes) != new_key {
                return Err(format!("文件 {} 的新内容字节哈希与 blob key 不匹配（内容被篡改或损坏）", f.get("path").and_then(|v| v.as_str()).unwrap_or("")));
            }
        }
        let f_binary_early = f.get("binary").and_then(|v| v.as_bool()).unwrap_or(false);
        let old_omitted = f.get("old_bytes_omitted").and_then(|v| v.as_bool()).unwrap_or(false) && f_binary_early && old_b64.is_empty();
        let old_bytes = if old_key.is_empty() || old_omitted {
            if !old_key.is_empty() && !old_omitted {
                return Err("文件缺少旧内容字节 old_b64".into());
            }
            Vec::new()
        } else {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(old_b64)
                .map_err(|e| format!("文件 old_b64 解码失败: {}", e))?;
            if sha1_hex(&bytes) != old_key {
                return Err("文件旧内容字节哈希与 blob key 不匹配（内容被篡改或损坏）".into());
            }
            bytes
        };
        // Cross-verify that displayed hunks match the actual byte-derived diff (prevents "looks safe, commits different bytes" attacks).
        let f_binary = f.get("binary").and_then(|v| v.as_bool()).unwrap_or(false);
        if !f_binary {
            let rel = f.get("path").and_then(|v| v.as_str()).unwrap_or("file");
            let ch = f.get("change").and_then(|v| v.as_str()).unwrap_or("modified");
            let la = if ch == "added" { format!("a/{} (nonexistent)", rel) } else { format!("a/{}", rel) };
            let lb = if ch == "added" { format!("b/{}", rel) } else if ch == "deleted" { format!("b/{} (deleted)", rel) } else { format!("b/{}", rel) };
            let new_bytes = if new_key.is_empty() { Vec::new() } else {
                base64::engine::general_purpose::STANDARD.decode(new_b64).map_err(|e| e.to_string())?
            };
            let dt = crate::ffi::diff_strings(&old_bytes, &new_bytes, &la, &lb).unwrap_or_default();
            let (real_hunks, _, _) = crate::review::diff::build_diff_model(&dt);
            if let Some(stored_hunks) = f.get("hunks").and_then(|v| v.as_array()) {
                // Compare line text & types & headers strictly (spans not needed for security of code lines)
                let mut stored_flat = Vec::new();
                for h in stored_hunks {
                    if let Some(ls) = h.get("lines").and_then(|x| x.as_array()) {
                        for l in ls {
                            stored_flat.push((
                                l.get("t").and_then(|x| x.as_str()).unwrap_or("ctx").to_string(),
                                l.get("old").and_then(|x| x.as_i64()).unwrap_or(0),
                                l.get("new").and_then(|x| x.as_i64()).unwrap_or(0),
                                l.get("s").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                            ));
                        }
                    }
                }
                let mut real_flat = Vec::new();
                for h in &real_hunks {
                    if let Some(ls) = h.get("lines").and_then(|x| x.as_array()) {
                        for l in ls {
                            real_flat.push((
                                l.get("t").and_then(|x| x.as_str()).unwrap_or("ctx").to_string(),
                                l.get("old").and_then(|x| x.as_i64()).unwrap_or(0),
                                l.get("new").and_then(|x| x.as_i64()).unwrap_or(0),
                                l.get("s").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                            ));
                        }
                    }
                }
                if stored_flat != real_flat {
                    return Err(format!(
                        "安全拦截：文件 {} 内嵌的 diff 展示行与原始文件字节不一致（展示内容与实际提交内容不符）！请使用未经修改的原始审阅 HTML。",
                        rel
                    ));
                }
            }
        }
    }

    // Verify commit_sha256 consistency too (recomputed from included files + message).
    let expect_commit = payload.get("commit_sha256").and_then(|v| v.as_str()).unwrap_or("");
    let actual_commit = compute_commit_sha256(&meta);
    if expect_commit != actual_commit {
        return Err(format!(
            "审阅包提交参数哈希不匹配：message 或 included 勾选与 commit_sha256 不一致（期望 {}，实际 {}）。若在离线页修改过勾选/说明，请重新导出确认版 HTML，或直接把原 HTML 交给 Agent 并说明要改什么。",
            expect_commit, actual_commit
        ));
    }

    Ok(LoadedBundle { payload, meta, html_path: path })
}

fn receipts_dir(engine: &SvnEngine) -> PathBuf {
    let d = engine.cache.data_dir.join("review_receipts");
    let _ = std::fs::create_dir_all(&d);
    d
}

fn receipt_path(engine: &SvnEngine, commit_sha: &str) -> PathBuf {
    receipts_dir(engine).join(format!("{}.json", commit_sha))
}

fn companion_receipt_path(html_path: &Path) -> PathBuf {
    let stem = html_path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "review".into());
    html_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(format!("{}.receipt.json", stem))
}

fn find_duplicate_receipt(store: &ReviewStore, commit_sha: &str, html_path: &Path) -> Option<Value> {
    let local_rcp = receipt_path(&store.engine, commit_sha);
    if let Ok(s) = std::fs::read_to_string(&local_rcp) {
        if let Ok(v) = serde_json::from_str::<Value>(&s) {
            if v.get("status").and_then(|x| x.as_str()) == Some("committed") {
                return Some(v);
            }
        }
    }
    // Also check if this local review_id was already committed with the exact same content.
    let comp = companion_receipt_path(html_path);
    if let Ok(s) = std::fs::read_to_string(&comp) {
        if let Ok(v) = serde_json::from_str::<Value>(&s) {
            if v.get("status").and_then(|x| x.as_str()) == Some("committed")
                && v.get("commit_sha256").and_then(|x| x.as_str()) == Some(commit_sha)
            {
                return Some(v);
            }
        }
    }
    None
}

pub fn lookup_receipt_for_meta(store: &ReviewStore, meta: &Value, commit_sha: &str, html_path: Option<&Path>) -> Option<Value> {
    if meta.get("readonly").and_then(|v| v.as_bool()).unwrap_or(false)
        || crate::review::is_readonly_kind(meta.get("kind").and_then(|v| v.as_str()).unwrap_or(""))
    {
        return None;
    }
    let _ = meta;
    find_duplicate_receipt(store, commit_sha, html_path.unwrap_or_else(|| Path::new("")))
}

pub fn record_receipt_for_meta(store: &ReviewStore, commit_sha: &str, html_path: Option<&Path>, review_id: &str, commit_res: &Value) -> Value {
    let meta = store.get_meta(review_id).unwrap_or_else(|_| json!({"id": review_id}));
    let default_hp = default_html_path(store, &meta);
    let rcp = record_receipt(store, commit_sha, html_path.unwrap_or(&default_hp), review_id, commit_res);
    if default_hp.is_file() {
        let _ = stamp_receipt_into_html(&default_hp, &rcp);
    }
    rcp
}

fn record_receipt(store: &ReviewStore, commit_sha: &str, html_path: &Path, review_id: &str, commit_res: &Value) -> Value {
    let rev = commit_res
        .get("revision")
        .cloned()
        .or_else(|| commit_res.get("commit_result").and_then(|r| r.get("revision")).cloned())
        .unwrap_or(Value::Null);
    let rev = if rev.is_null() {
        commit_res.get("max_revision").cloned().filter(|v| v.as_i64().unwrap_or(-1) > 0).unwrap_or(rev)
    } else { rev };
    let rcp = json!({
        "status": "committed",
        "commit_sha256": commit_sha,
        "review_id": review_id,
        "revision": rev,
        "committed_at": now_secs(),
        "committed_at_str": crate::review::store::now_iso_local(),
        "source_html": html_path.to_string_lossy(),
        "commit_result": commit_res.get("commit_result").cloned().unwrap_or(Value::Null),
    });
    let _ = write_atomic(&receipt_path(&store.engine, commit_sha), serde_json::to_string_pretty(&rcp).unwrap_or_default().as_bytes());
    if html_path.is_file() {
        let _ = write_atomic(&companion_receipt_path(html_path), serde_json::to_string_pretty(&rcp).unwrap_or_default().as_bytes());
    }
    rcp
}

fn materialize_store_meta(meta: &Value) -> Value {
    // Strip bundle-only b64 fields (blobs are stored content-addressed by store.save_blob).
    let mut m = meta.clone();
    if let Some(files) = m.get_mut("files").and_then(|v| v.as_array_mut()) {
        for f in files.iter_mut() {
            if let Some(obj) = f.as_object_mut() {
                obj.remove("old_b64");
                obj.remove("new_b64");
            }
        }
    }
    m
}

fn ensure_imported_in_store(store: &ReviewStore, b: &LoadedBundle, effective_meta_override: Option<&Value>) -> Result<String, String> {
    let mut target_meta = effective_meta_override.cloned().unwrap_or_else(|| b.meta.clone());
    let orig_id = target_meta.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let safe_orig = sanitize_file_part(&orig_id);

    // Decide a local review_id that does not clobber an unrelated existing review.
    let mut local_id = safe_orig.clone();
    if local_id.is_empty() {
        local_id = store.next_id();
    }
    if let Ok(existing) = store.get_meta(&local_id) {
        let ex_files = existing.get("files").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let new_files = target_meta.get("files").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let same_shape = ex_files.len() == new_files.len()
            && ex_files.iter().zip(new_files.iter()).all(|(a, c)| a.get("path") == c.get("path") && a.get("url") == c.get("url"));
        if !same_shape {
            local_id = format!("{}-html-{}", safe_orig, &crate::review::store::gen_random_hex(2));
        }
    }

    target_meta["id"] = json!(local_id);
    target_meta["imported_from_html"] = json!(b.html_path.to_string_lossy());
    target_meta["imported_at"] = json!(now_secs());
    target_meta["readonly"] = json!(target_meta.get("readonly").and_then(|v| v.as_bool()).unwrap_or(false)
        || crate::review::is_readonly_kind(target_meta.get("kind").and_then(|v| v.as_str()).unwrap_or("")));

    // Restore all blobs into store content-addressed blob storage; enforce blob sha1 == key.
    let files = target_meta.get("files").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let mut clean_files = Vec::with_capacity(files.len());
    for mut f in files {
        let fid_path = f.get("path").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let new_key_expected = f.get("new_blob").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let old_key_expected = f.get("old_blob").and_then(|v| v.as_str()).unwrap_or("").to_string();
        if !new_key_expected.is_empty() {
            let nb = base64::engine::general_purpose::STANDARD
                .decode(f.get("new_b64").and_then(|v| v.as_str()).unwrap_or(""))
                .map_err(|e| e.to_string())?;
            let saved = store.save_blob(&local_id, &nb);
            if saved != new_key_expected {
                return Err(format!("文件 {} blob 存储哈希不匹配", fid_path));
            }
            f["new_size"] = json!(nb.len());
            let is_bin = f.get("binary").and_then(|v| v.as_bool()).unwrap_or(false)
                || crate::review::diff::is_probably_binary(&nb);
            if has_conflict_markers(&bytes_to_text(&nb)) {
                f["conflicted"] = json!(true);
            } else if !is_bin {
                // For text files, conflict is defined by conflict markers (or explicit server-side conflict flag
                // when no new bytes changed). Keep non-marker conflict only if comment marks a merge conflict.
                let cm = f.get("comment").and_then(|v| v.as_str()).unwrap_or("");
                if !cm.contains("【冲突·") {
                    f["conflicted"] = json!(false);
                }
            }
        } else {
            f["new_blob"] = json!("");
            if !f.get("binary").and_then(|v| v.as_bool()).unwrap_or(false) {
                f["new_size"] = json!(0);
            }
        }
        let old_b64_empty_for_binary = f.get("old_bytes_omitted").and_then(|v| v.as_bool()).unwrap_or(false)
            && f.get("old_b64").and_then(|v| v.as_str()).unwrap_or("").is_empty();
        if !old_key_expected.is_empty() && !old_b64_empty_for_binary {
            let ob = base64::engine::general_purpose::STANDARD
                .decode(f.get("old_b64").and_then(|v| v.as_str()).unwrap_or(""))
                .map_err(|e| e.to_string())?;
            let saved_o = store.save_blob(&local_id, &ob);
            if saved_o != old_key_expected {
                return Err(format!("文件 {} 旧内容 blob 哈希不匹配", fid_path));
            }
            f["old_size"] = json!(ob.len());
        } else {
            if old_b64_empty_for_binary {
                let old_sz = f.get("old_size").and_then(|v| v.as_i64()).unwrap_or(0);
                f["old_size"] = json!(old_sz);
            } else if !f.get("binary").and_then(|v| v.as_bool()).unwrap_or(false) {
                f["old_blob"] = json!("");
                f["old_size"] = json!(0);
            }
        }
        // Keep comments empty / omitted in bundle mode (diff-only review), never invent comments.
        if f.get("comments").is_none() {
            f["comments"] = json!([]);
        }
        clean_files.push(f);
    }
    target_meta["files"] = json!(clean_files);
    target_meta["state"] = json!("pending");
    target_meta["approved_at"] = Value::Null;
    target_meta["approved_by"] = json!("");
    target_meta["approved_fingerprint"] = Value::Null;
    target_meta["commit_error"] = Value::Null;
    target_meta["checks"] = json!({
        "server_dry_run_ok": Value::Null,
        "server_dry_run_msg": "来自单文件 HTML 审阅包导入，尚未预演。",
        "checked_at": Value::Null,
    });

    // Recompute additions/deletions from restored blobs so summary is accurate.
    let mut ta = 0usize;
    let mut td = 0usize;
    let mut meta_with_blobs = target_meta.clone();
    if let Some(fs) = meta_with_blobs.get_mut("files").and_then(|v| v.as_array_mut()) {
        for f in fs.iter_mut() {
            let binary = f.get("binary").and_then(|v| v.as_bool()).unwrap_or(false);
            let ok = f.get("old_blob").and_then(|v| v.as_str()).unwrap_or("");
            let nk = f.get("new_blob").and_then(|v| v.as_str()).unwrap_or("");
            if binary {
                f["additions"] = json!(0);
                f["deletions"] = json!(0);
                continue;
            }
            let ob = if ok.is_empty() { Vec::new() } else { store.load_blob(&local_id, ok).unwrap_or_default() };
            let nb = if nk.is_empty() { Vec::new() } else { store.load_blob(&local_id, nk).unwrap_or_default() };
            let rel = f.get("path").and_then(|v| v.as_str()).unwrap_or("file");
            let ch = f.get("change").and_then(|v| v.as_str()).unwrap_or("modified");
            let la = format!("a/{}", rel);
            let lb = if ch == "added" { format!("a/{} (nonexistent)", rel) } else { format!("a/{}", rel) };
            let lb2 = if ch == "added" { format!("b/{}", rel) } else if ch == "deleted" { format!("b/{} (deleted)", rel) } else { format!("b/{}", rel) };
            let _ = lb;
            let dt = crate::ffi::diff_strings(&ob, &nb, &la, &lb2).unwrap_or_default();
            let (hunks, st, _) = crate::review::diff::build_diff_model(&dt);
            f["additions"] = json!(st.additions);
            f["deletions"] = json!(st.deletions);
            f["hunks"] = json!([]);
            let _ = hunks;
            ta += st.additions;
            td += st.deletions;
        }
    }
    target_meta = materialize_store_meta(&meta_with_blobs);
    target_meta["total_additions"] = json!(ta);
    target_meta["total_deletions"] = json!(td);
    target_meta["updated_at"] = json!(now_secs());
    crate::review::store::recompute_flags(&mut target_meta);
    store.save_meta(&target_meta)?;
    Ok(local_id)
}

fn summary_for_agent_from_meta(meta: &Value, html_path: &Path) -> Value {
    let files = meta.get("files").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let slim: Vec<Value> = files
        .iter()
        .map(|f| {
            let binary = f.get("binary").and_then(|v| v.as_bool()).unwrap_or(false);
            if binary {
                return json!({
                    "id": f.get("id"),
                    "path": f.get("path"),
                    "url": f.get("url"),
                    "change": f.get("change"),
                    "included": f.get("included"),
                    "base_rev": f.get("base_rev"),
                    "conflicted": f.get("conflicted"),
                    "binary": true,
                    "old_size": f.get("old_size"),
                    "new_size": f.get("new_size"),
                    "new_md5": f.get("new_md5"),
                    "old_md5": f.get("old_md5"),
                    "source_url": f.get("source_url"),
                    "source_rev": f.get("source_rev"),
                    "prop_changes": f.get("prop_changes"),
                    "diff": "Binary file (metadata marker only; exact bytes fetched & MD5-verified at commit time)",
                });
            }
            let old_key = f.get("old_blob").and_then(|v| v.as_str()).unwrap_or("");
            let new_key = f.get("new_blob").and_then(|v| v.as_str()).unwrap_or("");
            let rel = f.get("path").and_then(|v| v.as_str()).unwrap_or("file");
            let ch = f.get("change").and_then(|v| v.as_str()).unwrap_or("modified");
            let ob = base64::engine::general_purpose::STANDARD.decode(f.get("old_b64").and_then(|x| x.as_str()).unwrap_or("")).unwrap_or_default();
            let nb = base64::engine::general_purpose::STANDARD.decode(f.get("new_b64").and_then(|x| x.as_str()).unwrap_or("")).unwrap_or_default();
            let la = if ch == "added" { format!("a/{} (nonexistent)", rel) } else { format!("a/{}", rel) };
            let lb = if ch == "deleted" { format!("b/{} (deleted)", rel) } else { format!("b/{}", rel) };
            let raw_diff = crate::ffi::diff_strings(&ob, &nb, &la, &lb).unwrap_or_default();
            json!({
                "id": f.get("id"),
                "path": f.get("path"),
                "url": f.get("url"),
                "change": f.get("change"),
                "included": f.get("included"),
                "base_rev": f.get("base_rev"),
                "additions": f.get("additions"),
                "deletions": f.get("deletions"),
                "conflicted": f.get("conflicted"),
                "binary": f.get("binary"),
                "has_old_bytes": !old_key.is_empty(),
                "has_new_bytes": !new_key.is_empty(),
                "prop_changes": f.get("prop_changes"),
                "diff": raw_diff,
            })
        })
        .collect();
    json!({
        "schema": BUNDLE_SCHEMA,
        "review_file": html_path.to_string_lossy(),
        "id": meta.get("id"),
        "title": meta.get("title"),
        "kind": meta.get("kind"),
        "readonly": meta.get("readonly"),
        "base_url": meta.get("base_url"),
        "dst_url": meta.get("dst_url"),
        "message": meta.get("message"),
        "message_rule": Value::Null,
        "content_sha256": compute_content_sha256(meta),
        "commit_sha256": compute_commit_sha256(meta),
        "total_additions": meta.get("total_additions"),
        "total_deletions": meta.get("total_deletions"),
        "files": slim,
    })
}

pub fn get_review_from_file_tool(engine: &Arc<SvnEngine>, args: &Value) -> Result<Value, String> {
    let file = args
        .get("review_file")
        .or_else(|| args.get("file"))
        .and_then(|v| v.as_str())
        .ok_or("缺少 review_file（HTML 审阅文件路径）")?;
    let b = load_bundle_from_file(file)?;
    if let Some(exp) = args.get("expected_content_sha256").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
        let actual = compute_content_sha256(&b.meta);
        if !exp.eq_ignore_ascii_case(&actual) {
            return Err(format!("审阅 HTML 内容指纹不匹配：期望 {}，实际为 {}", exp, actual));
        }
    }
    let with_diff = args.get("with_diff").and_then(|v| v.as_bool()).unwrap_or(true);
    let mut out = summary_for_agent_from_meta(&b.meta, &b.html_path);
    out["message_rule"] = crate::config::message_rule_json(&engine.config);
    if !with_diff {
        if let Some(files) = out.get_mut("files").and_then(|v| v.as_array_mut()) {
            for f in files.iter_mut() {
                if let Some(obj) = f.as_object_mut() {
                    obj.remove("diff");
                }
            }
        }
    }
    if let Some(rcp) = find_duplicate_receipt(&ReviewStore::new(engine.clone()), &compute_commit_sha256(&b.meta), &b.html_path) {
        out["already_committed_receipt"] = rcp;
    }
    Ok(out)
}

fn apply_overrides_to_meta(base_meta: &Value, args: &Value) -> Value {
    let mut m = base_meta.clone();
    if let Some(msg) = args.get("message").and_then(|v| v.as_str()) {
        if !msg.trim().is_empty() {
            m["message"] = json!(msg);
        }
    }
    if let Some(inc) = args.get("included_files").and_then(|v| v.as_array()) {
        let wanted: std::collections::HashSet<String> = inc.iter().filter_map(|v| v.as_str()).map(|s| s.to_string()).collect();
        if let Some(files) = m.get_mut("files").and_then(|v| v.as_array_mut()) {
            for f in files.iter_mut() {
                let fid = f.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let fpath = f.get("path").and_then(|v| v.as_str()).unwrap_or("").to_string();
                f["included"] = json!(wanted.contains(&fid) || wanted.contains(&fpath));
            }
        }
    }
    m
}

pub fn dry_run_review_from_file_tool(engine: &Arc<SvnEngine>, args: &Value) -> Result<Value, String> {
    let file = args
        .get("review_file")
        .or_else(|| args.get("file"))
        .and_then(|v| v.as_str())
        .ok_or("缺少 review_file（HTML 审阅文件路径）")?;
    let b = load_bundle_from_file(file)?;
    if let Some(exp) = args.get("expected_content_sha256").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
        let actual = compute_content_sha256(&b.meta);
        if !exp.eq_ignore_ascii_case(&actual) {
            return Err(format!("审阅 HTML 内容指纹不匹配：期望 {}，实际为 {}。审阅文件可能在审阅后被重新生成，请确认最新 diff。", exp, actual));
        }
    }
    let store = ReviewStore::new(engine.clone());
    if b.meta.get("readonly").and_then(|v| v.as_bool()).unwrap_or(false)
        || crate::review::is_readonly_kind(b.meta.get("kind").and_then(|v| v.as_str()).unwrap_or(""))
    {
        return Ok(json!({
            "ok": true, "dry_run_ok": true, "readonly": true,
            "message": "只读对比审阅 HTML（branch_compare）：不允许写入 SVN，仅作差异展示。",
        }));
    }
    let eff_meta = apply_overrides_to_meta(&b.meta, args);
    let local_id = ensure_imported_in_store(&store, &b, Some(&eff_meta))?;
    store.dry_run_review(&local_id, Some(&json!({})))
}

pub fn commit_review_from_file_tool(engine: &Arc<SvnEngine>, args: &Value) -> Result<Value, String> {
    let file = args
        .get("review_file")
        .or_else(|| args.get("file"))
        .and_then(|v| v.as_str())
        .ok_or("缺少 review_file（HTML 审阅文件路径）")?;
    let b = load_bundle_from_file(file)?;
    let store = ReviewStore::new(engine.clone());
    if let Some(exp) = args.get("expected_content_sha256").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
        let actual = compute_content_sha256(&b.meta);
        if !exp.eq_ignore_ascii_case(&actual) {
            return Err(format!("审阅 HTML 内容指纹不匹配：期望 {}，实际为 {}。审阅文件可能在审阅后被重新生成，已拒绝提交，请审阅最新 diff。", exp, actual));
        }
    }
    let mut eff_meta = apply_overrides_to_meta(&b.meta, args);
    if let Some(bov) = args.get("binary_file_overrides") {
        eff_meta["binary_file_overrides"] = bov.clone();
    }
    let commit_sha = compute_commit_sha256(&eff_meta);
    let force_recommit = args.get("force_recommit").and_then(|v| v.as_bool()).unwrap_or(false);

    if !force_recommit {
        if let Some(rcp) = find_duplicate_receipt(&store, &commit_sha, &b.html_path) {
            return Ok(json!({
                "ok": true,
                "committed": false,
                "already_committed": true,
                "duplicate_blocked": true,
                "review_id": rcp.get("review_id"),
                "revision": rcp.get("revision"),
                "commit_result": rcp.get("commit_result"),
                "receipt": rcp,
                "message": format!(
                    "防重复提交保护：这份审阅 HTML（提交哈希 {}）此前已提交为 SVN revision r{}，本次未执行任何写入。若确认远端已回滚且确需重新提交同一内容，请在对话中明确说明后再传 force_recommit=true。",
                    &commit_sha[..12],
                    rcp.get("revision").and_then(|v| v.as_i64()).unwrap_or(0)
                ),
            }));
        }
    }

    let allow_ph = args.get("allow_placeholder_message").and_then(|v| v.as_bool()).unwrap_or(false);
    if let Err(e) = crate::config::validate_commit_message(&engine.config, eff_meta.get("message").and_then(|v| v.as_str()).unwrap_or(""), allow_ph) {
        return Err(format!("提交说明校验未通过：{}", e));
    }
    let local_id = ensure_imported_in_store(&store, &b, Some(&eff_meta))?;
    let opts = json!({
        "approve_first": args.get("approve_first").and_then(|v| v.as_bool()).unwrap_or(false),
        "force_approve": args.get("force_approve").and_then(|v| v.as_bool()).unwrap_or(false),
        "allow_placeholder_message": args.get("allow_placeholder_message").and_then(|v| v.as_bool()).unwrap_or(false),
        "by": args.get("by").and_then(|v| v.as_str()).unwrap_or("agent-html-bundle"),
    });
    if let Some(edits) = crate::review::resolved_overrides_edits(&store, &local_id, args) {
        // Apply resolved_overrides BEFORE commit_review so conflict markers are cleared,
        // blobs persisted and approved_fingerprint matches the resolved content.
        store.apply_client_patch(&local_id, &json!({"file_edits": edits}))?;
    }
    let commit_attempt = store.commit_review(&local_id, "agent", &opts);
    if let Err(e) = &commit_attempt {
        if e.contains("部分子树已提交成功") {
            // Persist updated `included=false` flags for already-committed files into the HTML bundle as well,
            // so retrying with the exact same review_file only commits the remaining uncommitted subset.
            let _ = export_review_bundle_html(&store, &local_id, Some(&b.html_path));
        }
    }
    let mut res = commit_attempt?;
    let committed_ok = res.get("committed").and_then(|v| v.as_bool()).unwrap_or(false);
    if committed_ok {
        let rcp = record_receipt(&store, &commit_sha, &b.html_path, &local_id, &res);
        if let Some(obj) = res.as_object_mut() {
            obj.insert("ok".into(), json!(true));
            obj.insert("review_file".into(), json!(b.html_path.to_string_lossy()));
            obj.insert("commit_sha256".into(), json!(commit_sha));
            obj.insert("receipt".into(), rcp.clone());
            obj.insert("receipt_saved_at".into(), json!(companion_receipt_path(&b.html_path).to_string_lossy()));
            let _ = stamp_receipt_into_html(&b.html_path, &rcp);
        }
        if let Ok(m) = store.get_meta(&local_id) {
            let alt_hp = default_html_path(&store, &m);
            if alt_hp != b.html_path && alt_hp.is_file() {
                let _ = write_atomic(&companion_receipt_path(&alt_hp), serde_json::to_string_pretty(&rcp).unwrap_or_default().as_bytes());
                let _ = stamp_receipt_into_html(&alt_hp, &rcp);
            }
        }
    } else if let Some(obj) = res.as_object_mut() {
        obj.insert("ok".into(), json!(true));
        obj.insert("review_file".into(), json!(b.html_path.to_string_lossy()));
        obj.insert("commit_sha256".into(), json!(commit_sha));
    }
    Ok(res)
}

pub fn export_review_bundle_tool(engine: &Arc<SvnEngine>, args: &Value) -> Result<Value, String> {
    let store = ReviewStore::new(engine.clone());
    if let Some(file) = args.get("review_file").and_then(|v| v.as_str()) {
        // Re-export / re-stamp an existing HTML file (e.g. normalize after edits) by importing then exporting.
        let b = load_bundle_from_file(file)?;
        let readonly = b.meta.get("readonly").and_then(|v| v.as_bool()).unwrap_or(false);
        let local_id = ensure_imported_in_store(&store, &b, None)?;
        let out = args.get("out").and_then(|v| v.as_str()).map(PathBuf::from);
        let mut res = export_review_bundle_html(&store, &local_id, out.as_deref())?;
        res["readonly"] = json!(readonly);
        crate::review::attach_viz_for_exported_bundle(&mut res, args);
        return Ok(res);
    }
    let id = args
        .get("review_id")
        .or_else(|| args.get("id"))
        .and_then(|v| v.as_str())
        .ok_or("review_export 需要 review_id 或 review_file")?;
    let out = args.get("out").or_else(|| args.get("out_path")).and_then(|v| v.as_str()).map(PathBuf::from);
    let mut res = export_review_bundle_html(&store, id, out.as_deref())?;
    crate::review::attach_viz_for_exported_bundle(&mut res, args);
    Ok(res)
}


fn stamp_receipt_into_html(html_path: &Path, receipt: &Value) -> Result<(), String> {
    if !html_path.is_file() {
        return Ok(());
    }
    let html = std::fs::read_to_string(html_path).map_err(|e| e.to_string())?;
    let mut payload = match extract_json_from_html(&html) {
        Ok(v) => v,
        Err(_) => return Ok(()),
    };
    payload["receipt"] = receipt.clone();
    payload["committed_revision"] = receipt.get("revision").cloned().unwrap_or(Value::Null);
    if let Some(review) = payload.get_mut("review") {
        review["state"] = json!("committed");
        review["commit_result"] = receipt.get("commit_result").cloned().unwrap_or(Value::Null);
    }
    let mut json_text = serde_json::to_string(&payload).map_err(|e| e.to_string())?;
    json_text = json_text.replace('&', "\\u0026").replace('<', "\\u003c").replace('>', "\\u003e");
    let tag_start_re = format!("<script id=\"{}\" type=\"application/json\">", DATA_ELEMENT_ID);
    if let Some(s) = html.find(&tag_start_re) {
        let content_start = s + tag_start_re.len();
        if let Some(end_rel) = html[content_start..].find("</script>") {
            let end = content_start + end_rel;
            let updated = format!("{}{}{}", &html[..content_start], json_text, &html[end..]);
            write_atomic(html_path, updated.as_bytes())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_known_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        let long_a = vec![b'a'; 1_000_000];
        assert_eq!(
            sha256_hex(&long_a),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
    }

    #[test]
    fn digest_input_unambiguous_with_special_chars() {
        let m1 = json!({"kind": "ops", "base_url": "https://example.test/repo", "files": []});
        let m2 = json!({"base_url": "https://example.test/repo", "kind": "ops", "files": []});
        assert_eq!(compute_content_sha256(&m1), compute_content_sha256(&m2));
        let m3 = json!({"kind": "ops", "base_url": "https://example.test/re", "files": [{"id":"f1","path":"po"}]});
        let m4 = json!({"kind": "ops", "base_url": "https://example.test/repo", "files": [{"id":"f1","path":"p"}]});
        assert_ne!(content_digest_input(&m3), content_digest_input(&m4));
    }
}
