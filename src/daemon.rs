use crate::engine::SvnEngine;
use crate::tools::{call_tool, tool_specs};
use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const DAEMON_PORT_START: u16 = 47921;
pub const DAEMON_PORT_END: u16 = 47940;

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
pub struct DaemonInfo {
    pub pid: u32,
    pub port: u16,
    pub token: String,
    pub started_at: u64,
    #[serde(default)]
    pub build_id: String,
}

pub fn daemon_build_id() -> String {
    format!("{}:{}", env!("CARGO_PKG_VERSION"), env!("SVNAGENT_CODE_HASH"))
}

fn daemon_info_path(data_dir: &Path) -> PathBuf {
    data_dir.join("daemon.json")
}

fn generate_token() -> String {
    let t = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let pid = std::process::id();
    format!("{:x}{:x}", t, pid)
}

pub fn read_daemon_info(data_dir: &Path) -> Option<DaemonInfo> {
    let s = fs::read_to_string(daemon_info_path(data_dir)).ok()?;
    serde_json::from_str(&s).ok()
}

fn write_daemon_info(data_dir: &Path, info: &DaemonInfo) -> Result<(), String> {
    fs::create_dir_all(data_dir).map_err(|e| e.to_string())?;
    let s = serde_json::to_string_pretty(info).map_err(|e| e.to_string())?;
    let p = daemon_info_path(data_dir);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&p)
            .map_err(|e| e.to_string())?;
        f.write_all(s.as_bytes()).map_err(|e| e.to_string())?;
        return Ok(());
    }
    #[cfg(not(unix))]
    {
        fs::write(p, s).map_err(|e| e.to_string())
    }
}

pub fn try_daemon_request(data_dir: &Path, method: &str, params: &Value, timeout: Duration) -> Result<Value, String> {
    let info = read_daemon_info(data_dir).ok_or("no daemon.json")?;
    if info.build_id != daemon_build_id() {
        return Err("daemon build_id mismatch (stale daemon process); falling back to in-process execution".into());
    }
    let addr: std::net::SocketAddr = format!("127.0.0.1:{}", info.port).parse().map_err(|e| format!("addr: {:?}", e))?;
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(800))
        .map_err(|e| format!("connect failed: {}", e))?;
    stream.set_read_timeout(Some(timeout)).ok();
    stream.set_write_timeout(Some(timeout)).ok();
    let req = json!({
        "id": 1,
        "token": info.token,
        "method": method,
        "params": params,
    });
    let mut line = serde_json::to_string(&req).map_err(|e| e.to_string())?;
    line.push('\n');
    stream.write_all(line.as_bytes()).map_err(|e| format!("write failed: {}", e))?;
    stream.flush().ok();

    let mut reader = BufReader::with_capacity(64 * 1024, stream);
    let mut resp_line = String::new();
    reader.read_line(&mut resp_line).map_err(|e| format!("read failed: {}", e))?;
    if resp_line.is_empty() {
        return Err("daemon closed connection without response".into());
    }
    let v: Value = serde_json::from_str(&resp_line).map_err(|e| format!("bad daemon response json: {}", e))?;
    if let Some(err) = v.get("error") {
        let msg = err.get("message").and_then(|m| m.as_str()).unwrap_or("daemon error");
        return Err(msg.to_string());
    }
    Ok(v.get("result").cloned().unwrap_or(Value::Null))
}

pub fn try_daemon_tool(data_dir: &Path, tool_name: &str, args: &Value, timeout: Duration) -> Result<Value, String> {
    try_daemon_request(data_dir, "tool", &json!({"name": tool_name, "args": args}), timeout)
}

pub fn is_daemon_running(data_dir: &Path) -> bool {
    try_daemon_request(data_dir, "ping", &json!({}), Duration::from_secs(2)).is_ok()
}

pub fn stop_daemon(data_dir: &Path) -> Result<Value, String> {
    if !is_daemon_running(data_dir) {
        return Ok(json!({"stopped": false, "reason": "not running"}));
    }
    let r = try_daemon_request(data_dir, "shutdown", &json!({}), Duration::from_secs(3))?;
    Ok(json!({"stopped": true, "detail": r}))
}

pub fn daemon_status(data_dir: &Path) -> Value {
    match try_daemon_request(data_dir, "status", &json!({}), Duration::from_secs(3)) {
        Ok(v) => json!({"running": true, "status": v}),
        Err(e) => json!({"running": false, "reason": e}),
    }
}

