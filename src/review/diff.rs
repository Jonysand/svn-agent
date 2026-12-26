use serde_json::{json, Value};
use std::collections::HashMap;

pub fn is_probably_binary(bytes: &[u8]) -> bool {
    let probe = &bytes[..bytes.len().min(8192)];
    if probe.contains(&0) {
        return true;
    }
    if probe.is_empty() {
        return false;
    }
    let ctrl = probe.iter().filter(|&&b| b < 9 || (b > 13 && b < 32)).count();
    (ctrl as f64) / (probe.len() as f64) > 0.10
}

pub fn bytes_to_text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

pub fn has_conflict_markers(text: &str) -> bool {
    for line in text.lines() {
        let l = line.trim_end_matches('\r');
        if l.starts_with("<<<<<<< ") || l.starts_with(">>>>>>> ") || l == "=======" || l.starts_with("||||||| ") {
            return true;
        }
    }
    false
}

pub fn count_conflict_marker_lines(text: &str) -> usize {
    text.lines()
        .map(|l| l.trim_end_matches('\r'))
        .filter(|l| l.starts_with("<<<<<<< ") || l.starts_with(">>>>>>> ") || *l == "=======" || l.starts_with("||||||| "))
        .count()
}

#[derive(Clone, Debug)]
pub struct DiffStats {
    pub additions: usize,
    pub deletions: usize,
}

pub fn parse_hunk_header(line: &str) -> Option<(usize, usize, usize, usize)> {
    if !line.starts_with("@@") {
        return None;
    }
    let end = line[2..].find("@@")? + 2;
    let body = line[2..end].trim();
    let mut parts = body.split_whitespace();
    let p1 = parts.next()?;
    let p2 = parts.next()?;
    if !p1.starts_with('-') || !p2.starts_with('+') {
        return None;
    }
    let parse_range = |s: &str| -> Option<(usize, usize)> {
        let s = &s[1..];
        if let Some((a, b)) = s.split_once(',') {
            Some((a.parse().ok()?, b.parse().ok()?))
        } else {
            Some((s.parse().ok()?, 1))
        }
    };
    let (os, oc) = parse_range(p1)?;
    let (ns, nc) = parse_range(p2)?;
    Some((os, oc, ns, nc))
}

