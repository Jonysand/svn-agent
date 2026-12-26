use crate::engine::SvnEngine;
use crate::review::store::{gen_random_hex, ReviewStore};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const REVIEW_PORT_START: u16 = 47960;
pub const REVIEW_PORT_END: u16 = 47995;

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct ReviewServerInfo {
    pub pid: u32,
    pub port: u16,
    pub token: String,
    pub started_at: u64,
}

pub fn server_info_path(data_dir: &Path) -> PathBuf {
    data_dir.join("review_server.json")
}

pub fn read_server_info(data_dir: &Path) -> Option<ReviewServerInfo> {
    let s = std::fs::read_to_string(server_info_path(data_dir)).ok()?;
    serde_json::from_str(&s).ok()
}

fn write_server_info(data_dir: &Path, info: &ReviewServerInfo) -> Result<(), String> {
    std::fs::create_dir_all(data_dir).map_err(|e| e.to_string())?;
    let s = serde_json::to_string_pretty(info).map_err(|e| e.to_string())?;
    std::fs::write(server_info_path(data_dir), s).map_err(|e| e.to_string())
}

fn remove_server_info_if_ours(data_dir: &Path) {
    if let Some(cur) = read_server_info(data_dir) {
        if cur.pid == std::process::id() {
            let _ = std::fs::remove_file(server_info_path(data_dir));
        }
    }
}

pub fn review_base_url(data_dir: &Path) -> Option<String> {
    let info = read_server_info(data_dir)?;
    Some(format!("http://127.0.0.1:{}?k={}", info.port, info.token))
}

pub fn review_page_url(data_dir: &Path, id: &str) -> String {
    match read_server_info(data_dir) {
        Some(info) => format!("http://127.0.0.1:{}/r/{}?k={}", info.port, id, info.token),
        None => format!("about:blank#svn-agent-review={}", id),
    }
}

pub fn open_url_in_browser(url: &str) -> bool {
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return false;
    }
    #[cfg(windows)]
    unsafe {
        use std::os::windows::ffi::OsStrExt;
        unsafe extern "system" {
            fn ShellExecuteW(
                hwnd: *mut std::ffi::c_void,
                lpOperation: *const u16,
                lpFile: *const u16,
                lpParameters: *const u16,
                lpDirectory: *const u16,
                nShowCmd: i32,
            ) -> *mut std::ffi::c_void;
        }
        let op: Vec<u16> = std::ffi::OsStr::new("open").encode_wide().chain(std::iter::once(0)).collect();
        let file: Vec<u16> = std::ffi::OsStr::new(url).encode_wide().chain(std::iter::once(0)).collect();
        let r = ShellExecuteW(
            std::ptr::null_mut(),
            op.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            5, // SW_SHOW
        );
        return (r as usize) > 32;
    }
    #[cfg(not(windows))]
    {
        std::process::Command::new("xdg-open").arg(url).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().is_ok()
    }
}

/// Ensure a review HTTP server is running. If embedded mode, spawns an embedded background thread in current process.
/// Otherwise tries an existing healthy server; if none responds, spawns detached `svn-agent review server`.
pub fn ensure_review_server(data_dir: &Path) -> Result<ReviewServerInfo, String> {
    if let Some(info) = probe_running_server(data_dir) {
        return Ok(info);
    }
    spawn_review_server_detached(data_dir)?;
    for _ in 0..60 {
        std::thread::sleep(Duration::from_millis(100));
        if let Some(info) = probe_running_server(data_dir) {
            return Ok(info);
        }
    }
    Err("审阅服务启动超时".into())
}

fn spawn_review_server_detached(data_dir: &Path) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    #[cfg(windows)]
    {
        return spawn_review_detached_win32(&exe.to_string_lossy(), data_dir);
    }
    #[cfg(not(windows))]
    {
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("review").arg("server").arg("run").arg("--data-dir").arg(data_dir);
    cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        cmd.spawn().map_err(|e| format!("启动审阅服务失败: {}", e))?;
        Ok(())
    }
}

