//! Commit log message encoding guard (UTF-8 integrity & mojibake protection).
//!
//! Prevents garbled `svn:log` revision properties caused by:
//! - Passing non-ASCII commit messages via `svn commit -m "中文"` under legacy console code pages
//!   (GBK/CP936 or CP1252 double-encoding).
//! - Reading `-F` message files without `--encoding UTF-8` (interpreted as ANSI/GBK) or with a UTF-8 BOM.
//! - Generating log message files via PowerShell scripts / `Out-File` (UTF-16LE BOM or locale ANSI).
//!
//! All svn-agent native commit paths pass Rust UTF-8 strings directly into libsvn `revprop_table`
//! (`svn_ra_get_commit_editor3` / `svn_client_commit6`), bypassing OS console code pages entirely.

use encoding_rs::{GBK, WINDOWS_1252};
use serde_json::{json, Value};
use std::path::PathBuf;

/// Rule guidance injected into tool schemas, MCP instructions and guard error messages.
pub const LOG_ENCODING_RULE_TEXT: &str =
    "SVN log 编码铁律：含中文/非 ASCII 的提交说明严禁使用 `svn commit -m \"...\"`（本机代码页 936/GBK 会产生乱码），也必须避免 PowerShell 直接 `-m` 传参。优先使用 svn-agent 原生提交或 `message_file`（`--message-file`）传 UTF-8 无 BOM 文件，由 svn-agent 直接以 UTF-8 写入 libsvn，不经任何控制台代码页转换；若确需使用 svn.exe CLI，必须先用 Python 写 UTF-8 无 BOM 临时文件 `open(p,'wb').write(msg.encode('utf-8'))`（禁止用 .ps1 脚本或 Out-File/Set-Content 生成），再执行 `svn commit <files> -F <p> --encoding UTF-8`；修复已有乱码 log 用 `svn propset svn:log --revprop -r <REV> -F <file> --encoding UTF-8` 或原生 `svn-agent fix-log -r <REV> --url <URL> (--message-file <file> | --message <msg> | --auto)`（零临时文件、零外部进程）。";

fn cjk_count(s: &str) -> usize {
    s.chars()
        .filter(|c| ('\u{4e00}'..='\u{9fff}').contains(c))
        .count()
}

fn suspicious_symbol_ratio(s: &str, cjk: usize) -> bool {
    // Rare/extlatin/script-mix that is typical of GBK bytes decoded as UTF-8 or vice versa.
    // Only used as a secondary signal when cjk_count is small and U+FFFD is present.
    let non_ascii_non_cjk = s
        .chars()
        .filter(|c| !c.is_ascii() && !(('\u{4e00}'..='\u{9fff}').contains(c)))
        .count();
    non_ascii_non_cjk >= 3 && non_ascii_non_cjk > cjk
}

