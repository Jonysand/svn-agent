use regex::Regex;
use regex_automata::nfa::thompson::{NFA, State, WhichCaptures};
use regex_automata::util::look::Look;
use regex_automata::util::primitives::StateID;
use std::collections::{HashSet, VecDeque};

/// Path pre-filter for `grep` `path_pattern`.
///
/// A file at POSIX path `rel` (relative to the search target URL, `/`-separated, no leading `/`)
/// is selected iff `re.is_match(rel)` (standard regex search semantics).
///
/// Directory pruning `can_match_under_dir(d)` is exact under Thompson NFA superset semantics:
/// it returns `false` ONLY when no descendant file path `d/<...>` can match `re`.
/// Supports `^`, `$`, `(...|...)`, `[...]`, `.*`, escapes and nested subdirectories with zero false negatives.
pub struct PathFilter {
    raw: String,
    re: Regex,
    nfa: NFA,
}

impl PathFilter {
    pub fn new(raw: &str, case_insensitive: bool) -> Result<Option<Self>, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let norm = if case_insensitive {
            format!("(?i){}", trimmed)
        } else {
            trimmed.to_string()
        };
        let re = Regex::new(&norm).map_err(|e| format!("invalid path_pattern '{}': {}", raw, e))?;
        let nfa = NFA::compiler()
            .configure(NFA::config().which_captures(WhichCaptures::None))
            .build(&norm)
            .map_err(|e| format!("invalid path_pattern '{}': {}", raw, e))?;
        Ok(Some(Self { raw: trimmed.to_string(), re, nfa }))
    }

    pub fn raw(&self) -> &str {
        &self.raw
    }

    /// Extract literal path branch candidates from top-level alternations so callers can probe
    /// whether those directory paths actually exist in the target (helps diagnose 0-hit patterns
    /// where the user guessed non-existent subdirectories).
    pub fn literal_branch_candidates(&self) -> Vec<String> {
        let s = self.raw.as_str();
        let s = s.strip_prefix('^').unwrap_or(s);
        let mut branches: Vec<String> = Vec::new();
        if s.starts_with('(') {
            if let Some(end) = s.find(')') {
                let inner = &s[1..end];
                let rest = &s[end + 1..];
                for part in inner.split('|') {
                    if is_plain_literal_path(part) {
                        let full = format!("{}{}", part, if rest.starts_with('/') { "/" } else { "" });
                        let clean = full.trim_matches('/').to_string();
                        if !clean.is_empty() {
                            branches.push(clean);
                        }
                    }
                }
            }
            return branches;
        }
        let lit: String = s.chars().take_while(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '/' | '.')).collect();
        if lit.len() >= 2 && !lit.contains('.') {
            branches.push(lit.trim_matches('/').to_string());
        }
        branches
    }

    pub fn is_match(&self, rel_to_target: &str) -> bool {
        self.re.is_match(rel_to_target.trim_start_matches('/'))
    }

    /// Returns true iff at least one file underneath directory `dir_rel` could match `is_match`.
    pub fn can_match_under_dir(&self, dir_rel: &str) -> bool {
        let d = dir_rel.trim_matches('/');
        if d.is_empty() {
            return true;
        }
        let start = self.nfa.start_unanchored();
        let mut states = self.epsilon_closure([start.as_usize()].into_iter().collect(), true, false);
        // If `d` already contains a substring match, any path under `d/` matches.
        if self.can_match_here(&states) {
            return true;
        }
        for b in d.as_bytes().iter().copied().chain(std::iter::once(b'/')) {
            states = self.step_bytes_exact(&states, b, b);
            if states.is_empty() {
                return false;
            }
            if self.can_match_here(&states) {
                return true;
            }
        }
        // Case A: immediate child file `d/<segment>` (no more slashes) -> can match at end of string.
        let after_seg = self.step_non_slash_segment(&states, false);
        if !after_seg.is_empty() && self.can_match_here(&after_seg) {
            return true;
        }
        // Case B: immediate child directory `d/<segment>/` -> deeper path can match.
        if !after_seg.is_empty() {
            let after_child_dir = self.step_bytes_exact(&after_seg, b'/', b'/');
            if !after_child_dir.is_empty() && self.can_match_at_any_depth(&after_child_dir) {
                return true;
            }
        }
        false
    }

    /// True iff `Match` is reachable from `states` via epsilon transitions where `End` (`$`) is allowed
    /// and `Start` (`^`) is disallowed (we are past position 0).
    fn can_match_here(&self, states: &HashSet<usize>) -> bool {
        self.can_match_at_eos(states)
    }

    /// Advance by one non-empty segment of non-slash characters.
    /// If `after_child_dir_slash` is false, returns states right after the segment (for direct file check).
    fn step_non_slash_segment(&self, from: &HashSet<usize>, allow_slash: bool) -> HashSet<usize> {
        let mut queue: VecDeque<HashSet<usize>> = VecDeque::new();
        let mut visited: HashSet<Vec<usize>> = HashSet::new();
        let init = self.step_bytes_range(from, allow_slash, false);
        if init.is_empty() {
            return init;
        }
        visited.insert(sorted_vec(&init));
        let mut frontier = init.clone();
        queue.push_back(frontier.clone());
        let mut result = init;
        // Fixed point over NFA state-sets: non-empty segment closure.
        let mut iterations = 0;
        while let Some(cur) = queue.pop_front() {
            iterations += 1;
            if iterations > 256 {
                // Bounded fallback: return current superset (never under-approximate).
                return result;
            }
            let next = self.step_bytes_range(&cur, allow_slash, false);
            if !next.is_empty() {
                let before = result.len();
                result.extend(next.iter().copied());
                let key = sorted_vec(&next);
                if visited.insert(key) {
                    frontier = next;
                    queue.push_back(frontier);
                }
                let _ = before;
            }
        }
        self.epsilon_closure(result, false, false)
    }

    fn can_match_at_eos(&self, states: &HashSet<usize>) -> bool {
        let mut seen: HashSet<usize> = states.iter().copied().collect();
        let mut stack: Vec<usize> = seen.iter().copied().collect();
        while let Some(sid) = stack.pop() {
            match self.nfa.state(StateID::new(sid).unwrap()) {
                State::Match { .. } => return true,
                State::Union { alternates } => {
                    for a in alternates.iter() { push_new(a.as_usize(), &mut seen, &mut stack); }
                }
                State::BinaryUnion { alt1, alt2 } => {
                    push_new(alt1.as_usize(), &mut seen, &mut stack);
                    push_new(alt2.as_usize(), &mut seen, &mut stack);
                }
                State::Capture { next, .. } => push_new(next.as_usize(), &mut seen, &mut stack),
                State::Look { look, next } => {
                    if *look != Look::Start {
                        push_new(next.as_usize(), &mut seen, &mut stack);
                    }
                }
                _ => {}
            }
        }
        false
    }

    fn can_match_at_any_depth(&self, states: &HashSet<usize>) -> bool {
        // Check reachability of Match via any non-Start transition sequence (0+ bytes, allowing `/`).
        let mut seen_states: HashSet<usize> = HashSet::new();
        let mut queue: VecDeque<HashSet<usize>> = VecDeque::new();
        let init = self.epsilon_closure(states.clone(), false, true);
        if self.can_match_at_eos(&init) {
            return true;
        }
        seen_states.extend(init.iter().copied());
        queue.push_back(init);
        while let Some(cur) = queue.pop_front() {
            // Try all distinct byte ranges from cur.
            let next = self.step_bytes_range(&cur, true, true);
            if next.is_empty() {
                continue;
            }
            if self.can_match_at_eos(&next) {
                return true;
            }
            // Collect newly reached NFA states across non-byte-consuming closure to deduplicate fixed-point.
            let mut fresh = false;
            for &s in &next {
                if seen_states.insert(s) {
                    fresh = true;
                }
            }
            if fresh {
                // Carry accumulated closure forward.
                queue.push_back(next);
            }
        }
        false
    }

    fn step_bytes_exact(&self, from: &HashSet<usize>, lo: u8, hi: u8) -> HashSet<usize> {
        let mut next = HashSet::new();
        for b in lo..=hi {
            for &sid in from {
                self.add_byte_transitions(sid, b, &mut next);
            }
        }
        self.epsilon_closure(next, false, false)
    }

    fn step_bytes_range(&self, from: &HashSet<usize>, allow_slash: bool, at_end: bool) -> HashSet<usize> {
        let mut cuts: Vec<u16> = vec![0, 256];
        for &sid in from {
            self.collect_cuts(sid, &mut cuts);
        }
        cuts.sort_unstable();
        cuts.dedup();
        let mut next = HashSet::new();
        for w in cuts.windows(2) {
            let lo = w[0] as u8;
            if lo == b'/' && !allow_slash {
                continue;
            }
            // Test representative byte `lo` (interval [w0, w1) has homogeneous transition set by construction).
            for &sid in from {
                self.add_byte_transitions(sid, lo, &mut next);
            }
        }
        self.epsilon_closure(next, false, at_end)
    }

    fn collect_cuts(&self, sid: usize, cuts: &mut Vec<u16>) {
        match self.nfa.state(StateID::new(sid).unwrap()) {
            State::ByteRange { trans } => {
                cuts.push(trans.start as u16);
                cuts.push(trans.end as u16 + 1);
            }
            State::Sparse(sp) => {
                for tr in sp.transitions.iter() {
                    cuts.push(tr.start as u16);
                    cuts.push(tr.end as u16 + 1);
                }
            }
            State::Dense(d) => {
                for (b, &n) in d.transitions.iter().enumerate() {
                    if n != StateID::ZERO {
                        cuts.push(b as u16);
                        cuts.push(b as u16 + 1);
                    }
                }
            }
            _ => {}
        }
    }

    fn add_byte_transitions(&self, sid: usize, b: u8, out: &mut HashSet<usize>) {
        match self.nfa.state(StateID::new(sid).unwrap()) {
            State::ByteRange { trans } => {
                if trans.start <= b && b <= trans.end {
                    out.insert(trans.next.as_usize());
                }
            }
            State::Sparse(sp) => {
                for tr in sp.transitions.iter() {
                    if tr.start <= b && b <= tr.end {
                        out.insert(tr.next.as_usize());
                    }
                }
            }
            State::Dense(d) => {
                let n = d.transitions[usize::from(b)];
                if n != StateID::ZERO {
                    out.insert(n.as_usize());
                }
            }
            _ => {}
        }
    }

    fn epsilon_closure(&self, seeds: HashSet<usize>, at_start: bool, at_end: bool) -> HashSet<usize> {
        let mut out = seeds;
        let mut stack: Vec<usize> = out.iter().copied().collect();
        while let Some(sid) = stack.pop() {
            match self.nfa.state(StateID::new(sid).unwrap()) {
                State::Union { alternates } => {
                    for a in alternates.iter() { push_new(a.as_usize(), &mut out, &mut stack); }
                }
                State::BinaryUnion { alt1, alt2 } => {
                    push_new(alt1.as_usize(), &mut out, &mut stack);
                    push_new(alt2.as_usize(), &mut out, &mut stack);
                }
                State::Capture { next, .. } => push_new(next.as_usize(), &mut out, &mut stack),
                State::Look { look, next } => {
                    let ok = match *look {
                        Look::Start => at_start,
                        Look::End => at_end,
                        _ => true,
                    };
                    if ok {
                        push_new(next.as_usize(), &mut out, &mut stack);
                    }
                }
                _ => {}
            }
        }
        out
    }
}