pub fn build_diff_model(diff_text: &str) -> (Vec<Value>, DiffStats, usize) {
    let mut hunks: Vec<Value> = Vec::new();
    let mut cur_lines: Vec<Value> = Vec::new();
    let mut cur_header = String::new();
    let mut cur_meta = (0usize, 0usize, 0usize, 0usize);
    let mut additions = 0usize;
    let mut deletions = 0usize;
    let mut context_lines_count = 0usize;
    let mut in_hunk = false;
    let mut old_no: usize = 0;
    let mut new_no: usize = 0;

    let flush_hunk = |hunks: &mut Vec<Value>, cur_lines: &mut Vec<Value>, header: &mut String, meta: (usize, usize, usize, usize)| {
        if !header.is_empty() {
            add_intraline_spans(cur_lines);
            hunks.push(json!({
                "header": std::mem::take(header),
                "old_start": meta.0,
                "old_count": meta.1,
                "new_start": meta.2,
                "new_count": meta.3,
                "lines": std::mem::take(cur_lines),
            }));
        }
    };

    for raw_line in diff_text.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.starts_with("@@") {
            if let Some(meta) = parse_hunk_header(line) {
                flush_hunk(&mut hunks, &mut cur_lines, &mut cur_header, cur_meta);
                cur_meta = meta;
                cur_header = line.to_string();
                old_no = meta.0;
                new_no = meta.2;
                in_hunk = true;
            }
            continue;
        }
        if !in_hunk {
            continue;
        }
        if line.starts_with("Index:") || line.starts_with("--- ") || line.starts_with("+++ ") || line.starts_with("diff ") || line.starts_with("Property changes") || line.starts_with("Modified:") {
            flush_hunk(&mut hunks, &mut cur_lines, &mut cur_header, cur_meta);
            in_hunk = false;
            continue;
        }
        if line == "\\ No newline at end of file" {
            if let Some(last) = cur_lines.last_mut() {
                if let Some(obj) = last.as_object_mut() {
                    obj.insert("no_eol".into(), json!(true));
                }
            }
            continue;
        }
        let (kind, body) = if let Some(rest) = line.strip_prefix('+') {
            additions += 1;
            ("add", rest)
        } else if let Some(rest) = line.strip_prefix('-') {
            deletions += 1;
            ("del", rest)
        } else if let Some(rest) = line.strip_prefix(' ') {
            context_lines_count += 1;
            ("ctx", rest)
        } else if line.is_empty() {
            context_lines_count += 1;
            ("ctx", "")
        } else {
            ("ctx", line)
        };

        let (o_val, n_val) = match kind {
            "add" => {
                let n = new_no;
                new_no += 1;
                (Value::Null, json!(n))
            }
            "del" => {
                let o = old_no;
                old_no += 1;
                (json!(o), Value::Null)
            }
            _ => {
                let o = old_no;
                let n = new_no;
                old_no += 1;
                new_no += 1;
                (json!(o), json!(n))
            }
        };
        cur_lines.push(json!({
            "t": kind,
            "old": o_val,
            "new": n_val,
            "s": body,
        }));
        // Strictly stop consuming this hunk once declared old_count/new_count lines are read
        let consumed_old = old_no - cur_meta.0;
        let consumed_new = new_no - cur_meta.2;
        if consumed_old >= cur_meta.1 && consumed_new >= cur_meta.3 {
            flush_hunk(&mut hunks, &mut cur_lines, &mut cur_header, cur_meta);
            in_hunk = false;
        }
    }
    flush_hunk(&mut hunks, &mut cur_lines, &mut cur_header, cur_meta);
    (hunks, DiffStats { additions, deletions }, context_lines_count)
}

fn char_len(s: &str) -> usize {
    s.chars().count()
}

fn prefix_suffix_diff_chars(a: &str, b: &str) -> (usize, usize, usize, usize) {
    let ca: Vec<char> = a.chars().collect();
    let cb: Vec<char> = b.chars().collect();
    let mut pre = 0usize;
    let max_pre = ca.len().min(cb.len());
    while pre < max_pre && ca[pre] == cb[pre] {
        pre += 1;
    }
    let mut suf = 0usize;
    while suf < (ca.len() - pre).min(cb.len() - pre) && ca[ca.len() - 1 - suf] == cb[cb.len() - 1 - suf] {
        suf += 1;
    }
    let a_end = ca.len().saturating_sub(suf);
    let b_end = cb.len().saturating_sub(suf);
    (pre, a_end, pre, b_end)
}

fn add_intraline_spans(lines: &mut [Value]) {
    let mut i = 0usize;
    while i < lines.len() {
        if lines[i].get("t").and_then(|v| v.as_str()) != Some("del") {
            i += 1;
            continue;
        }
        let del_start = i;
        while i < lines.len() && lines[i].get("t").and_then(|v| v.as_str()) == Some("del") {
            i += 1;
        }
        let del_end = i;
        let add_start = i;
        while i < lines.len() && lines[i].get("t").and_then(|v| v.as_str()) == Some("add") {
            i += 1;
        }
        let add_end = i;

        let dels: Vec<String> = lines[del_start..del_end]
            .iter()
            .filter_map(|l| l.get("s").and_then(|v| v.as_str()).map(|s| s.to_string()))
            .collect();
        let adds: Vec<String> = lines[add_start..add_end]
            .iter()
            .filter_map(|l| l.get("s").and_then(|v| v.as_str()).map(|s| s.to_string()))
            .collect();

        if dels.is_empty() || adds.is_empty() {
            continue;
        }

        if dels.len() == 1 && adds.len() == 1 {
            let (ds, de, as_, ae) = prefix_suffix_diff_chars(&dels[0], &adds[0]);
            if ds < de {
                lines[del_start]["spans"] = json!([[ds, de]]);
            }
            if as_ < ae {
                lines[add_start]["spans"] = json!([[as_, ae]]);
            }
        } else if dels.len() <= 4 && adds.len() <= 4 {
            let mut used_add = vec![false; adds.len()];
            for (di, d) in dels.iter().enumerate() {
                let mut best: Option<(usize, usize)> = None;
                for (ai, a) in adds.iter().enumerate() {
                    if used_add[ai] {
                        continue;
                    }
                    let (ds, de, as_, ae) = prefix_suffix_diff_chars(d, a);
                    let common = ds + (char_len(d) - de);
                    let score = common * 2 + (as_ + (char_len(a) - ae)).min(common);
                    if let Some((_, bscore)) = best {
                        if score > bscore {
                            best = Some((ai, score));
                        }
                    } else {
                        best = Some((ai, score));
                    }
                }
                if let Some((ai, _)) = best {
                    let (ds, de, as_, ae) = prefix_suffix_diff_chars(d, &adds[ai]);
                    let max_len = char_len(d).max(char_len(&adds[ai])).max(1);
                    if (ds + (char_len(d) - de)) * 8 >= max_len {
                        used_add[ai] = true;
                        if ds < de {
                            lines[del_start + di]["spans"] = json!([[ds, de]]);
                        }
                        if as_ < ae {
                            lines[add_start + ai]["spans"] = json!([[as_, ae]]);
                        }
                    }
                }
            }
        }
    }
}

