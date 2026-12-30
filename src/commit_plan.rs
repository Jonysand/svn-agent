// Authorization-aware commit root planning.
// Corporate SVN authz configs often grant access to `/branches/branch_x` and `/trunk` while denying
// read access to `/branches` or `/` themselves. In SVN's commit editor, opening a session at a readable
// subtree root avoids `open_directory` on unreadable parents and keeps that branch in one atomic revision.
// When targets span multiple disjoint authorized roots, we partition them into the minimal set of
// transaction roots where every intermediate `open_directory` path is also readable.
use crate::engine::SvnEngine;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Mutex;

pub fn is_authz_error(msg: &str) -> bool {
    let m = msg.to_ascii_lowercase();
    msg.contains("E175013") || msg.contains("E170001") || msg.contains("E220004")
        || m.contains("authorization failed") || m.contains("access denied") || m.contains("forbidden")
}

pub fn trim_url(u: &str) -> String {
    u.trim().trim_end_matches('/').to_string()
}

/// Normalize a URL for path-ancestry comparisons: libsvn's `svn_uri_canonicalize` decodes
/// unreserved percent-escapes (e.g. `%7E` -> `~`) in `repos_root`, while caller URLs may keep
/// them encoded. Decoding percent escapes on BOTH sides keeps `within_repo` / `covers_all` exact.
pub fn url_for_compare(u: &str) -> String {
    let t = trim_url(u);
    let canon = crate::ffi::canonicalize_uri(&t);
    percent_encoding::percent_decode_str(&canon).decode_utf8_lossy().replace('\\', "/")
}

pub fn url_parent(u: &str) -> String {
    let t = trim_url(u);
    match t.rfind('/') {
        Some(idx) if t[..idx].ends_with(':') => t,
        Some(idx) => t[..idx].to_string(),
        None => t,
    }
}

pub fn url_ancestors_inclusive(u: &str) -> Vec<String> {
    let t = trim_url(u);
    let mut out = Vec::new();
    if t.is_empty() {
        return out;
    }
    out.push(t.clone());
    let mut cur = t;
    while let Some(idx) = cur.rfind('/') {
        if let Some(scheme_end) = cur.find("://") {
            let after = scheme_end + 3;
            if idx <= after {
                let host_end = cur[after..].find('/').map(|p| after + p).unwrap_or(cur.len());
                let host_url = cur[..host_end].to_string();
                if out.last() != Some(&host_url) {
                    out.push(host_url);
                }
                break;
            }
        } else {
            break;
        }
        cur = cur[..idx].to_string();
        if out.last() != Some(&cur) {
            out.push(cur.clone());
        }
    }
    out
}

pub fn resolve_op_url(engine: &SvnEngine, base_url: &str, root_url: &str, raw: &str) -> String {
    let _ = engine;
    let r = raw.trim();
    let root = trim_url(root_url);
    let bu = trim_url(base_url);
    if r.contains("://") {
        return trim_url(r);
    }
    if r.starts_with("^/") {
        return trim_url(&format!("{}{}", root, &r[1..]));
    }
    if r.starts_with('/') {
        return trim_url(&format!("{}{}", root, r));
    }
    let rel = r.trim_matches('/');
    if rel.is_empty() || rel == "." {
        return bu;
    }
    if bu.is_empty() {
        return trim_url(&format!("{}/{}", root, rel));
    }
    trim_url(&format!("{}/{}", bu, rel))
}

