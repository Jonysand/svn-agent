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
    #[serde(default)]
    pub build_id: String,
    #[serde(default)]
    pub embedded: bool,
}

pub fn current_build_id() -> &'static str {
    // Use full source-code hash computed in build.rs so ANY Rust/C++/UI change invalidates stale servers.
    static BID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    BID.get_or_init(|| format!("{}-{}", env!("CARGO_PKG_VERSION"), env!("SVNAGENT_CODE_HASH"))).as_str()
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

fn persistent_server_token(data_dir: &Path, fallback_prev: Option<String>) -> String {
    let token_path = data_dir.join("review_server.token");
    if let Ok(s) = std::fs::read_to_string(&token_path) {
        let t = s.trim().to_string();
        if t.len() >= 16 && t.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return t;
        }
    }
    let candidate = fallback_prev
        .filter(|t| t.len() >= 16 && t.bytes().all(|b| b.is_ascii_alphanumeric()))
        .unwrap_or_else(|| gen_random_hex(16));
    let _ = std::fs::create_dir_all(data_dir);
    let _ = std::fs::write(&token_path, &candidate);
    candidate
}

fn seed_persistent_server_token(data_dir: &Path) {
    let token_path = data_dir.join("review_server.token");
    if let Ok(s) = std::fs::read_to_string(&token_path) {
        let t = s.trim();
        if t.len() >= 16 && t.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return;
        }
    }
    if let Some(info) = read_server_info(data_dir) {
        let t = info.token;
        if t.len() >= 16 && t.bytes().all(|b| b.is_ascii_alphanumeric()) {
            let _ = std::fs::write(&token_path, &t);
        }
    }
}

fn remove_server_info_if_ours(data_dir: &Path) {
    if let Some(cur) = read_server_info(data_dir) {
        if cur.pid == std::process::id() {
            let _ = std::fs::remove_file(server_info_path(data_dir));
        }
    }
}

pub fn review_base_url(data_dir: &Path) -> Option<String> {
    probe_running_server(data_dir)
        .or_else(|| ensure_review_server(data_dir).ok())
        .map(|info| format!("http://127.0.0.1:{}?k={}", info.port, info.token))
}