pub fn props_diff_from_maps(old_props: &HashMap<String, String>, new_props: &HashMap<String, String>) -> (Vec<Value>, String) {
    let mut keys: Vec<String> = old_props.keys().chain(new_props.keys()).cloned().collect();
    keys.sort();
    keys.dedup();
    let mut items = Vec::new();
    let mut text = String::new();
    for k in keys {
        let o = old_props.get(&k).cloned();
        let n = new_props.get(&k).cloned();
        if o == n {
            continue;
        }
        let action = match (&o, &n) {
            (None, Some(_)) => "added",
            (Some(_), None) => "deleted",
            _ => "modified",
        };
        items.push(json!({
            "name": k,
            "action": action,
            "old": o.clone().unwrap_or_default(),
            "new": n.clone().unwrap_or_default(),
        }));
        text.push_str(&format!("{}: {}\n", action, k));
        if let Some(ov) = &o {
            for l in ov.lines() {
                text.push_str(&format!("-    {}\n", l));
            }
        }
        if let Some(nv) = &n {
            for l in nv.lines() {
                text.push_str(&format!("+    {}\n", l));
            }
        }
    }
    (items, text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_unified_diff_and_spans() {
        let d = "--- a/old\n+++ b/new\n@@ -1,3 +1,4 @@\n ctx\n-old value here\n+new value there\n+added line\n last\n";
        let (hunks, st, _) = build_diff_model(d);
        assert_eq!(st.additions, 2);
        assert_eq!(st.deletions, 1);
        assert_eq!(hunks.len(), 1);
        let lines = hunks[0]["lines"].as_array().unwrap();
        assert_eq!(lines[1]["old"], 2);
        assert_eq!(lines[2]["new"], 2);
        assert!(lines[1]["spans"].is_array());
        assert!(lines[2]["spans"].is_array());
    }

    #[test]
    fn intraline_spans_with_multiple_adds() {
        let d = "--- a/x\n+++ b/x\n@@ -1,2 +1,3 @@\n-    return len(index) > 0\n+    return bool(index) and version\n+\n ctx\n";
        let (hunks, _, _) = build_diff_model(d);
        let lines = hunks[0]["lines"].as_array().unwrap();
        assert_eq!(lines.len(), 4, "hunk must stop at declared old/new counts");
        assert_eq!(lines[0]["spans"], json!([[11, 25]]));
        assert!(lines[1]["spans"].is_array());
    }

    #[test]
    fn conflict_markers_detection() {
        assert!(has_conflict_markers("a\n<<<<<<< TARGET\nx\n=======\ny\n>>>>>>> SOURCE\n"));
        assert!(!has_conflict_markers("a = '======='\n# <<<< hi\n"));
    }
}