pub fn common_ancestor_of_dirs(dir_urls: &[String]) -> String {
    if dir_urls.is_empty() {
        return String::new();
    }
    let first = trim_url(&dir_urls[0]);
    if dir_urls.len() == 1 {
        return first;
    }
    let mut max_prefix_len = first.len();
    for u in &dir_urls[1..] {
        let t = trim_url(u);
        let b1 = first.as_bytes();
        let b2 = t.as_bytes();
        let mut i = 0;
        while i < b1.len() && i < b2.len() && b1[i] == b2[i] {
            i += 1;
        }
        max_prefix_len = max_prefix_len.min(i);
    }
    let common = &first[..max_prefix_len];
    let is_full_input = dir_urls.iter().any(|u| trim_url(u) == common);
    if common.ends_with('/') || is_full_input {
        return trim_url(common);
    }
    match common.rfind('/') {
        Some(idx) if idx > 0 && &common[idx.saturating_sub(2)..=idx] == "://" => common.to_string(),
        Some(idx) => trim_url(&common[..idx]),
        None => trim_url(common),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirAccess {
    ReadableDir,
    NotFound,
    ForbiddenOrNonDir,
}

pub struct AuthzProbe<'a> {
    engine: &'a SvnEngine,
    pub repo_root: String,
    cache: Mutex<HashMap<String, Result<DirAccess, String>>>,
}

impl<'a> AuthzProbe<'a> {
    pub fn new(engine: &'a SvnEngine, sample_urls: &[String]) -> Self {
        let sample = sample_urls.first().map(|s| s.as_str()).unwrap_or("");
        let rr_raw = if !sample.is_empty() {
            engine.resolve_repos_root_for(sample)
        } else {
            trim_url(&engine.repo_root)
        };
        let rr = url_for_compare(&rr_raw);
        Self { engine, repo_root: trim_url(&rr), cache: Mutex::new(HashMap::new()) }
    }

    pub fn within_repo(&self, url: &str) -> bool {
        let u = url_for_compare(url);
        if u.is_empty() || self.repo_root.is_empty() { return false; }
        u == self.repo_root || u.starts_with(&(self.repo_root.clone() + "/"))
    }

    pub fn dir_access(&self, url: &str) -> Result<DirAccess, String> {
        let u = trim_url(url);
        let cmp_key = url_for_compare(&u);
        if !self.within_repo(&u) {
            return Ok(DirAccess::ForbiddenOrNonDir);
        }
        if let Some(v) = self.cache.lock().unwrap().get(&cmp_key).cloned() {
            return v;
        }
        let res = self.engine.with_session_anchored(&u, |s| s.stat("", -1));
        let normalized = match res {
            Ok(v) => {
                let exists = v.get("exists").and_then(|x| x.as_bool()).unwrap_or(false);
                let kind = v.get("kind").and_then(|x| x.as_i64()).unwrap_or(0);
                if exists && kind == 2 { Ok(DirAccess::ReadableDir) }
                else if exists { Ok(DirAccess::ForbiddenOrNonDir) }
                else { Ok(DirAccess::NotFound) }
            }
            Err(e) if is_authz_error(&e) => Ok(DirAccess::ForbiddenOrNonDir),
            Err(e) if e.contains("E160013") || e.contains("E200009") || e.to_ascii_lowercase().contains("not found") => Ok(DirAccess::NotFound),
            Err(e) => Err(e),
        };
        self.cache.lock().unwrap().insert(cmp_key, normalized.clone());
        normalized
    }

    pub fn is_readable_dir(&self, url: &str) -> Result<bool, String> {
        Ok(self.dir_access(url)? == DirAccess::ReadableDir)
    }
}

#[derive(Clone, Debug)]
pub struct PlannedGroup {
    pub root_url: String,
    pub indices: Vec<usize>,
}

fn covers_all(base: &str, urls: &[String]) -> bool {
    let b = url_for_compare(base);
    urls.iter().all(|u| {
        let t = url_for_compare(u);
        t == b || t.starts_with(&(b.clone() + "/"))
    })
}

fn repo_ancestors_up_to_root(u: &str, repo_root: &str) -> Vec<String> {
    let rr = url_for_compare(repo_root);
    url_ancestors_inclusive(u)
        .into_iter()
        .filter(|anc| {
            let a = url_for_compare(anc);
            (a == rr || a.starts_with(&(rr.clone() + "/"))) && (a == rr || a.len() > rr.len())
        })
        .collect()
}

fn check_intermediate_chain_readable(probe: &AuthzProbe, root: &str, target_urls: &[String]) -> Result<bool, String> {
    let r = url_for_compare(root);
    let mut dirs_to_check: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for u in target_urls {
        let parent_dir = url_parent(u);
        for anc in repo_ancestors_up_to_root(&parent_dir, &probe.repo_root) {
            let ac = url_for_compare(&anc);
            if ac == r || ac.len() <= r.len() {
                break;
            }
            if seen.insert(ac) {
                dirs_to_check.push(anc);
            }
        }
    }
    if dirs_to_check.is_empty() {
        return Ok(true);
    }
    let mut list: Vec<String> = dirs_to_check;
    list.sort_by_key(|a| url_for_compare(a));
    for chunk in list.chunks(12) {
        let mut results = Vec::new();
        std::thread::scope(|sc| {
            let mut handles = Vec::new();
            for d in chunk {
                handles.push(sc.spawn(|| probe.dir_access(d)));
            }
            for h in handles {
                results.push(h.join().unwrap_or(Ok(DirAccess::ForbiddenOrNonDir)));
            }
        });
        for r in results {
            match r {
                // Existing readable dir -> ok. Non-existent dir -> will be created in this txn (add_directory
                // does not require reading the non-existent dir itself), also ok provided root is readable.
                Ok(DirAccess::ReadableDir) | Ok(DirAccess::NotFound) => {}
                Ok(DirAccess::ForbiddenOrNonDir) => return Ok(false),
                Err(e) => return Err(e),
            }
        }
    }
    Ok(true)
}

pub fn find_authorized_root_for_set(probe: &AuthzProbe, preferred_base: &str, target_urls: &[String]) -> Result<Option<String>, String> {
    if target_urls.is_empty() {
        return Ok(None);
    }
    let pbu = trim_url(preferred_base);
    let mut candidates: Vec<String> = Vec::new();
    let parent_dirs: Vec<String> = target_urls.iter().map(|u| url_parent(u)).collect();
    let lca = common_ancestor_of_dirs(&parent_dirs);

    if !lca.is_empty() && !candidates.contains(&lca) {
        candidates.push(lca.clone());
    }
    if !pbu.is_empty() && covers_all(&pbu, target_urls) && !candidates.contains(&pbu) {
        candidates.push(pbu.clone());
    }
    for anc in repo_ancestors_up_to_root(&lca, &probe.repo_root) {
        if !candidates.contains(&anc) {
            candidates.push(anc);
        }
    }

    for cand in candidates {
        if !covers_all(&cand, target_urls) {
            continue;
        }
        if probe.is_readable_dir(&cand)? && check_intermediate_chain_readable(probe, &cand, target_urls)? {
            return Ok(Some(cand));
        }
    }
    Ok(None)
}

fn resolve_single_target_anchor(probe: &AuthzProbe, target_url: &str) -> Result<String, String> {
    let t = trim_url(target_url);
    let mut cur = url_parent(&t);
    while !cur.is_empty() {
        if !probe.within_repo(&cur) { break; }
        match probe.is_readable_dir(&cur) {
            Ok(true) => return Ok(cur),
            Ok(false) => {}
            Err(e) => return Err(e),
        }
        if cur == probe.repo_root { break; }
        let next = url_parent(&cur);
        if next == cur {
            break;
        }
        cur = next;
    }
    Err(format!("目标路径所在各级祖先目录均无可读权限，无法定位授权事务根: {}", t))
}

pub fn plan_groups(engine: &SvnEngine, requested_base_url: &str, target_urls: &[String]) -> Result<Vec<PlannedGroup>, String> {
    if target_urls.is_empty() {
        return Ok(Vec::new());
    }
    let probe = AuthzProbe::new(engine, target_urls);
    let bu = trim_url(requested_base_url);
    if let Some(root) = find_authorized_root_for_set(&probe, &bu, target_urls)? {
        return Ok(vec![PlannedGroup { root_url: root, indices: (0..target_urls.len()).collect() }]);
    }

    let mut by_anchor: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (i, u) in target_urls.iter().enumerate() {
        let anchor = resolve_single_target_anchor(&probe, u)?;
        by_anchor.entry(anchor).or_default().push(i);
    }

    let mut merged: Vec<(String, Vec<usize>)> = by_anchor.into_iter().collect();
    loop {
        let mut changed = false;
        'outer: for i in 0..merged.len() {
            for j in (i + 1)..merged.len() {
                let mut union_urls: Vec<String> = Vec::new();
                for &idx in &merged[i].1 {
                    union_urls.push(target_urls[idx].clone());
                }
                for &idx in &merged[j].1 {
                    union_urls.push(target_urls[idx].clone());
                }
                if let Some(common_root) = find_authorized_root_for_set(&probe, &bu, &union_urls)? {
                    merged[i].0 = common_root;
                    let j_indices = merged[j].1.clone();
                    merged[i].1.extend(j_indices);
                    merged[i].1.sort_unstable();
                    merged.remove(j);
                    changed = true;
                    break 'outer;
                }
            }
        }
        if !changed {
            break;
        }
    }

    let mut out = Vec::new();
    for (anchor, mut indices) in merged {
        indices.sort_unstable();
        let urls: Vec<String> = indices.iter().map(|&i| target_urls[i].clone()).collect();
        let root = find_authorized_root_for_set(&probe, &bu, &urls)?.unwrap_or(anchor);
        out.push(PlannedGroup { root_url: root, indices });
    }
    out.sort_by(|a, b| a.root_url.cmp(&b.root_url));
    Ok(out)
}