pub fn review_page_url(data_dir: &Path, id: &str) -> String {
    match probe_running_server(data_dir).or_else(|| ensure_review_server(data_dir).ok()) {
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

/// Open a local file (e.g. a self-contained `.html` review bundle) with the OS default handler.
pub fn open_file_in_browser(path: &Path) -> bool {
    let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let raw_str = canon.to_string_lossy().to_string();
    // Strip Windows verbatim prefix \\?\ so ShellExecuteW receives a normal drive-letter path.
    let clean_path = raw_str.strip_prefix(r"\\?\").unwrap_or(&raw_str).replace('/', "\\");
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
        let file: Vec<u16> = std::ffi::OsStr::new(&clean_path).encode_wide().chain(std::iter::once(0)).collect();
        let r = ShellExecuteW(std::ptr::null_mut(), op.as_ptr(), file.as_ptr(), std::ptr::null(), std::ptr::null(), 5);
        return (r as usize) > 32;
    }
    #[cfg(not(windows))]
    {
        let path_str = clean_path.replace('\\', "/");
        let url = format!("file://{}", path_str);
        std::process::Command::new("xdg-open").arg(url).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().is_ok()
    }
}

/// Ensure a review HTTP server is running. If embedded mode, spawns an embedded background thread in current process.
/// Otherwise tries an existing healthy server; if none responds, spawns detached `svn-agent review server`.
pub fn ensure_review_server(data_dir: &Path) -> Result<ReviewServerInfo, String> {
    if let Some(info) = probe_running_server(data_dir) {
        return Ok(info);
    }
    seed_persistent_server_token(data_dir);
    retire_stale_standalone_server(data_dir);
    spawn_review_server_detached(data_dir)?;
    for _ in 0..60 {
        std::thread::sleep(Duration::from_millis(100));
        if let Some(info) = probe_running_server(data_dir) {
            return Ok(info);
        }
    }
    Err("审阅服务启动超时".into())
}

/// If review_server.json points at an older-build STANDALONE server (`embedded == false`),
/// gracefully shut it down via authenticated HTTP and wait for its port to be released so the
/// replacement server can re-bind the SAME port (keeping old `http://...?k=<token>` links valid).
/// NEVER touches embedded servers or any PID via TerminateProcess.
fn retire_stale_standalone_server(data_dir: &Path) {
    let info = match read_server_info(data_dir) {
        Some(i) => i,
        None => return,
    };
    if info.embedded || info.build_id == current_build_id() {
        return;
    }
    let addr_str = format!("127.0.0.1:{}", info.port);
    let addr: std::net::SocketAddr = match addr_str.parse() {
        Ok(a) => a,
        Err(_) => return,
    };
    let alive = TcpStream::connect_timeout(&addr, Duration::from_millis(250)).is_ok();
    if !alive {
        if read_server_info(data_dir).map(|c| c.pid == info.pid && c.token == info.token).unwrap_or(false) {
            let _ = std::fs::remove_file(server_info_path(data_dir));
        }
        return;
    }
    // Only attempt graceful shutdown if it responds to OUR token's health check (i.e. it is an svn-agent review server).
    if ping_server(&info, None).is_ok() {
        let _ = TcpStream::connect_timeout(&addr, Duration::from_millis(500)).map(|mut s| {
            let body = "{}";
            let req = format!(
                "POST /api/shutdown HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nX-Review-Token: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                info.port, info.token, body.len(), body
            );
            let _ = s.set_read_timeout(Some(Duration::from_millis(800)));
            let _ = s.set_write_timeout(Some(Duration::from_millis(800)));
            let _ = s.write_all(req.as_bytes());
        });
    } else {
        return;
    }
    // Remove the stale registration so the exiting server and the new server do not deadlock on coalesce.
    // serve_loop_with_shutdown in the old process also exits when review_server.json disappears.
    if read_server_info(data_dir).map(|c| c.pid == info.pid && c.token == info.token).unwrap_or(false) {
        let _ = std::fs::remove_file(server_info_path(data_dir));
    }
    for _ in 0..50 {
        if TcpStream::connect_timeout(&addr, Duration::from_millis(100)).is_err() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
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
    let cur_bid = current_build_id();
    if info.embedded || info.build_id != cur_bid {
        return None;
    }
    if ping_server(&info, if info.build_id.is_empty() { None } else { Some(cur_bid) }).is_ok() {
        Some(info)
    } else {
        if info.build_id == cur_bid || info.build_id.is_empty() {
            // Only remove info file if it still points to this exact PID/port
            if read_server_info(data_dir).map(|c| c.pid == info.pid && c.port == info.port).unwrap_or(false) {
                let _ = std::fs::remove_file(server_info_path(data_dir));
            }
        }
        None
    }
}

fn ping_server(info: &ReviewServerInfo, expected_build: Option<&str>) -> Result<(), String> {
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
    let mut reader = BufReader::with_capacity(16 * 1024, s);
    reader.read_to_string(&mut buf).map_err(|e| e.to_string())?;
    if buf.starts_with("HTTP/1.1 200") || buf.starts_with("HTTP/1.0 200") {
        if let Some(bid) = expected_build {
            if !buf.contains(bid) {
                return Err("server build mismatch".into());
            }
        }
        Ok(())
    } else {
        Err("bad status".into())
    }
}

/// Legacy in-process embedded server (kept for API compatibility only).
/// Never used by default by MCP/daemon; does NOT write `review_server.json` pointing to host PID.
pub fn start_embedded_server(engine: Arc<SvnEngine>, data_dir: &Path) -> Result<ReviewServerInfo, String> {
    run_http_listener_embedded(engine, data_dir, None)
}

pub fn run_standalone_server(engine: Arc<SvnEngine>, data_dir: &Path, preferred_port: Option<u16>) -> Result<(), String> {
    run_http_listener_blocking(engine, data_dir, preferred_port)
}

fn run_http_listener_embedded(engine: Arc<SvnEngine>, data_dir: &Path, preferred_port: Option<u16>) -> Result<ReviewServerInfo, String> {
    let (listener, port) = bind_listener(data_dir, preferred_port)?;
    let token = gen_random_hex(16);
    let info = ReviewServerInfo {
        pid: std::process::id(),
        port,
        token: token.clone(),
        started_at: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
        build_id: current_build_id().to_string(),
        embedded: true,
    };
    let _ = data_dir;
    let dd = data_dir.to_path_buf();
    let eng = engine.clone();
    std::thread::spawn(move || {
        serve_loop(listener, eng, dd, token);
    });
    Ok(info)
}

fn run_http_listener_blocking(engine: Arc<SvnEngine>, data_dir: &Path, preferred_port: Option<u16>) -> Result<(), String> {
    // Coalesce concurrent spawns: if a healthy standalone server of this exact build is already registered
    // for this data_dir, exit quietly instead of competing for ports or overwriting review_server.json.
    if let Some(existing) = probe_running_server(data_dir) {
        let _ = existing;
        return Ok(());
    }
    // Reuse the previous server's token (if valid) so already-issued http://127.0.0.1:<port>/r/...?k=... links
    // continue to work after an automatic version upgrade.
    seed_persistent_server_token(data_dir);
    let prev_token = read_server_info(data_dir)
        .map(|i| i.token)
        .filter(|t| t.len() >= 16 && t.bytes().all(|b| b.is_ascii_alphanumeric()));
    // If an old server is still occupying our preferred port during upgrade, ask it to exit gracefully first.
    retire_stale_standalone_server(data_dir);
    // Prefer a port outside REVIEW_PORT_START..END if an older/embedded server is still listening on 47960
    // so we don't even contend for ports. bind_listener already skips occupied ports.
    let (listener, port) = bind_listener(data_dir, preferred_port)?;
    let token = persistent_server_token(data_dir, prev_token);
    let info = ReviewServerInfo {
        pid: std::process::id(),
        port,
        token: token.clone(),
        started_at: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
        build_id: current_build_id().to_string(),
        embedded: false,
    };
    write_server_info(data_dir, &info)?;
    let dd = data_dir.to_path_buf();
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let shutdown_slot: Arc<Mutex<Option<std::sync::mpsc::Sender<()>>>> = Arc::new(Mutex::new(Some(tx)));
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        serve_loop_with_shutdown(listener, engine, dd.clone(), token, shutdown_slot);
    }));
    let _ = rx;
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
    serve_loop_with_shutdown(listener, engine, data_dir, token, Arc::new(Mutex::new(None)));
}