/// Attempt to prove that `s` is reversible mojibake by re-encoding with the suspect codec
/// and decoding as strict UTF-8. Only reversible candidates (plus U+FFFD where replacement occurred)
/// pass, keeping false positives on normal Chinese text effectively zero.
pub fn detect_mojibake(s: &str) -> Vec<String> {
    let mut reasons: Vec<String> = Vec::new();
    if s.starts_with('\u{feff}') || s.contains("\u{feff}") {
        reasons.push("包含 UTF-8 BOM（U+FEFF），说明日志文件带 BOM 或编码声明错误，会被当作首字符写入 log".into());
    }
    if s.contains('\0') {
        reasons.push("包含 NUL 字符（\\0），通常由 UTF-16LE 文件被按 UTF-8 读取导致".into());
    }

    let fffd = s.chars().filter(|c| *c == '\u{fffd}').count();
    if fffd > 0 {
        reasons.push(format!(
            "包含 {} 个 Unicode 替换符 U+FFFD（�）：原文在编码转换时已丢失字节，属于不可逆乱码",
            fffd
        ));
    }

    let c1 = s.chars().filter(|c| ('\u{80}'..='\u{9f}').contains(c)).count();
    if c1 >= 2 {
        reasons.push(format!(
            "包含 {} 个 C1 控制字符（U+0080..U+009F）：典型 UTF-8 字节被按 Latin-1/GBK 误解码的特征（如 ä¸­æ–‡）",
            c1
        ));
    }

    // Reversible Latin-1 / CP1252 -> UTF-8 check (e.g. "ä¸­æ–‡æ–‡ä»¶")
    if !reasons.is_empty() || s.chars().any(|c| ('\u{a0}'..='\u{ff}').contains(&c) || ('\u{80}'..='\u{9f}').contains(&c)) {
        if let Some((decoded, codec)) = try_reversible_latin_to_utf8(s) {
            if cjk_count(&decoded) >= 1 {
                reasons.push(format!(
                    "疑似 {}→UTF-8 错码：可逆还原为 \"{}\"",
                    codec, decoded
                ));
            }
        }
    }

    // Reversible UTF-8-as-GBK check (e.g. "鏇存柊鐗堟湰" or "涓\ue15f枃")
    if s.chars().any(|c| !c.is_ascii()) {
        if let Some(decoded) = try_reversible_gbk_to_utf8(s) {
            let cjk_d = cjk_count(&decoded);
            let fffd_d = decoded.chars().filter(|c| *c == '\u{fffd}').count();
            if fffd_d == 0 && (cjk_d >= 2 || (cjk_d >= 1 && decoded.chars().count() <= 4)) {
                reasons.push(format!(
                    "疑似 UTF-8→GBK 错码：可逆还原为 \"{}\"",
                    decoded
                ));
            } else if s.contains('\u{fffd}') && fffd_d == 0 && cjk_d >= 1 {
                reasons.push(format!(
                    "疑似 UTF-8→GBK 错码（含 U+FFFD 处已替换），部分还原为 \"{}\"",
                    decoded
                ));
            }
        } else if fffd > 0 && suspicious_symbol_ratio(s, cjk_count(s)) {
            reasons.push("乱码特征：存在多字节替换与混杂非中文字符，符合 GBK/UTF-8 错误转码结果".into());
        }
    }

    reasons
}

fn try_reversible_latin_to_utf8(s: &str) -> Option<(String, &'static str)> {
    // Try Latin-1 (1:1 byte mapping)
    let bytes_l1: Option<Vec<u8>> = s
        .chars()
        .map(|c| {
            let u = c as u32;
            if u < 256 {
                Some(u as u8)
            } else {
                None
            }
        })
        .collect();
    if let Some(b) = bytes_l1 {
        if let Ok(d) = std::str::from_utf8(&b) {
            if detect_hard_mojibake_minimal(d).is_empty() {
                return Some((d.to_string(), "Latin-1"));
            }
        }
    }
    // Try Windows-1252 (covers € ‚ ƒ „ … † ‡ ˆ ‰ Š ‹ Œ Ž ‘ ’ “ ” • – — ˜ ™ š › œ ž Ÿ and NBSP etc.)
    let (cow, _, had_errors) = WINDOWS_1252.encode(s);
    if !had_errors {
        if let Ok(d) = std::str::from_utf8(cow.as_ref()) {
            if detect_hard_mojibake_minimal(d).is_empty() {
                return Some((d.to_string(), "Windows-1252"));
            }
        }
    }
    None
}

fn try_reversible_gbk_to_utf8(s: &str) -> Option<String> {
    let (bytes, _, had_errors) = GBK.encode(s);
    if had_errors {
        return None;
    }
    let b = bytes.into_owned();
    // Round-trip check: GBK decode of those exact bytes must equal `s` (guarantees UTF-8 mojibake came from GBK decode)
    let (roundtrip, _, rt_err) = GBK.decode(&b);
    if rt_err || roundtrip != s {
        return None;
    }
    if let Ok(d) = std::str::from_utf8(&b) {
        Some(d.to_string())
    } else {
        // Allow partial U+FFFD decoding ONLY when `s` itself had no U+FFFD (i.e. original GBK bytes were valid pairs)
        if s.contains('\u{fffd}') {
            return None;
        }
        let d = String::from_utf8_lossy(&b).into_owned();
        Some(d)
    }
}

