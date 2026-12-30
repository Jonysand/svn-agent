use crate::engine::SvnEngine;
use crate::ffi::{normalize_eol_to_repo_form, CommitOp};
use std::collections::HashMap;

pub fn valid_eol_style(value: &str) -> bool {
    matches!(value, "native" | "LF" | "CR" | "CRLF")
}

fn is_not_found_err(msg: &str) -> bool {
    msg.contains("E160013") || msg.contains("E200009") || msg.contains("E175007") || msg.to_ascii_lowercase().contains("path not found") || msg.to_ascii_lowercase().contains("file not found")
}

fn resolve_eol_style_for_op(
    url: &str,
    remote_eol: Option<&str>,
    tx_eol: Option<Option<&str>>,
    remote_props: Option<&serde_json::Value>,
    tx_mime: Option<Option<&str>>,
    is_explicit_binary: bool,
) -> Result<Option<String>, String> {
    let effective = match tx_eol {
        Some(Some(v)) if !v.trim().is_empty() => Some(v.trim().to_string()),
        Some(_) => None,
        None => remote_eol.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
    };
    let Some(val) = effective else { return Ok(None) };
    if !valid_eol_style(&val) {
        return Err(format!("Invalid svn:eol-style value '{}' on '{}' (expected native/LF/CR/CRLF); commit rejected", val, url));
    }
    if is_explicit_binary {
        return Ok(None);
    }
    let effective_mime = match tx_mime {
        Some(m) => m.map(|s| s.to_string()),
        None => remote_props
            .and_then(|p| p.get("svn:mime-type"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
    };
    let mt = effective_mime.as_deref().unwrap_or("").trim();
    let is_bin = !mt.is_empty()
        && !mt.eq_ignore_ascii_case("text/plain")
        && !mt.to_ascii_lowercase().starts_with("text/");
    if is_bin {
        return Err(format!("Refusing text EOL normalization for '{}': binary svn:mime-type '{}' combined with svn:eol-style='{}' (use binary_md5 / binary_file_overrides for binary files, or remove the binary mime-type)", url, mt, val));
    }
    Ok(Some(val))
}

fn normalize_one(url: &str, data: &[u8], eol_style: &str) -> Result<Vec<u8>, String> {
    let repair = eol_style != "native";
    normalize_eol_to_repo_form(data, eol_style, repair).map_err(|e| {
        format!("Inconsistent line endings for {} with svn:eol-style='{}': {} (unify CRLF or LF before committing to svn:eol-style=native files)", url, eol_style, e)
    })
}

pub fn apply_eol_guard(engine: &SvnEngine, native_ops: &[CommitOp], target_urls: &[String]) -> Result<(Vec<CommitOp>, usize), String> {
    let mut tx_eol_overrides: HashMap<String, Option<String>> = HashMap::new();
    let mut tx_mime_overrides: HashMap<String, Option<String>> = HashMap::new();
    for (idx, op) in native_ops.iter().enumerate() {
        if op.kind == 3 || op.kind == 2 || op.kind == 7 || op.kind == 8 || op.kind == 9 {
            continue;
        }
        let Some(pname) = op.prop_name.as_deref() else { continue };
        if pname != "svn:eol-style" && pname != "svn:mime-type" {
            continue;
        }
        let u = target_urls.get(idx).cloned().unwrap_or_else(|| op.path.clone());
        let u_key = crate::commit_plan::trim_url(&u);
        match (pname, op.kind) {
            ("svn:eol-style", 5) => {
                let val = op.prop_val.as_deref().unwrap_or("").trim().to_string();
                if !val.is_empty() && !valid_eol_style(&val) {
                    return Err(format!("Invalid svn:eol-style '{}' in propset on '{}' (expected native/LF/CR/CRLF); commit rejected", val, u_key));
                }
                tx_eol_overrides.insert(u_key, if val.is_empty() { None } else { Some(val) });
            }
            ("svn:eol-style", 6) => {
                tx_eol_overrides.insert(u_key, None);
            }
            ("svn:mime-type", 5) => {
                let val = op.prop_val.as_deref().unwrap_or("").trim().to_string();
                tx_mime_overrides.insert(u_key, if val.is_empty() { None } else { Some(val) });
            }
            ("svn:mime-type", 6) => {
                tx_mime_overrides.insert(u_key, None);
            }
            _ => {}
        }
    }

    let mut indices_to_check: Vec<(usize, bool)> = Vec::new();
    let mut check_urls: Vec<String> = Vec::new();
    for (idx, op) in native_ops.iter().enumerate() {
        let has_payload = match op.kind {
            1 => op.data.is_some(),
            4 => op.data.is_some(),
            _ => false,
        };
        if !has_payload {
            continue;
        }
        indices_to_check.push((idx, op.skip_eol_normalize));
        check_urls.push(crate::commit_plan::trim_url(&target_urls.get(idx).cloned().unwrap_or_else(|| op.path.clone())));
    }

    if indices_to_check.is_empty() {
        return Ok((native_ops.to_vec(), 0));
    }

    let mut remote_props_map: HashMap<String, Option<serde_json::Value>> = HashMap::new();
    let mut to_fetch: Vec<String> = Vec::new();
    for u in &check_urls {
        if !tx_eol_overrides.contains_key(u) && !remote_props_map.contains_key(u) && !to_fetch.contains(u) {
            to_fetch.push(u.clone());
        }
    }

    if !to_fetch.is_empty() {
        let mut results: Vec<(String, Result<Option<serde_json::Value>, String>)> = Vec::with_capacity(to_fetch.len());
        for chunk in to_fetch.chunks(8) {
            let anchor_root = engine.resolve_repos_root_for(&chunk[0]);
            let anchor_root = anchor_root.trim_end_matches('/').to_string();
            let chunk_res: Vec<(String, Result<Option<serde_json::Value>, String>)> = std::thread::scope(|sc| {
                let mut handles = Vec::new();
                for (w_idx, u) in chunk.iter().enumerate() {
                    let u2 = u.clone();
                    let open_base = anchor_root.clone();
                    handles.push(sc.spawn(move || {
                        let fetch_via = |s: &crate::ffi::RawSession, path: &str| match s.proplist(path, -1) {
                            Ok(v) => Ok(Some(v)),
                            Err(e) if is_not_found_err(&e) => Ok(None),
                            Err(e) => Err(e),
                        };
                        let res = if !open_base.is_empty() && (u2 == open_base || u2.starts_with(&(open_base.clone() + "/"))) {
                            let pool_key = format!("{}|eol_props_w{}", open_base, w_idx);
                            let try_pooled = engine.with_exclusive_thread_session(&pool_key, &open_base, |s| fetch_via(s, &u2));
                            match try_pooled {
                                Ok(r) => Ok(r),
                                Err(ref e) if crate::commit_plan::is_authz_error(e) || is_not_found_err(e) => {
                                    match engine.with_session_anchored(&u2, |s| fetch_via(s, "")) {
                                        Ok(r) => Ok(r),
                                        Err(e2) if is_not_found_err(&e2) => Ok(None),
                                        Err(e2) if crate::commit_plan::is_authz_error(&e2) && is_not_found_err(&e) => Ok(None),
                                        Err(e2) => Err(e2),
                                    }
                                }
                                Err(e) => Err(e),
                            }
                        } else {
                            match engine.with_session_anchored(&u2, |s| fetch_via(s, "")) {
                                Ok(r) => Ok(r),
                                Err(e) if is_not_found_err(&e) => Ok(None),
                                Err(e) => Err(e),
                            }
                        };
                        (u2, res)
                    }));
                }
                handles.into_iter().map(|h| h.join().unwrap_or_else(|_| (String::new(), Err("EOL guard proplist worker panicked".into())))).collect()
            });
            results.extend(chunk_res);
        }
        for (u, r) in results {
            if u.is_empty() {
                return Err("EOL guard proplist worker panicked".into());
            }
            match r {
                Ok(p) => {
                    remote_props_map.insert(u, p);
                }
                Err(e) => {
                    return Err(format!("EOL preflight failed: cannot read remote properties of {} to verify svn:eol-style (commit aborted to prevent bypassing EOL normalization): {}", u, e));
                }
            }
        }
    }

    let mut out = native_ops.to_vec();
    let mut normalized_count = 0usize;
    for ((idx, is_explicit_binary), u) in indices_to_check.iter().zip(check_urls.iter()) {
        let op = &out[*idx];
        let Some(data) = op.data.as_deref() else { continue };
        let tx_ov = tx_eol_overrides.get(u).map(|o| o.as_deref());
        let tx_mime = tx_mime_overrides.get(u).map(|o| o.as_deref());
        let remote_p = remote_props_map.get(u).and_then(|o| o.as_ref());
        let remote_eol = remote_p.and_then(|p| p.get("svn:eol-style")).and_then(|v| v.as_str());
        let eff_eol = resolve_eol_style_for_op(u, remote_eol, tx_ov, remote_p, tx_mime, *is_explicit_binary)?;
        if let Some(eol_val) = eff_eol {
            let new_bytes = normalize_one(u, data, &eol_val)?;
            if new_bytes != data {
                out[*idx].data = Some(new_bytes);
                normalized_count += 1;
            }
        }
    }

    Ok((out, normalized_count))
}