#[cfg(windows)]
fn spawn_review_detached_win32(exe: &str, data_dir: &Path) -> Result<(), String> {
    #[repr(C)]
    struct StartupInfoW {
        cb: u32, lpReserved: *mut u16, lpDesktop: *mut u16, lpTitle: *mut u16,
        dwX: u32, dwY: u32, dwXSize: u32, dwYSize: u32, dwXCountChars: u32, dwYCountChars: u32,
        dwFillAttribute: u32, dwFlags: u32, wShowWindow: u16, cbReserved2: u16, lpReserved2: *mut u8,
        hStdInput: *mut std::ffi::c_void, hStdOutput: *mut std::ffi::c_void, hStdError: *mut std::ffi::c_void,
    }
    #[repr(C)]
    struct ProcessInformation {
        hProcess: *mut std::ffi::c_void, hThread: *mut std::ffi::c_void, dwProcessId: u32, dwThreadId: u32,
    }
    unsafe extern "system" {
        fn CreateProcessW(
            lpApplicationName: *const u16, lpCommandLine: *mut u16,
            lpProcessAttributes: *mut std::ffi::c_void, lpThreadAttributes: *mut std::ffi::c_void,
            bInheritHandles: i32, dwCreationFlags: u32, lpEnvironment: *mut std::ffi::c_void,
            lpCurrentDirectory: *const u16, lpStartupInfo: *mut StartupInfoW, lpProcessInformation: *mut ProcessInformation,
        ) -> i32;
        fn CloseHandle(hObject: *mut std::ffi::c_void) -> i32;
    }
    fn quote(s: &str) -> String {
        if s.contains(' ') { format!("\"{}\"", s) } else { s.to_string() }
    }
    let cmdline = format!(
        "{} review server run --data-dir {} ",
        quote(exe),
        quote(&data_dir.to_string_lossy().to_string())
    );
    let mut wide: Vec<u16> = cmdline.encode_utf16().chain(std::iter::once(0)).collect();
    let mut si: StartupInfoW = unsafe { std::mem::zeroed() };
    si.cb = std::mem::size_of::<StartupInfoW>() as u32;
    si.dwFlags = 0x1;
    si.wShowWindow = 0;
    let mut pi: ProcessInformation = unsafe { std::mem::zeroed() };
    const CREATE_NO_WINDOW: u32 = 0x08000000;
    const DETACHED_PROCESS: u32 = 0x00000008;
    let ok = unsafe {
        CreateProcessW(
            std::ptr::null(),
            wide.as_mut_ptr(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            0, // bInheritHandles = FALSE
            CREATE_NO_WINDOW | DETACHED_PROCESS,
            std::ptr::null_mut(),
            std::ptr::null(),
            &mut si,
            &mut pi,
        )
    };
    if ok == 0 {
        return Err(format!("CreateProcessW 启动审阅服务失败, GetLastError={}", unsafe { GetLastErrorCode() }));
    }
    unsafe {
        CloseHandle(pi.hProcess);
        CloseHandle(pi.hThread);
    }
    Ok(())
}

#[cfg(windows)]
unsafe fn GetLastErrorCode() -> u32 {
    unsafe extern "system" {
        fn GetLastError() -> u32;
    }
    unsafe { GetLastError() }
}

pub fn probe_running_server(data_dir: &Path) -> Option<ReviewServerInfo> {
    let info = read_server_info(data_dir)?;
    if ping_server(&info).is_ok() {
        Some(info)
    } else {
        let _ = std::fs::remove_file(server_info_path(data_dir));
        None
    }
}

fn ping_server(info: &ReviewServerInfo) -> Result<(), String> {
    let addr: std::net::SocketAddr = format!("127.0.0.1:{}", info.port).parse::<std::net::SocketAddr>().map_err(|e| e.to_string())?;
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(500)).map_err(|e| e.to_string())?;
    s.set_read_timeout(Some(Duration::from_millis(1500))).ok();
    s.set_write_timeout(Some(Duration::from_millis(1500))).ok();
    write!(
        s,
        "GET /api/health HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nX-Review-Token: {}\r\nConnection: close\r\n\r\n",
        info.port, info.token
    )
    .map_err(|e| e.to_string())?;
    let mut buf = String::new();
    let mut reader = BufReader::new(s);
    reader.read_line(&mut buf).map_err(|e| e.to_string())?;
    if buf.contains("200") {
        Ok(())
    } else {
        Err("bad status".into())
    }
}

/// Start embedded review server inside an existing long-lived process (e.g. MCP / daemon).
/// Returns (base_url, token).
pub fn start_embedded_server(engine: Arc<SvnEngine>, data_dir: &Path) -> Result<ReviewServerInfo, String> {
    if let Some(info) = probe_running_server(data_dir) {
        return Ok(info);
    }
    run_http_listener(engine, data_dir, None, false)
}

pub fn run_standalone_server(engine: Arc<SvnEngine>, data_dir: &Path, preferred_port: Option<u16>) -> Result<(), String> {
    run_http_listener_blocking(engine, data_dir, preferred_port)
}