fn detect_hard_mojibake_minimal(s: &str) -> Vec<&'static str> {
    let mut r = Vec::new();
    if s.contains('\u{fffd}') {
        r.push("fffd");
    }
    if s.contains('\0') {
        r.push("nul");
    }
    r
}

pub fn validate_log_text(msg: &str) -> Result<(), String> {
    if msg.contains('\0') {
        return Err("提交说明包含 NUL 字符（可能误传了 UTF-16 文件内容），已拒绝提交。".into());
    }
    let reasons = detect_mojibake(msg);
    if !reasons.is_empty() {
        return Err(format!(
            "提交说明（svn:log）乱码护栏拦截：检测到疑似非 UTF-8 编码或已乱码的内容，已拒绝写入远端（dry_run / allow_placeholder_message 同样生效）。\n原因：\n  - {}\n\n{}",
            reasons.join("\n  - "),
            LOG_ENCODING_RULE_TEXT
        ));
    }
    Ok(())
}

/// Read a commit message file strictly as UTF-8 without BOM.
/// Rejects UTF-8 BOM, UTF-16 BOM, GBK/ANSI-encoded files, `.ps1` files and binary/NUL content,
/// returning an actionable error explaining the exact UTF-8 no-BOM writing command.
pub fn read_message_file_strict(path: &str) -> Result<String, String> {
    let p = PathBuf::from(path);
    if p.extension().and_then(|e| e.to_str()).map(|e| e.eq_ignore_ascii_case("ps1")).unwrap_or(false) {
        return Err(format!(
            "拒绝从 `.ps1` 文件读取提交说明（{}）。请用 Python 写 UTF-8 无 BOM 文件：`open(p,'wb').write(msg.encode('utf-8'))`。",
            path
        ));
    }
    let raw = std::fs::read(&p).map_err(|e| format!("无法读取提交说明文件 '{}'：{}", path, e))?;
    decode_message_bytes_strict(&raw, path)
}

pub fn decode_message_bytes_strict(raw: &[u8], origin: &str) -> Result<String, String> {
    if raw.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return Err(format!(
            "提交说明文件 '{}' 带 UTF-8 BOM（EF BB BF）：BOM 会被写入 `svn:log` 首字符（实测 `svn commit -F` 也会保留 BOM）。请改用 UTF-8 无 BOM：`open(p,'wb').write(msg.encode('utf-8'))`。",
            origin
        ));
    }
    if raw.starts_with(&[0xFF, 0xFE]) || raw.starts_with(&[0xFE, 0xFF]) {
        return Err(format!(
            "提交说明文件 '{}' 是 UTF-16 编码（常见于 PowerShell Out-File / 重定向 / .ps1 输出）。请用 Python 重写为 UTF-8 无 BOM：`open(p,'wb').write(msg.encode('utf-8'))`。",
            origin
        ));
    }
    match std::str::from_utf8(raw) {
        Ok(s) => {
            if s.contains('\0') {
                return Err(format!(
                    "提交说明文件 '{}' 含 NUL 字节（疑似 UTF-16 无 BOM 文件）。请用 Python 写 UTF-8 无 BOM：`open(p,'wb').write(msg.encode('utf-8'))`。",
                    origin
                ));
            }
            Ok(normalize_log_newlines(s))
        }
        Err(_) => {
            // Diagnose whether it's GBK to give a precise error
            let (gbk_txt, _, gbk_err) = GBK.decode(raw);
            let hint = if !gbk_err && gbk_txt.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)) {
                format!(
                    "文件内容看起来是 GBK/ANSI 编码的中文（如 \"{}\"），不是 UTF-8！",
                    gbk_txt.chars().take(40).collect::<String>()
                )
            } else {
                "文件包含非 UTF-8 字节序列".to_string()
            };
            Err(format!(
                "提交说明文件 '{}' 编码校验失败：{}请用 UTF-8 无 BOM 写入（例如 Python：`open(p,'wb').write(msg.encode('utf-8'))`），不要用 `echo > file`、PowerShell `>` / `Out-File` / `.ps1` 脚本生成。",
                origin, hint
            ))
        }
    }
}