fn serve_loop_with_shutdown(
    listener: TcpListener,
    engine: Arc<SvnEngine>,
    data_dir: PathBuf,
    token: String,
    shutdown_tx: Arc<Mutex<Option<std::sync::mpsc::Sender<()>>>>,
) {
    let _ = listener.set_nonblocking(true);
    let store = Arc::new(ReviewStore::new(engine));
    let mut last_checked = std::time::Instant::now();
    let running = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let info_token = token.clone();
    loop {
        if !running.load(std::sync::atomic::Ordering::Relaxed) {
            break;
        }
        if last_checked.elapsed() > Duration::from_millis(200) {
            last_checked = std::time::Instant::now();
            // For standalone processes: exit only if review_server.json explicitly points to another
            // standalone token (i.e. another server replaced us). Ignore missing/legacy embedded entries.
            if info_token == token {
                if let Ok(cur) = std::fs::read_to_string(server_info_path(&data_dir)) {
                    if let Ok(parsed) = serde_json::from_str::<ReviewServerInfo>(&cur) {
                        if !parsed.embedded && parsed.token != token {
                            break;
                        }
                    } else {
                        break;
                    }
                } else {
                    break;
                }
            }
        }
        match listener.accept() {
            Ok((s, _)) => {
                // On Windows, accepted sockets inherit the non-blocking flag of the listening socket.
                // Restore blocking mode (with timeouts set in handle_http) for BufReader I/O.
                let _ = s.set_nonblocking(false);
                let st = store.clone();
                let tok = token.clone();
                let dd = data_dir.clone();
                let running_c = running.clone();
                let shutdown_c = shutdown_tx.clone();
                std::thread::spawn(move || {
                    let _ = handle_http(s, st, tok, dd, running_c, shutdown_c);
                });
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(10));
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

fn handle_http(
    stream: TcpStream,
    store: Arc<ReviewStore>,
    token: String,
    _data_dir: PathBuf,
    running: Arc<std::sync::atomic::AtomicBool>,
    _shutdown_tx: Arc<Mutex<Option<std::sync::mpsc::Sender<()>>>>,
) -> std::io::Result<()> {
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

    let resp = route_request(&req, &store, &running);
    writer.write_all(&resp)?;
    writer.flush()
}

fn ensure_bundle_file_for_serving(store: &ReviewStore, id: &str) -> Result<Vec<u8>, String> {
    let meta = store.get_meta(id)?;
    let existing = meta
        .get("bundle_file_path")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from);
    if let Some(p) = &existing {
        if p.is_file() {
            if let Ok(html) = std::fs::read_to_string(p) {
                if let Ok(payload) = crate::review::bundle::extract_json_from_html(&html) {
                    let same_fp = payload
                        .get("review")
                        .and_then(|r| r.get("approved_fingerprint"))
                        .cloned()
                        .unwrap_or(Value::Null)
                        == meta.get("approved_fingerprint").cloned().unwrap_or(Value::Null);
                    let same_rev = payload.get("review").and_then(|r| r.get("iteration")).and_then(|v| v.as_i64())
                        == meta.get("iteration").and_then(|v| v.as_i64());
                    let same_state = payload.get("review").and_then(|r| r.get("state")).and_then(|v| v.as_str())
                        == meta.get("state").and_then(|v| v.as_str());
                    let same_sha = payload.get("content_sha256").and_then(|v| v.as_str())
                        == Some(crate::review::bundle::compute_content_sha256(&meta).as_str());
                    if same_fp && same_rev && same_state && same_sha {
                        return Ok(html.into_bytes());
                    }
                }
            }
        }
    }
    let mut meta_for_path = meta.clone();
    if existing.is_none() {
        meta_for_path["bundle_file_path"] = Value::Null;
    }
    let target = crate::review::bundle::default_html_path(store, &meta_for_path);
    crate::review::bundle::export_review_bundle_html(store, id, Some(&target))?;
    let mut m2 = store.get_meta(id)?;
    m2["bundle_file_path"] = serde_json::json!(target.to_string_lossy());
    let _ = store.save_meta(&m2);
    std::fs::read(&target).map_err(|e| format!("读取审阅 HTML 失败: {}", e))
}

fn route_request(req: &HttpRequest, store: &Arc<ReviewStore>, running: &Arc<std::sync::atomic::AtomicBool>) -> Vec<u8> {
    let trimmed = req.path.trim_end_matches('/');
    let p = if trimmed.is_empty() { "/" } else { trimmed };
    match (req.method.as_str(), p) {
        ("GET", "/") | ("GET", "/index.html") => http_raw(200, "text/html; charset=utf-8", crate::review::ui_html().as_bytes(), &[]),
        ("GET", p) if p.starts_with("/r/") => {
            let id = percent_decode(p.trim_start_matches("/r/"));
            let want_workbench = req.query.get("workbench").map(|s| s == "1" || s == "true").unwrap_or(false);
            if want_workbench {
                return http_raw(200, "text/html; charset=utf-8", crate::review::ui_html().as_bytes(), &[]);
            }
            // Serve the exact same self-contained simplified-diff HTML bundle as the on-disk .html file,
            // so opening an http:// link never shows the pre-simplification review workbench.
            if id.is_empty() || id.contains('/') || id.contains('\\') {
                return json_resp(400, &json!({"ok": false, "error": "invalid review id"}));
            }
            match ensure_bundle_file_for_serving(store, &id) {
                Ok(bytes) => http_raw(200, "text/html; charset=utf-8", &bytes, &[]),
                Err(e) => http_raw(404, "text/html; charset=utf-8", format!("<meta charset=\"utf-8\"><h3>审阅单无法导出</h3><p>{}</p>", e.replace('<', "&lt;")).as_bytes(), &[]),
            }
        }
        ("GET", "/api/health") => json_resp(200, &json!({
            "ok": true, "pid": std::process::id(), "build_id": current_build_id(),
        })),
        ("POST", "/api/shutdown") => {
            running.store(false, std::sync::atomic::Ordering::Relaxed);
            json_resp(200, &json!({"ok": true, "stopping": true}))
        }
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
    // Never terminate host processes. Only send graceful authenticated shutdown if this server
    // explicitly registered itself as a standalone server (`embedded == false`).
    if info.embedded {
        return json!({"stopped": false, "embedded": true, "reason": "服务内嵌于宿主进程（不会终止宿主进程），下次拉起独立审阅服务即可"});
    }
    if ping_server(&info, None).is_err() {
        if read_server_info(data_dir).map(|c| c.token == info.token).unwrap_or(false) {
            let _ = std::fs::remove_file(server_info_path(data_dir));
        }
        return json!({"stopped": false, "reason": "stale info removed"});
    }
    let addr = format!("127.0.0.1:{}", info.port);
    let shutdown_sent = TcpStream::connect_timeout(&addr.parse().unwrap(), Duration::from_millis(500)).map(|mut s| {
        let body = "{}";
        let req = format!(
            "POST /api/shutdown HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nX-Review-Token: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            info.port, info.token, body.len(), body
        );
        let _ = s.set_read_timeout(Some(Duration::from_millis(1500)));
        let _ = s.write_all(req.as_bytes());
        let mut resp = String::new();
        let mut reader = BufReader::new(s);
        let _ = reader.read_to_string(&mut resp);
        resp.contains("200")
    }).unwrap_or(false);
    if shutdown_sent {
        for _ in 0..30 {
            std::thread::sleep(Duration::from_millis(50));
            if read_server_info(data_dir).map(|c| c.token != info.token).unwrap_or(true) {
                break;
            }
        }
        if read_server_info(data_dir).map(|c| c.token == info.token).unwrap_or(false) {
            let _ = std::fs::remove_file(server_info_path(data_dir));
        }
        return json!({"stopped": true, "pid": info.pid, "graceful": true});
    }
    json!({"stopped": false, "reason": "shutdown request failed (host process left untouched)"})
}