fn run_http_listener(engine: Arc<SvnEngine>, data_dir: &Path, preferred_port: Option<u16>, _blocking: bool) -> Result<ReviewServerInfo, String> {
    let (listener, port) = bind_listener(data_dir, preferred_port)?;
    let token = gen_random_hex(16);
    let info = ReviewServerInfo {
        pid: std::process::id(),
        port,
        token: token.clone(),
        started_at: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
    };
    write_server_info(data_dir, &info)?;
    let dd = data_dir.to_path_buf();
    let eng = engine.clone();
    let info_clone = info.clone();
    std::thread::spawn(move || {
        serve_loop(listener, eng, dd, token);
        let _ = info_clone;
    });
    Ok(info)
}

fn run_http_listener_blocking(engine: Arc<SvnEngine>, data_dir: &Path, preferred_port: Option<u16>) -> Result<(), String> {
    if let Some(existing) = probe_running_server(data_dir) {
        return Err(format!("审阅服务已在运行: http://127.0.0.1:{}?k={}", existing.port, existing.token));
    }
    let (listener, port) = bind_listener(data_dir, preferred_port)?;
    let token = gen_random_hex(16);
    let info = ReviewServerInfo {
        pid: std::process::id(),
        port,
        token: token.clone(),
        started_at: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
    };
    write_server_info(data_dir, &info)?;
    let dd = data_dir.to_path_buf();
    let info_print = info.clone();
    eprintln!("SVN Review Server listening at http://127.0.0.1:{}?k={}", info_print.port, info_print.token);
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        serve_loop(listener, engine, dd.clone(), token);
    }));
    remove_server_info_if_ours(&dd);
    let _ = res;
    Ok(())
}

fn bind_listener(data_dir: &Path, preferred_port: Option<u16>) -> Result<(TcpListener, u16), String> {
    let _ = data_dir;
    let mut candidates: Vec<u16> = Vec::new();
    if let Some(p) = preferred_port {
        candidates.push(p);
    }
    candidates.extend(REVIEW_PORT_START..=REVIEW_PORT_END);
    for p in candidates {
        if let Ok(l) = TcpListener::bind(("127.0.0.1", p)) {
            let port = l.local_addr().map(|a| a.port()).unwrap_or(p);
            return Ok((l, port));
        }
    }
    TcpListener::bind(("127.0.0.1", 0)).map(|l| {
        let port = l.local_addr().map(|a| a.port()).unwrap_or(0);
        (l, port)
    }).map_err(|e| format!("无法绑定本地审阅端口: {}", e))
}