pub fn format_group_failure_message(succeeded: &[Value], remaining_groups: &[PlannedGroup], failed_group: &PlannedGroup, err: &str, dry_run: bool) -> String {
    let verb = if dry_run { "预检" } else { "提交" };
    let mut s = format!("跨权限子树分组{}未全部通过：\n", verb);
    if dry_run {
        s.push_str("（预检模式：所有事务均已 abort 回滚，远端未写入任何内容）\n");
    }
    if !succeeded.is_empty() {
        let revs: Vec<String> = succeeded.iter().map(|r| {
            let url = r.get("commit_base_url").and_then(|v| v.as_str()).unwrap_or("");
            let rev = r.get("revision").and_then(|v| v.as_i64()).unwrap_or(-1);
            format!("{} (r{})", url, rev)
        }).collect();
        if dry_run {
            s.push_str(&format!("已通过预检的子组（{} 个）：{}\n", succeeded.len(), revs.join("，")));
        } else {
            s.push_str(&format!("注意：以下子组已成功提交到远端（切勿重复提交这些文件！）：{}\n", revs.join("，")));
        }
    }
    s.push_str(&format!("未通过的子组事务根：{}\n原因：{}", failed_group.root_url, err));
    let pending_roots: Vec<&str> = remaining_groups.iter().map(|g| g.root_url.as_str()).collect();
    if !pending_roots.is_empty() {
        s.push_str(&format!("\n未执行的剩余子组（{}）：{}", if dry_run { "远端无变化" } else { "远端保持原样，可重试" }, pending_roots.join("，")));
    }
    s
}