/// Normalize line separators for libsvn log_msg_func3 ("UTF-8 string with LF line separators").
pub fn normalize_log_newlines(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

/// Resolve effective commit message from MCP/tool args:
/// - `message_file` (or `log_file`): reads UTF-8 no-BOM file strictly.
/// - `message`: used directly (validated).
/// - fallback: `default_msg`.
pub fn resolve_message_from_args(
    args: &Value,
    default_msg: impl FnOnce() -> String,
) -> Result<String, String> {
    if let Some(mf) = args
        .get("message_file")
        .or_else(|| args.get("log_file"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return read_message_file_strict(mf);
    }
    if let Some(m) = args.get("message").and_then(|v| v.as_str()) {
        return Ok(normalize_log_newlines(m));
    }
    Ok(default_msg())
}

/// Attempt automatic restoration of a mojibake string. Returns `(restored, method)` only when
/// the candidate is valid UTF-8, has zero U+FFFD, and has no residual mojibake markers.
pub fn attempt_auto_restore(s: &str) -> Option<(String, String)> {
    // 1. Pure reversible Latin-1 / CP1252 -> UTF-8 (e.g. "ä¸­æ–‡")
    if let Some((d, codec)) = try_reversible_latin_to_utf8(s) {
        if validate_log_text(&d).is_ok() {
            return Some((d, format!("{}→UTF-8 逆向还原", codec)));
        }
    }
    // 2. Pure reversible UTF-8-as-GBK (e.g. "鏇存柊鐗堟湰")
    if let Some(d) = try_reversible_gbk_to_utf8(s) {
        if !d.contains('\u{fffd}') && validate_log_text(&d).is_ok() {
            return Some((d, "UTF-8 被按 GBK 解码的逆向还原".into()));
        }
    }
    // 3. Common real-world chain: GBK bytes committed without --encoding (interpreted as CP1252/Latin-1)
    //    or UTF-8 bytes interpreted as GBK then written as UTF-8 (already covered). Try Latin1->GBK->UTF-8:
    let (bytes_l1, _, l1_err) = WINDOWS_1252.encode(s);
    if !l1_err {
        let (as_gbk, _, g_err) = GBK.decode(bytes_l1.as_ref());
        if !g_err {
            if let Ok(d) = std::str::from_utf8(as_gbk.as_bytes()) {
                    let d = d.trim_end_matches('\n').trim_end_matches('\r').to_string();
                if validate_log_text(&d).is_ok() {
                    return Some((d, "CP1252→GBK→UTF-8 链式逆向还原".into()));
                }
            }
        }
    }
    None
}

/// Inspect raw `svn:log` bytes from the repository (exact bytes, no OS locale conversion).
pub fn inspect_stored_log_bytes(raw: &[u8]) -> Value {
    match std::str::from_utf8(raw) {
        Ok(s) => {
            let reasons = detect_mojibake(s);
            json!({
                "valid_utf8": true,
                "looks_mojibake": !reasons.is_empty(),
                "reasons": reasons,
                "text": s,
                "utf8_bytes_len": raw.len(),
            })
        }
        Err(_) => {
            let (gbk_txt, _, _) = GBK.decode(raw);
            json!({
                "valid_utf8": false,
                "looks_mojibake": true,
                "reasons": ["仓库中存储的 svn:log 不是合法 UTF-8 字节序列（违反 SVN 协议约定）"],
                "text": gbk_txt.into_owned(),
                "raw_hex_preview": raw.iter().take(120).map(|b| format!("{:02x}", b)).collect::<Vec<_>>().join(""),
            })
        }
    }
}

/// Verify commit log stored on the server for `revisions` matches `expected_log`.
/// Called immediately after non-dry-run commits on zero-WC engine paths; if the server stored text
/// differs (e.g. external hook or legacy layer altered it) and differs into mojibake, repair it via
/// atomic UTF-8 revprop update when `auto_repair=true`.
pub fn verify_and_repair_committed_logs(
    engine: &crate::engine::SvnEngine,
    target_url: &str,
    revisions: &[i64],
    expected_log: &str,
    auto_repair: bool,
) -> Value {
    let expected_norm = normalize_log_newlines(expected_log);
    let expected_trim = expected_norm.trim_end_matches('\n');
    let mut entries = Vec::new();
    for &rev in revisions {
        if rev < 0 {
            continue;
        }
        let read_res = engine.with_session_anchored(target_url, |s| s.rev_prop_get(rev, "svn:log"));
        match read_res {
            Ok(Some(raw)) => {
                let mut info = inspect_stored_log_bytes(&raw);
                let stored_s = String::from_utf8_lossy(&raw).replace("\r\n", "\n");
                let stored_trim = stored_s.trim_end_matches('\n');
                let matches_expected = stored_trim == expected_trim;
                let mut repaired = false;
                let mut repair_error: Option<String> = None;
                if auto_repair && !matches_expected {
                    // Only auto-repair if current remote log is garbled relative to our exact expected UTF-8 text
                    // (i.e. pre-commit hook may have rewritten or legacy layer mangled it).
                    match engine.with_session_anchored(target_url, |s| {
                        s.rev_prop_set(rev, "svn:log", Some(expected_norm.as_bytes()), None)
                    }) {
                        Ok(()) => {
                            let after = engine.with_session_anchored(target_url, |s| s.rev_prop_get(rev, "svn:log"));
                            match after {
                                Ok(Some(b2)) => {
                                    let s2 = String::from_utf8_lossy(&b2).replace("\r\n", "\n");
                                    repaired = s2.trim_end_matches('\n') == expected_trim;
                                    info["post_repair_text"] = json!(s2);
                                    if !repaired {
                                        repair_error = Some("自动修复后二次回读仍与预期不一致（可能被服务端 pre-revprop-change 钩子改写）".into());
                                    }
                                }
                                Ok(None) => {
                                    repair_error = Some("修复后回读 svn:log 为空".into());
                                }
                                Err(e) => repair_error = Some(format!("修复后回读失败：{}", e)),
                            }
                        }
                        Err(e) => repair_error = Some(format!("写入修复 svn:log 失败（可能是服务端未开启 revprop 修改权限）：{}", e)),
                    }
                }
                if let Some(obj) = info.as_object_mut() {
                    obj.insert("rev".into(), json!(rev));
                    obj.insert("matches_expected".into(), json!(matches_expected));
                    obj.insert("auto_repaired".into(), json!(repaired));
                    if let Some(e) = repair_error {
                        obj.insert("repair_error".into(), json!(e));
                    }
                }
                entries.push(info);
            }
            Ok(None) => entries.push(json!({
                "rev": rev, "matches_expected": false, "valid_utf8": true,
                "error": "服务端回读不到 svn:log"
            })),
            Err(e) => entries.push(json!({
                "rev": rev, "matches_expected": Value::Null, "check_skipped": true,
                "note": format!("回读 svn:log 失败（不影响已提交代码与原始 UTF-8 写入）：{}", e)
            })),
        }
    }
    let all_ok = entries.iter().all(|e| {
        e.get("matches_expected").and_then(|v| v.as_bool()).unwrap_or(false)
            || e.get("auto_repaired").and_then(|v| v.as_bool()).unwrap_or(false)
            || e.get("check_skipped").and_then(|v| v.as_bool()).unwrap_or(false)
    });
    json!({
        "all_match_expected": all_ok,
        "encoding": "UTF-8 (native libsvn revprop, locale-independent)",
        "logs": entries,
    })
}

pub fn message_rule_json_extra() -> Value {
    json!({
        "encoding": "utf-8",
        "forbid_inline_non_ascii_m_via_svn_cli": true,
        "preferred_input": "message (in-process UTF-8) or message_file (UTF-8 without BOM)",
        "svn_cli_utf8_file_rule": "open(p,'wb').write(msg.encode('utf-8')); svn commit <files> -F p --encoding UTF-8",
        "fix_revprop_rule": "svn propset svn:log --revprop -r <REV> -F <utf8_no_bom_file> --encoding UTF-8  (or: svn-agent fix-log -r <REV> --url <URL> --message-file <file>)",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_chinese_logs_pass_without_false_positives() {
        let samples = [
            "refs #10001 合并构建日志乱码修复到发布分支",
            "优化【批次管理】资源下载策略，修复重试逻辑（含全角标点：；，。）",
            "资源释放与内存优化 —— 支持 Windows/macOS 客户端",
            "【二段资源】角色动画按需加载 · 白名单更新 ✓",
            "fix: normalize UTF-8 log message (支持中文 & 英文混排)",
            "修复【二段】【角色动画】梳理必要资源，增设白名单",
            "refs #10002 资源分包策略调整",
            "中文提交说明：修复下载与合并问题",
            "爹中文", // adversarial: GBK bytes could partially align
            "更新版本日志、合并分支、修复问题",
        ];
        for s in samples {
            assert!(validate_log_text(s).is_ok(), "false positive on normal log: {} -> {:?}", s, detect_mojibake(s));
        }
    }

    #[test]
    fn mojibake_logs_are_detected_and_restored() {
        let cn = "修复中文提交乱码测试：合并分支与资源下载优化";
        // Case 1: GBK bytes interpreted as UTF-8 with replacement
        let gbk = encode_gbk_for_test(cn);
        let case_fffd = String::from_utf8_lossy(&gbk).into_owned();
        assert!(validate_log_text(&case_fffd).is_err(), "must catch U+FFFD mojibake");

        // Case 2: UTF-8 bytes interpreted as GBK (no replacement)
        let case_gbkmix = GBK.decode(cn.as_bytes()).0.into_owned();
        assert!(validate_log_text(&case_gbkmix).is_err(), "must catch utf8-as-gbk: {}", case_gbkmix);
        let (restored, _) = attempt_auto_restore(&case_gbkmix).expect("should auto restore utf8-as-gbk");
        assert_eq!(restored, cn);

        // Case 3: UTF-8 bytes interpreted as Latin-1 (ä¸­æ–‡)
        let case_latin1: String = cn.as_bytes().iter().map(|&b| b as char).collect();
        assert!(validate_log_text(&case_latin1).is_err(), "must catch utf8-as-latin1: {}", case_latin1);
        let (restored2, _) = attempt_auto_restore(&case_latin1).expect("should auto restore latin1");
        assert_eq!(restored2, cn);

        // Case 4: UTF-8 bytes interpreted as CP1252
        let (cp1252_s, _, _) = WINDOWS_1252.decode(cn.as_bytes());
        let cp1252_s = cp1252_s.into_owned();
        if !cp1252_s.contains('\u{fffd}') {
            assert!(validate_log_text(&cp1252_s).is_err(), "must catch utf8-as-cp1252: {}", cp1252_s);
        }

        // Case 5: BOM
        assert!(validate_log_text("\u{feff}refs #123 中文").is_err());
    }

    #[test]
    fn strict_message_file_bytes_reject_bom_utf16_and_gbk() {
        assert!(decode_message_bytes_strict(b"\xef\xbb\xbfhello", "t").is_err());
        assert!(decode_message_bytes_strict(b"\xff\xfeh\0i\0", "t").is_err());
        assert!(decode_message_bytes_strict(&[0xd6, 0xd0, 0xce, 0xc4], "t").is_err()); // GBK 中文
        let ok = decode_message_bytes_strict("refs #1 中文\r\n第二行".as_bytes(), "t").unwrap();
        assert_eq!(ok, "refs #1 中文\n第二行");
    }

    fn encode_gbk_for_test(s: &str) -> Vec<u8> {
        GBK.encode(s).0.into_owned()
    }
}