fn serve_loop(listener: TcpListener, engine: Arc<SvnEngine>, data_dir: PathBuf, token: String) {
    let store = Arc::new(ReviewStore::new(engine));
    for stream in listener.incoming() {
        match stream {
            Ok(s) => {
                let st = store.clone();
                let tok = token.clone();
                let dd = data_dir.clone();
                std::thread::spawn(move || {
                    let _ = handle_http(s, st, tok, dd);
                });
            }
            Err(_) => {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

struct HttpRequest {
    method: String,
    path: String,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

fn parse_http(s: &TcpStream) -> std::io::Result<HttpRequest> {
    let mut reader = BufReader::new(s);
    let mut req_line = String::new();
    reader.read_line(&mut req_line)?;
    let parts: Vec<&str> = req_line.split_whitespace().collect();
    let method = parts.first().copied().unwrap_or("GET").to_string();
    let target = parts.get(1).copied().unwrap_or("/").to_string();
    let (path_raw, query_raw) = target.split_once('?').map(|(a, b)| (a, b)).unwrap_or((target.as_str(), ""));
    let path = percent_decode(path_raw);
    let mut query = HashMap::new();
    for kv in query_raw.split('&') {
        if kv.is_empty() {
            continue;
        }
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        query.insert(percent_decode(k), percent_decode(v));
    }
    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let t = line.trim_end_matches(['\r', '\n']);
        if t.is_empty() {
            break;
        }
        if let Some((k, v)) = t.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let clen: usize = headers.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
    if clen > 128 * 1024 * 1024 {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "body too large"));
    }
    let mut body = vec![0u8; clen];
    if clen > 0 {
        reader.read_exact(&mut body)?;
    }
    Ok(HttpRequest { method, path, query, headers, body })
}

fn percent_decode(s: &str) -> String {
    percent_encoding::percent_decode_str(s).decode_utf8_lossy().into_owned()
}

fn json_resp(status: u16, v: &Value) -> Vec<u8> {
    let body = serde_json::to_vec(v).unwrap_or_else(|_| b"{\"error\":\"serialize\"}".to_vec());
    http_raw(status, "application/json; charset=utf-8", &body, &[])
}

fn http_raw(status: u16, content_type: &str, body: &[u8], extra_headers: &[(&str, &str)]) -> Vec<u8> {
    let reason = match status {
        200 => "OK",
        302 => "Found",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        500 => "Internal Server Error",
        _ => "OK",
    };
    let mut hdr = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n",
        status,
        reason,
        content_type,
        body.len()
    );
    for (k, v) in extra_headers {
        hdr.push_str(&format!("{}: {}\r\n", k, v));
    }
    hdr.push_str("\r\n");
    let mut out = hdr.into_bytes();
    out.extend_from_slice(body);
    out
}

fn handle_http(stream: TcpStream, store: Arc<ReviewStore>, token: String, _data_dir: PathBuf) -> std::io::Result<()> {
    let mut writer = stream.try_clone()?;
    stream.set_read_timeout(Some(Duration::from_secs(120))).ok();
    stream.set_write_timeout(Some(Duration::from_secs(120))).ok();
    let req = match parse_http(&stream) {
        Ok(r) => r,
        Err(_) => {
            writer.write_all(&json_resp(400, &json!({"ok": false, "error": "bad http request"})))?;
            return writer.flush();
        }
    };

    // 1. DNS rebinding / Host header protection
    if let Some(host) = req.headers.get("host") {
        let h = host.split(':').next().unwrap_or("").to_ascii_lowercase();
        if h != "127.0.0.1" && h != "localhost" {
            writer.write_all(&json_resp(403, &json!({"ok": false, "error": "invalid Host header"})))?;
            return writer.flush();
        }
    }
    // 2. Origin check for mutating requests
    if req.method == "POST" {
        if let Some(origin) = req.headers.get("origin") {
            let ok = origin.starts_with("http://127.0.0.1:") || origin.starts_with("http://localhost:");
            if !ok {
                writer.write_all(&json_resp(403, &json!({"ok": false, "error": "cross-origin POST rejected"})))?;
                return writer.flush();
            }
        }
    }
    // 3. Token auth (query k or X-Review-Token)
    let given_token = req
        .query
        .get("k")
        .map(|s| s.as_str())
        .or_else(|| req.headers.get("x-review-token").map(|s| s.as_str()))
        .unwrap_or("");
    if given_token != token {
        writer.write_all(&json_resp(
            401,
            &json!({"ok": false, "error": "无效的审阅访问令牌，请从 svn-agent 输出的完整 review_url 链接打开"}),
        ))?;
        return writer.flush();
    }

    let resp = route_request(&req, &store);
    writer.write_all(&resp)?;
    writer.flush()
}

fn route_request(req: &HttpRequest, store: &Arc<ReviewStore>) -> Vec<u8> {
    let trimmed = req.path.trim_end_matches('/');
    let p = if trimmed.is_empty() { "/" } else { trimmed };
    match (req.method.as_str(), p) {
        ("GET", "/") | ("GET", "/index.html") => http_raw(200, "text/html; charset=utf-8", crate::review::UI_HTML.as_bytes(), &[]),
        ("GET", p) if p.starts_with("/r/") => http_raw(200, "text/html; charset=utf-8", crate::review::UI_HTML.as_bytes(), &[]),
        ("GET", "/api/health") => json_resp(200, &json!({"ok": true, "pid": std::process::id()})),
        ("GET", "/api/reviews") => {
            let limit = req.query.get("limit").and_then(|s| s.parse().ok()).unwrap_or(100);
            let st = req.query.get("state").map(|s| s.as_str());
            let items = store.list_reviews(limit, st);
            json_resp(200, &json!({"ok": true, "reviews": items}))
        }
        ("GET", "/api/review") => {
            let id = match req.query.get("id") {
                Some(s) => s.as_str(),
                None => return json_resp(400, &json!({"ok": false, "error": "missing id"})),
            };
            let with_text = req.query.get("text").map(|s| s == "1").unwrap_or(true);
            let file_filter = req.query.get("file").map(|s| s.as_str());
            match store.get_full_review(id, with_text, file_filter) {
                Ok(v) => json_resp(200, &json!({"ok": true, "review": v})),
                Err(e) => json_resp(404, &json!({"ok": false, "error": e})),
            }
        }
        ("POST", "/api/review/patch") => {
            let body: Value = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return json_resp(400, &json!({"ok": false, "error": format!("JSON 解析失败: {}", e)})),
            };
            let id = match body.get("id").and_then(|v| v.as_str()) {
                Some(s) => s.to_string(),
                None => return json_resp(400, &json!({"ok": false, "error": "missing id"})),
            };
            match store.apply_client_patch(&id, &body) {
                Ok(_) => {
                    let full = store.get_full_review(&id, true, None).unwrap_or(json!(null));
                    json_resp(200, &json!({"ok": true, "review": full}))
                }
                Err(e) => json_resp(400, &json!({"ok": false, "error": e})),
            }
        }
        ("POST", "/api/review/dry-run") => {
            let body: Value = serde_json::from_slice(&req.body).unwrap_or(json!({}));
            let id = match body.get("id").and_then(|v| v.as_str()) {
                Some(s) => s.to_string(),
                None => return json_resp(400, &json!({"ok": false, "error": "missing id"})),
            };
            match store.dry_run_review(&id, Some(&body)) {
                Ok(v) => {
                    let full = store.get_full_review(&id, true, None).unwrap_or(json!(null));
                    json_resp(200, &json!({"ok": true, "result": v, "review": full}))
                }
                Err(e) => json_resp(400, &json!({"ok": false, "error": e})),
            }
        }
        ("POST", "/api/review/commit") => {
            let body: Value = serde_json::from_slice(&req.body).unwrap_or(json!({}));
            let id = match body.get("id").and_then(|v| v.as_str()) {
                Some(s) => s.to_string(),
                None => return json_resp(400, &json!({"ok": false, "error": "missing id"})),
            };
            let approve_and_commit = body.get("approve").and_then(|v| v.as_bool()).unwrap_or(true);
            let mut opts = json!({
                "approve_first": approve_and_commit,
                "by": body.get("by").and_then(|v| v.as_str()).unwrap_or("browser-human"),
                "allow_placeholder_message": body.get("allow_placeholder_message").and_then(|v| v.as_bool()).unwrap_or(false),
            });
            opts["patch"] = body.clone();
            match store.commit_review(&id, "browser", &opts) {
                Ok(v) => {
                    let full = store.get_full_review(&id, true, None).unwrap_or(json!(null));
                    json_resp(200, &json!({"ok": true, "result": v, "review": full}))
                }
                Err(e) => {
                    let full = store.get_full_review(&id, true, None).unwrap_or(json!(null));
                    json_resp(200, &json!({"ok": false, "error": e, "review": full}))
                }
            }
        }
        ("POST", "/api/review/create") => {
            let body: Value = serde_json::from_slice(&req.body).unwrap_or(json!({}));
            match crate::review::create_review_tool(&store.engine, &body) {
                Ok(v) => json_resp(200, &json!({"ok": true, "result": v})),
                Err(e) => json_resp(400, &json!({"ok": false, "error": e})),
            }
        }
        _ => json_resp(404, &json!({"ok": false, "error": "not found"})),
    }
}

pub fn review_status_value(data_dir: &Path) -> Value {
    match probe_running_server(data_dir) {
        Some(info) => {
            let store_engine_url = review_base_url(data_dir).unwrap_or_default();
            json!({"running": true, "port": info.port, "pid": info.pid, "url": store_engine_url})
        }
        None => json!({"running": false}),
    }
}

pub fn stop_review_server(data_dir: &Path) -> Value {
    let info = match read_server_info(data_dir) {
        Some(i) => i,
        None => return json!({"stopped": false, "reason": "not running"}),
    };
    if ping_server(&info).is_err() {
        let _ = std::fs::remove_file(server_info_path(data_dir));
        return json!({"stopped": false, "reason": "stale info removed"});
    }
    #[cfg(windows)]
    unsafe {
        unsafe extern "system" {
            fn OpenProcess(dwDesiredAccess: u32, bInheritHandle: i32, dwProcessId: u32) -> *mut std::ffi::c_void;
            fn TerminateProcess(hProcess: *mut std::ffi::c_void, uExitCode: u32) -> i32;
            fn CloseHandle(hObject: *mut std::ffi::c_void) -> i32;
        }
        const PROCESS_TERMINATE: u32 = 0x0001;
        let h = OpenProcess(PROCESS_TERMINATE, 0, info.pid);
        if !h.is_null() {
            TerminateProcess(h, 0);
            CloseHandle(h);
        }
    }
    let _ = std::fs::remove_file(server_info_path(data_dir));
    json!({"stopped": true, "pid": info.pid})
}
