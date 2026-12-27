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
    {
        let dd_r = data_dir.clone().unwrap_or_else(crate::cache::default_data_dir);
        std::thread::spawn(move || {
            // Spawn dedicated standalone review server process — never host HTTP inside MCP process
            // (prevents stale UI/gates after binary upgrade and avoids TerminateProcess on host MCP).
            let _ = crate::review::server::ensure_review_server(&dd_r);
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
                        }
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
                let args = params.get("arguments").cloned().unwrap_or(json!({}));
                let inner = dispatch_tool_name(name, &args);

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