pub fn ensure_daemon_running(repo_root: Option<&str>, data_dir: &Path) -> bool {
    if is_daemon_running(data_dir) {
        return true;
    }
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(_) => return false,
    };
    #[cfg(windows)]
    {
        if spawn_detached_no_inherit(&exe, repo_root, data_dir) {
            for _ in 0..80 {
                thread::sleep(Duration::from_millis(100));
                if is_daemon_running(data_dir) {
                    return true;
                }
            }
        }
        return false;
    }
    #[cfg(not(windows))]
    {
    let _ = fs::create_dir_all(data_dir);
    let abs_data_dir = if data_dir.is_absolute() {
        data_dir.to_path_buf()
    } else {
        std::env::current_dir().map(|cwd| cwd.join(data_dir)).unwrap_or_else(|_| data_dir.to_path_buf())
    };
    let mut cmd = Command::new(exe);
    cmd.arg("daemon").arg("run");
    if let Some(rr) = repo_root {
        cmd.arg("--repo-root").arg(rr);
    }
    cmd.arg("--data-dir").arg(&abs_data_dir);
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    cmd.current_dir("/");
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe extern "C" {
            fn setsid() -> i32;
        }
        unsafe {
            cmd.pre_exec(|| {
                if setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    if cmd.spawn().is_err() {
        return false;
    }
    for _ in 0..80 {
        thread::sleep(Duration::from_millis(100));
        if is_daemon_running(data_dir) {
            return true;
        }
    }
    false
    }
}

#[cfg(windows)]
fn spawn_detached_no_inherit(exe: &Path, repo_root: Option<&str>, data_dir: &Path) -> bool {
    #[repr(C)]
    struct StartupInfoW {
        cb: u32,
        lpReserved: *mut u16,
        lpDesktop: *mut u16,
        lpTitle: *mut u16,
        dwX: u32, dwY: u32, dwXSize: u32, dwYSize: u32,
        dwXCountChars: u32, dwYCountChars: u32, dwFillAttribute: u32,
        dwFlags: u32, wShowWindow: u16, cbReserved2: u16,
        lpReserved2: *mut u8, hStdInput: *mut std::ffi::c_void,
        hStdOutput: *mut std::ffi::c_void, hStdError: *mut std::ffi::c_void,
    }
    #[repr(C)]
    struct ProcessInformation {
        hProcess: *mut std::ffi::c_void,
        hThread: *mut std::ffi::c_void,
        dwProcessId: u32,
        dwThreadId: u32,
    }
    unsafe extern "system" {
        fn CreateProcessW(
            lpApplicationName: *const u16,
            lpCommandLine: *mut u16,
            lpProcessAttributes: *mut std::ffi::c_void,
            lpThreadAttributes: *mut std::ffi::c_void,
            bInheritHandles: i32,
            dwCreationFlags: u32,
            lpEnvironment: *mut std::ffi::c_void,
            lpCurrentDirectory: *const u16,
            lpStartupInfo: *mut StartupInfoW,
            lpProcessInformation: *mut ProcessInformation,
        ) -> i32;
        fn CloseHandle(hObject: *mut std::ffi::c_void) -> i32;
    }

    let mut args = vec![format!("\"{}\" daemon run", exe.display()), "--data-dir".into(), format!("\"{}\"", data_dir.display())];
    if let Some(rr) = repo_root {
        args.push("--repo-root".into());
        args.push(format!("\"{}\"", rr));
    }
    let cmdline = args.join(" ") + " ";
    let mut wide_cmd: Vec<u16> = cmdline.encode_utf16().chain(std::iter::once(0)).collect();
    let mut si: StartupInfoW = unsafe { std::mem::zeroed() };
    si.cb = std::mem::size_of::<StartupInfoW>() as u32;
    // STARTF_USESHOWWINDOW = 0x1, wShowWindow = SW_HIDE = 0
    si.dwFlags = 0x1;
    si.wShowWindow = 0;
    let mut pi: ProcessInformation = unsafe { std::mem::zeroed() };
    const CREATE_NO_WINDOW: u32 = 0x08000000;
    const DETACHED_PROCESS: u32 = 0x00000008;
    let ok = unsafe {
        CreateProcessW(
            std::ptr::null(),
            wide_cmd.as_mut_ptr(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            0, // bInheritHandles = FALSE! Never inherit caller's stdout/stderr pipes!
            CREATE_NO_WINDOW | DETACHED_PROCESS,
            std::ptr::null_mut(),
            std::ptr::null(),
            &mut si,
            &mut pi,
        )
    };
    if ok != 0 {
        unsafe {
            CloseHandle(pi.hProcess);
            CloseHandle(pi.hThread);
        }
        true
    } else {
        false
    }
}

pub fn run_daemon(repo_root: Option<String>, data_dir: PathBuf) -> Result<(), String> {
    if is_daemon_running(&data_dir) {
        return Err("daemon already running for this data_dir".into());
    }
    let listener = {
        let mut bound = None;
        for p in DAEMON_PORT_START..=DAEMON_PORT_END {
            match TcpListener::bind(("127.0.0.1", p)) {
                Ok(l) => {
                    bound = Some(l);
                    break;
                }
                Err(_) => continue,
            }
        }
        bound.ok_or_else(|| format!("no free port in {}..={}", DAEMON_PORT_START, DAEMON_PORT_END))?
    };
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();

    let engine = SvnEngine::new(repo_root, Some(data_dir.clone()))?;
    {
        let eng_bg = engine.clone();
        thread::spawn(move || {
            eng_bg.scan_local_wcs(&[]);
        });
    }
    // Do NOT auto-spawn review HTTP server on daemon startup; self-contained HTML bundles work offline without it.

    let token = generate_token();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let info = DaemonInfo { pid: std::process::id(), port, token: token.clone(), started_at: now, build_id: daemon_build_id() };
    write_daemon_info(&data_dir, &info)?;

    // Do NOT block startup on head_rev(repo_root): repo root may be authz-restricted or unreachable on some branches.
    let _ = &engine;

    let running = Arc::new(Mutex::new(true));
    for stream in listener.incoming() {
        {
            let r = running.lock().unwrap();
            if !*r {
                break;
            }
        }
        match stream {
            Ok(s) => {
                let eng = engine.clone();
                let tok = token.clone();
                let run_flag = running.clone();
                let dd = data_dir.clone();
                thread::spawn(move || {
                    let _ = handle_conn(s, eng, tok, run_flag, dd);
                });
            }
            Err(_) => continue,
        }
    }
    if let Some(cur) = read_daemon_info(&data_dir) {
        if cur.pid == std::process::id() {
            let _ = fs::remove_file(daemon_info_path(&data_dir));
        }
    }
    Ok(())
}

fn handle_conn(stream: TcpStream, engine: Arc<SvnEngine>, token: String, running: Arc<Mutex<bool>>, _dd: PathBuf) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(300))).ok();
    stream.set_write_timeout(Some(Duration::from_secs(120))).ok();
    let mut reader = BufReader::with_capacity(64 * 1024, stream.try_clone()?);
    let mut writer = stream;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            return Ok(());
        }
        let req: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                let resp = json!({"id": null, "error": {"code": -32700, "message": format!("parse error: {}", e)}});
                writeln!(writer, "{}", resp)?;
                writer.flush()?;
                continue;
            }
        };
        let id = req.get("id").cloned().unwrap_or(Value::Null);
        let req_token = req.get("token").and_then(|t| t.as_str()).unwrap_or("");
        if req_token != token {
            let resp = json!({"id": id, "error": {"code": -32001, "message": "unauthorized token"}});
            writeln!(writer, "{}", resp)?;
            writer.flush()?;
            return Ok(());
        }
        let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");
        let params = req.get("params").cloned().unwrap_or(json!({}));

        let result: Result<Value, String> = match method {
            "ping" => Ok(json!({"pong": true, "build_id": daemon_build_id()})),
            "status" => Ok(json!({
                "pid": std::process::id(),
                "repo_root": engine.repo_root,
                "head_rev": engine.head_rev(false).ok(),
                "stats": engine.stats_snapshot(),
            })),
            "shutdown" => {
                *running.lock().unwrap() = false;
                Ok(json!({"bye": true}))
            }
            "tool" => {
                let tname = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let args = params.get("args").cloned().unwrap_or(json!({}));
                let inner = crate::tools::dispatch_tool_name(tname, &args);
                call_tool(&engine, inner, &args)
            }
            "call" => {
                let inner = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let args = params.get("args").cloned().unwrap_or(json!({}));
                call_tool(&engine, inner, &args)
            }
            "tools" => Ok(tool_specs()),
            _ => Err(format!("unknown daemon method '{}'", method)),
        };

        let resp = match result {
            Ok(v) => json!({"id": id, "result": v}),
            Err(e) => json!({"id": id, "error": {"code": -32000, "message": e}}),
        };
        let mut out = serde_json::to_string(&resp)?;
        out.push('\n');
        writer.write_all(out.as_bytes())?;
        writer.flush()?;

        if method == "shutdown" {
            return Ok(());
        }
    }
}