pub fn partial_commit_json_marker(succeeded: &[Value], failed_group: &PlannedGroup, remaining_groups: &[PlannedGroup], failed_pos: usize, group_committed_urls: &HashMap<usize, Vec<String>>, target_urls_by_index: &HashMap<usize, String>) -> String {
    let mut committed_files: Vec<String> = Vec::new();
    let mut committed_revisions: Vec<i64> = Vec::new();
    let mut group_infos: Vec<Value> = Vec::new();
    for (pos, g) in succeeded.iter().enumerate() {
        let r = g.get("revision").and_then(|v| v.as_i64()).unwrap_or(-1);
        committed_revisions.push(r);
        let files: Vec<String> = group_committed_urls.get(&pos).cloned().unwrap_or_default();
        for u in &files {
            committed_files.push(u.clone());
        }
        group_infos.push(json!({"base_url": g.get("commit_base_url"), "revision": r, "files": files}));
    }
    let mut remaining_files: Vec<String> = Vec::new();
    for (ri, g) in remaining_groups.iter().enumerate() {
        if ri < failed_pos { continue; }
        let indices = if ri == failed_pos { &failed_group.indices } else { &g.indices };
        for &idx in indices {
            if let Some(u) = target_urls_by_index.get(&idx) { remaining_files.push(u.clone()); }
        }
    }
    json!({
        "partial_commit": !succeeded.is_empty(),
        "committed_revisions": committed_revisions,
        "succeeded_groups": group_infos,
        "committed_file_urls": committed_files,
        "remaining_file_urls": remaining_files,
    }).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_ancestor_boundary_alignment() {
        let a = "https://example.com/svn/branches/b1/a.txt".to_string();
        let b = "https://example.com/svn/branches/b1/sub/deep/c.txt".to_string();
        assert_eq!(common_ancestor_of_dirs(&[url_parent(&a), url_parent(&b)]), "https://example.com/svn/branches/b1");
        assert_eq!(common_ancestor_of_dirs(&["https://example.com/svn/branches/b1/sub".into(), "https://example.com/svn/branches/b1".into()]), "https://example.com/svn/branches/b1");
        assert_eq!(common_ancestor_of_dirs(&["https://example.com/svn/MainLine/x".into(), "https://example.com/svn/MainLine2/y".into()]), "https://example.com/svn");
        assert_eq!(common_ancestor_of_dirs(&["https://example.com/svn/MainLine/x".into(), "https://example.com/svn/branches/b1/y".into()]), "https://example.com/svn");
    }

    #[test]
    fn url_parent_and_ancestors_never_mangle_scheme() {
        let u = "https://example.com/svn/branches/b1/src/main.py";
        assert_eq!(url_parent(u), "https://example.com/svn/branches/b1/src");
        let anc = url_ancestors_inclusive(u);
        assert!(anc.contains(&"https://example.com/svn/branches".to_string()));
        assert!(!anc.iter().any(|a| a == "https:" || a == "https:/"));
    }
}
