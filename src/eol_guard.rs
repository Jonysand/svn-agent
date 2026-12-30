use crate::engine::SvnEngine;
use crate::ffi::{normalize_eol_to_repo_form, CommitOp};
use std::collections::HashMap;

pub fn valid_eol_style(value: &str) -> bool {
    matches!(value, "native" | "LF" | "CR" | "CRLF")
}

fn is_not_found_err(msg: &str) -> bool {
    msg.contains("E160013") || msg.contains("E200009") || msg.to_ascii_lowercase().contains("path not found") || msg.to_ascii_lowercase().contains("file not found")
}

fn is_binary_mime(props: &serde_json::Value) -> bool {
    let mt = props.get("svn:mime-type").and_then(|v| v.as_str()).unwrap_or("").trim();
    if mt.is_empty() || mt.eq_ignore_ascii_case("text/plain") {
        return false;
    }
    if mt.to_ascii_lowercase().starts_with("text/") {
        return false;
    }
    true
}

fn resolve_eol_style_for_op(
    url: &str,
    remote_eol: Option<&str>,
    tx_eol: Option<Option<&str>>,
    remote_props: Option<&serde_json::Value>,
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
    if let Some(p) = remote_props {
        if is_binary_mime(p) {
            return Err(format!("Refusing text EOL normalization for '{}': binary svn:mime-type '{}' combined with svn:eol-style='{}' (use binary_md5 / binary_file_overrides for binary files, or remove the binary mime-type)", url, p.get("svn:mime-type").and_then(|v| v.as_str()).unwrap_or(""), val));
        }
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
    for (idx, op) in native_ops.iter().enumerate() {
        if op.kind == 3 || op.kind == 2 || op.kind == 7 || op.kind == 8 || op.kind == 9 {
            continue;
        }
        let Some(pname) = op.prop_name.as_deref() else { continue };
        if pname != "svn:eol-style" {
            continue;
        }
        let u = target_urls.get(idx).cloned().unwrap_or_else(|| op.path.clone());
        match op.kind {
            5 => {
                let val = op.prop_val.as_deref().unwrap_or("").trim().to_string();
                if !val.is_empty() && !valid_eol_style(&val) {
                    return Err(format!("Invalid svn:eol-style '{}' in propset on '{}' (expected native/LF/CR/CRLF); commit rejected", val, u));
                }
                tx_eol_overrides.insert(u, if val.is_empty() { None } else { Some(val) });
            }
            6 => {
                tx_eol_overrides.insert(u, None);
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
        check_urls.push(target_urls.get(idx).cloned().unwrap_or_else(|| op.path.clone()));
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
            let chunk_res: Vec<(String, Result<Option<serde_json::Value>, String>)> = std::thread::scope(|sc| {
                let mut handles = Vec::new();
                for u in chunk {
                    let u2 = u.clone();
                    handles.push(sc.spawn(move || {
                        let res = engine.with_session_anchored(&u2, |s| match s.proplist(&u2, -1) {
                            Ok(v) => Ok(Some(v)),
                            Err(e) if is_not_found_err(&e) => Ok(None),
                            Err(e) => Err(e),
                        });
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
        let remote_p = remote_props_map.get(u).and_then(|o| o.as_ref());
        let remote_eol = remote_p.and_then(|p| p.get("svn:eol-style")).and_then(|v| v.as_str());
        let eff_eol = resolve_eol_style_for_op(u, remote_eol, tx_ov, remote_p, *is_explicit_binary)?;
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