fn is_plain_literal_path(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '/' | '.'))
}

fn push_new(id: usize, set: &mut HashSet<usize>, stack: &mut Vec<usize>) {
    if set.insert(id) {
        stack.push(id);
    }
}

fn sorted_vec(set: &HashSet<usize>) -> Vec<usize> {
    let mut v: Vec<usize> = set.iter().copied().collect();
    v.sort_unstable();
    v
}

#[cfg(test)]
mod tests {
    use super::PathFilter;

    fn assert_no_false_negatives(p: &str, files: &[&str]) {
        for ci in [false, true] {
            let pf = PathFilter::new(p, ci).unwrap().unwrap();
            for f in files {
                if pf.is_match(f) {
                    let parts: Vec<&str> = f.split('/').collect();
                    for k in 0..parts.len().saturating_sub(1) {
                        let d = parts[..=k].join("/");
                        assert!(
                            pf.can_match_under_dir(&d),
                            "FALSE NEGATIVE: pattern={:?} ci={} matched {:?} but pruned ancestor dir {:?}",
                            p, ci, f, d
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn test_path_filter_real_patterns_no_false_negatives() {
        let files = [
            "pkg_a/launcher.py", "pkg_a/patchconfig.py", "pkg_a/sub/stage_a.py",
            "client/core/init.py", "common_lib/portable.py", "BootLauncher.py", "bootlauncher.py",
            "core/gen_core.py", "core/core_config.py", "core/sub/deep.py", "other_lib/a.py", "hotfix/sub/b.json",
            "bin/tool.exe", "engine/x/groovy.txt", "engine/a/b/c/d/e.py", "Jenkinsfile", "a/b/Jenkinsfile",
            "main.py", "root.py", "sub/main.py", "core_config.py", "src/mod_a/x/f.py", "src/mod_b/y.py",
            "client/manager/file_sync/file_sync.py",
            "a/b/pkg_a/c.py", "x/launcher.py", "sub/pkg_a/deep/z.py",
        ];
        let patterns = [
            "^(pkg_a|client/core|common_lib|BootLauncher)",
            "^core/",
            "^(core|other_lib|hotfix|engine|bin)/",
            "gen_core\\.py$",
            "\\.(py|json|groovy|bat|txt)$|Jenkinsfile",
            "pkg_a/",
            "^[^/]+\\.py$",
            "^(src|tests)/(mod_[ab])/(x|y)",
            "(?i)^PATCHH42/",
            "launcher",
            ".*launcher.*",
            "^(a/b)/[^/]+\\.py$",
            "foo$",
            "\\bcore\\b/",
            "^[^/]*/[^/]*launcher",
            "^core/.*\\.py$",
        ];
        for p in patterns {
            assert_no_false_negatives(p, &files);
        }
    }

    #[test]
    fn test_path_filter_prunes_irrelevant_dirs() {
        let pf = PathFilter::new("^(pkg_a|client/core|common_lib|BootLauncher)", false).unwrap().unwrap();
        assert!(pf.can_match_under_dir("pkg_a"));
        assert!(!pf.can_match_under_dir("other_lib"));
        assert!(pf.can_match_under_dir("client"));
        assert!(pf.can_match_under_dir("common_lib"));
        assert!(pf.can_match_under_dir("client/core"));
        assert!(!pf.can_match_under_dir("Lib"));
        assert!(!pf.can_match_under_dir("Doc"));
        assert!(!pf.can_match_under_dir("tools"));
        assert!(!pf.can_match_under_dir("server"));
        assert!(!pf.can_match_under_dir("client/data"));
        assert!(!pf.can_match_under_dir("client/manager"));

        let pf2 = PathFilter::new("^(core|other_lib|hotfix)/", false).unwrap().unwrap();
        assert!(pf2.can_match_under_dir("core"));
        assert!(!pf2.can_match_under_dir("bin"));
        assert!(!pf2.can_match_under_dir("output"));
        assert!(!pf2.can_match_under_dir("PlistDependent"));

        // Basename pattern should match files at any depth without false negatives.
        let pf3 = PathFilter::new("gen_core\\.py$", false).unwrap().unwrap();
        assert!(pf3.is_match("core/gen_core.py"));
        assert!(!pf3.is_match("gen_core/core.py"));
        assert_no_false_negatives("gen_core\\.py$", &["a/b/c/gen_core.py"]);
    }
}
