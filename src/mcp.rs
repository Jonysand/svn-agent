use crate::engine::SvnEngine;
use crate::tools::{call_tool, dispatch_tool_name, tool_specs};
use serde_json::{json, Value};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::time::Duration;

pub fn run_mcp(repo_root: Option<String>, data_dir: Option<PathBuf>, use_daemon: bool) -> Result<(), String> {
    let engine = SvnEngine::new(repo_root.clone(), data_dir.clone())?;
    {
        let eng = engine.clone();
        std::thread::spawn(move || {
            eng.scan_local_wcs(&[]);
        });
    }

    let stdin = io::stdin();
    let mut stdout = io::stdout();
    let reader = stdin.lock();
    let mut buf_reader = std::io::BufReader::new(reader);

    loop {
        let msg = read_rpc_message(&mut buf_reader).map_err(|e| e.to_string())?;
        let line = match msg {
            Some(l) => l,
            None => break,
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let resp = json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": format!("Parse error: {}", e)}});
                write_rpc_message(&mut stdout, &resp).map_err(|e| e.to_string())?;
                continue;
            }
        };

        let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");
        let id = req.get("id").cloned();
        if id.is_none() || id.as_ref().map(|v| v.is_null()).unwrap_or(true) {
            continue;
        }

        let resp = match method {
            "initialize" => {
                if let Some(ci) = req.get("params").and_then(|p| p.get("clientInfo")).and_then(|c| c.get("name")).and_then(|n| n.as_str()) {
                    crate::review::viz::record_mcp_client_info(ci);
                }
                let client_ver = req
                    .get("params")
                    .and_then(|p| p.get("protocolVersion"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("2024-11-05");
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "protocolVersion": client_ver,
                        "capabilities": {
                            "tools": {"listChanged": false}
                        },
                        "serverInfo": {
                            "name": "svn-agent",
                            "version": env!("CARGO_PKG_VERSION")
                        },
                        "instructions": "SVN review workflow (applies in EVERY working directory): Never commit to remote SVN without explicit user confirmation. Before commit/merge/edit with review=true or svn_review_create, svn-agent exports a self-contained simplified-diff .html file and returns review_html_path. In Codex environments it ALSO returns codex_visualize_ref (a ready-made Codex Visualize reference token for an inline interactive diff preview): when codex_visualize_ref is present, you MUST emit its exact value verbatim ALONE on its own line (NO other text on that line, NOT in a code block, NOT in commentary) in your FINAL response of that turn so Codex renders the inline diff preview directly in the conversation; still keep review_html_path available as the full review HTML and commit target. Only after the user reviews the diff and explicitly confirms in chat, call svn_review_commit(review_file=review_html_path, expected_content_sha256=<reviewed content_sha256>, approve_first=true, message=..., included_files=...). To present an existing review_html_path via Codex visualize later, call svn_review_visualize(review_file=...). Outside Codex (no codex_visualize_ref), give review_html_path to the user as a clickable local file link for review. For branch diff comparison use svn_compare with review=true (read-only). SVN LOG ENCODING GUARD: NEVER run `svn commit -m \"中文\"` (CP936/GBK console mojibake). Prefer svn-agent native commits or pass message (native UTF-8 in-process) / message_file (path to a UTF-8 WITHOUT BOM file written via Python `open(p,'wb').write(msg.encode('utf-8'))`, NEVER via .ps1 / Out-File / `>`) — svn-agent passes UTF-8 directly into libsvn with zero console transcoding. If external `svn` CLI is unavoidable, use `-F <utf8_no_bom_file> --encoding UTF-8`; fix garbled logs via svn_fix_log(url, rev, message|message_file|auto) or `svn propset svn:log --revprop -r <REV> -F <file> --encoding UTF-8`."
                    }
                })
            }
            "ping" => json!({"jsonrpc": "2.0", "id": id, "result": {}}),
            "tools/list" => json!({"jsonrpc": "2.0", "id": id, "result": {"tools": tool_specs()}}),
            "resources/list" => json!({"jsonrpc": "2.0", "id": id, "result": {"resources": []}}),
            "prompts/list" => json!({"jsonrpc": "2.0", "id": id, "result": {"prompts": []}}),
            "tools/call" => {
                let params = req.get("params").cloned().unwrap_or(json!({}));
                let name = params.get("name").and_then(|n| n.as_str()).unwrap_or("");
                let mut args = params.get("arguments").cloned().unwrap_or(json!({}));
                let inner = dispatch_tool_name(name, &args);
                // Resolve relative message_file against the MCP client's workspace cwd BEFORE
                // any forwarding to a resident daemon (which may have a different cwd).
                if let Some(mf) = args.get("message_file").and_then(|v| v.as_str()).map(str::to_string) {
                    if !mf.trim().is_empty() {
                        let abs = std::fs::canonicalize(&mf).map(|p| p.to_string_lossy().to_string()).unwrap_or(mf);
                        if let Some(obj) = args.as_object_mut() {
                            obj.insert("message_file".to_string(), json!(abs));
                        }
                    }
                }
                // Forward per-call Codex thread metadata (injected by Codex into params._meta) so the
                // visualize directory belongs to the calling thread even when MCP processes are pooled.
                if let Some(meta) = params.get("_meta") {
                    if let Some(tid) = crate::review::viz::thread_id_from_meta(meta) {
                        if let Some(obj) = args.as_object_mut() {
                            obj.entry("_codex_thread_id".to_string()).or_insert(json!(tid));
                        }
                    }
                }

                let result_val: Result<Value, String> = if use_daemon {
                    let dd = data_dir.clone().unwrap_or_else(crate::cache::default_data_dir);
                    match crate::daemon::try_daemon_tool(&dd, inner, &args, Duration::from_secs(120)) {
                        Ok(v) => Ok(v),
                        Err(_) => call_tool(&engine, inner, &args),
                    }
                } else {
                    call_tool(&engine, inner, &args)
                };

                match result_val {
                    Ok(v) => {
                        let text = serde_json::to_string_pretty(&v).unwrap_or_else(|_| v.to_string());
                        json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "content": [{"type": "text", "text": text}],
                                "isError": false
                            }
                        })
                    }
                    Err(e) => {
                        json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "content": [{"type": "text", "text": format!("Error: {}", e)}],
                                "isError": true
                            }
                        })
                    }
                }
            }
            _ => {
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {"code": -32601, "message": format!("Method not found: {}", method)}
                })
            }
        };

        write_rpc_message(&mut stdout, &resp).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn read_rpc_message(reader: &mut BufReader<io::StdinLock>) -> io::Result<Option<String>> {
    let mut first = String::new();
    let n = reader.read_line(&mut first)?;
    if n == 0 {
        return Ok(None);
    }
    let trimmed = first.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty() {
        return read_rpc_message(reader);
    }
    if trimmed.to_ascii_lowercase().starts_with("content-length:") {
        let len_str = trimmed.split_once(':').map(|(_, v)| v.trim()).unwrap_or("0");
        let mut len: usize = len_str.parse().unwrap_or(0);
        loop {
            let mut hdr = String::new();
            reader.read_line(&mut hdr)?;
            let h = hdr.trim_end_matches(['\r', '\n']);
            if h.is_empty() {
                break;
            }
            if h.to_ascii_lowercase().starts_with("content-length:") {
                if let Some((_, v)) = h.split_once(':') {
                    len = v.trim().parse().unwrap_or(len);
                }
            }
        }
        let mut bytes = vec![0u8; len];
        reader.read_exact(&mut bytes)?;
        return Ok(Some(String::from_utf8_lossy(&bytes).into_owned()));
    }
    Ok(Some(trimmed.to_string()))
}

fn write_rpc_message(stdout: &mut io::Stdout, value: &Value) -> io::Result<()> {
    let s = serde_json::to_string(value)?;
    stdout.write_all(s.as_bytes())?;
    stdout.write_all(b"\n")?;
    stdout.flush()
}
