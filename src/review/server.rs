use crate::review::store::ReviewStore;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::time::Duration;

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

pub fn read_server_info(data_dir: &Path) -> Option<ReviewServerInfo> {
    let s = std::fs::read_to_string(data_dir.join("review_server.json")).ok()?;
    serde_json::from_str(&s).ok()
}

/// Open a local `.html` file via ShellExecuteW (Windows) / xdg-open (Linux/macOS). Never starts an HTTP server.
pub fn open_file_in_browser(path: &Path) -> bool {
    // Allow tests, CI and headless automation to suppress launching a desktop browser.
    if std::env::var("SVNAGENT_NO_OPEN")
        .ok()
        .map(|v| {
            let t = v.trim();
            !t.is_empty() && t != "0" && !t.eq_ignore_ascii_case("false")
        })
        .unwrap_or(false)
    {
        return false;
    }
    let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    #[cfg(windows)]
    unsafe {
        let raw_str = canon.to_string_lossy().to_string();
        let clean_path = raw_str.strip_prefix(r"\\?\").unwrap_or(&raw_str).replace('/', "\\");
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
    #[cfg(target_os = "macos")]
    {
        return std::process::Command::new("open")
            .arg(&canon)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .is_ok();
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        return std::process::Command::new("xdg-open")
            .arg(&canon)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .is_ok();
    }
}

pub fn review_status_value(data_dir: &Path) -> Value {
    let has_info = data_dir.join("review_server.json").exists();
    json!({
        "running": false,
        "legacy_info_present": has_info,
        "mode": "html_bundle",
    })
}

/// Legacy cleanup ONLY: gracefully stop any leftover standalone review HTTP server from older versions.
/// Never starts a server, never calls TerminateProcess, never touches embedded host processes.
pub fn stop_review_server(data_dir: &Path) -> Value {
    let info_path = data_dir.join("review_server.json");
    let info = match read_server_info(data_dir) {
        Some(i) => i,
        None => {
            let _ = std::fs::remove_file(&info_path);
            return json!({"stopped": false, "reason": "not running"});
        }
    };
    if info.embedded {
        return json!({"stopped": false, "embedded": true, "reason": "宿主内嵌进程不终止，请重启对应宿主进程"});
    }
    if let Ok(addr) = format!("127.0.0.1:{}", info.port).parse::<std::net::SocketAddr>() {
        if TcpStream::connect_timeout(&addr, Duration::from_millis(400)).is_ok() {
            let _ = TcpStream::connect_timeout(&addr, Duration::from_millis(500)).map(|mut s| {
                let body = "{}";
                let req = format!(
                    "POST /api/shutdown HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nX-Review-Token: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    info.port, info.token, body.len(), body
                );
                let _ = s.set_read_timeout(Some(Duration::from_millis(1200)));
                let _ = s.set_write_timeout(Some(Duration::from_millis(1200)));
                let _ = s.write_all(req.as_bytes());
                let mut resp = String::new();
                let mut reader = BufReader::new(s);
                let _ = reader.read_to_string(&mut resp);
            });
        }
    }
    for _ in 0..30 {
        std::thread::sleep(Duration::from_millis(50));
        if std::fs::read_to_string(&info_path).ok().and_then(|s| serde_json::from_str::<ReviewServerInfo>(&s).ok()).map(|c| c.token != info.token).unwrap_or(true) {
            break;
        }
    }
    if info_path.exists() {
        if let Ok(s) = std::fs::read_to_string(&info_path) {
            if let Ok(cur) = serde_json::from_str::<ReviewServerInfo>(&s) {
                if cur.token == info.token {
                    let _ = std::fs::remove_file(&info_path);
                }
            }
        }
    }
    json!({"stopped": true, "pid": info.pid, "graceful": true})
}

#[allow(dead_code)]
fn _unused_store_type_anchor(_: &ReviewStore) {}
