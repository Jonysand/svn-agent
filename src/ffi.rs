#![allow(non_camel_case_types, non_snake_case, dead_code)]

use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_void};
use std::sync::Once;
use std::path::PathBuf;

extern "C" {
    fn shim_init();
    fn shim_canonicalize_uri(uri: *const c_char) -> *mut c_char;
    fn shim_context_create(
        config_dir: *const c_char,
        username: *const c_char,
        password: *const c_char,
        non_interactive: c_int,
        trust_all_certs: c_int,
        err_out: *mut *mut c_char,
    ) -> *mut c_void;
    fn shim_context_free(ctx: *mut c_void);
    fn shim_session_open(ctx: *mut c_void, url: *const c_char, err_out: *mut *mut c_char) -> *mut c_void;
    fn shim_session_free(sess: *mut c_void);
    fn shim_session_reparent(sess: *mut c_void, url: *const c_char, err_out: *mut *mut c_char) -> c_int;
    fn shim_session_get_url(sess: *mut c_void, err_out: *mut *mut c_char) -> *mut c_char;
    fn shim_get_latest_rev(sess: *mut c_void, err_out: *mut *mut c_char) -> i64;
    fn shim_get_repos_root(sess: *mut c_void, err_out: *mut *mut c_char) -> *mut c_char;
    fn shim_get_dir(sess: *mut c_void, path: *const c_char, rev: i64, err_out: *mut *mut c_char) -> *mut c_char;
    fn shim_get_dir_fast(sess: *mut c_void, path: *const c_char, rev: i64, err_out: *mut *mut c_char) -> *mut c_char;
    fn shim_get_file_raw(
        sess: *mut c_void,
        path: *const c_char,
        rev: i64,
        out_len: *mut usize,
        committed_rev_out: *mut i64,
        err_out: *mut *mut c_char,
    ) -> *mut c_char;
    fn shim_ra_stream_files(
        sess: *mut c_void,
        target_rev: i64,
        exclude_dirs_csv: *const c_char,
        max_decode_size: i64,
        cb: extern "C" fn(*const c_char, *const std::os::raw::c_char, usize, i64, *mut c_void) -> c_int,
        cb_baton: *mut c_void,
        err_out: *mut *mut c_char,
    ) -> *mut c_char;
    fn shim_stat(sess: *mut c_void, path: *const c_char, rev: i64, err_out: *mut *mut c_char) -> *mut c_char;
    fn shim_get_file(
        sess: *mut c_void,
        path: *const c_char,
        rev: i64,
        out_len: *mut usize,
        meta_out: *mut *mut c_char,
        err_out: *mut *mut c_char,
    ) -> *mut c_char;
    fn shim_free(ptr: *mut c_void);
    fn shim_normalize_eol_to_repo_form(
        data: *const c_char,
        len: usize,
        eol_style_value: *const c_char,
        repair: c_int,
        out_len: *mut usize,
        err_out: *mut *mut c_char,
    ) -> *mut c_char;
    fn shim_log(
        sess: *mut c_void,
        path: *const c_char,
        start_rev: i64,
        end_rev: i64,
        limit: c_int,
        discover_paths: c_int,
        message_only: c_int,
        err_out: *mut *mut c_char,
    ) -> *mut c_char;
    fn shim_rev_prop_get(
        sess: *mut c_void,
        rev: i64,
        name: *const c_char,
        out_len: *mut usize,
        found_out: *mut c_int,
        err_out: *mut *mut c_char,
    ) -> *mut c_char;
    fn shim_rev_prop_set(
        sess: *mut c_void,
        rev: i64,
        name: *const c_char,
        value_data: *const c_char,
        value_len: usize,
        has_old: c_int,
        old_data: *const c_char,
        old_len: usize,
        err_out: *mut *mut c_char,
    ) -> c_int;
    fn shim_dated_rev(sess: *mut c_void, epoch_micros: i64, err_out: *mut *mut c_char) -> *mut c_char;
    fn shim_proplist(sess: *mut c_void, path: *const c_char, rev: i64, err_out: *mut *mut c_char) -> *mut c_char;
    fn shim_file_fingerprint(sess: *mut c_void, path: *const c_char, rev: i64, err_out: *mut *mut c_char) -> *mut c_char;
    fn shim_diff_urls(
        ctx: *mut c_void,
        url1: *const c_char,
        rev1: i64,
        url2: *const c_char,
        rev2: i64,
        depth: c_int,
        git_format: c_int,
        ignore_props: c_int,
        ignore_ancestry: c_int,
        err_out: *mut *mut c_char,
    ) -> *mut c_char;
    fn shim_diff_summarize(
        ctx: *mut c_void,
        url1: *const c_char,
        rev1: i64,
        url2: *const c_char,
        rev2: i64,
        depth: c_int,
        ignore_ancestry: c_int,
        timeout_ms: c_int,
        err_out: *mut *mut c_char,
    ) -> *mut c_char;
    fn shim_diff_change(ctx: *mut c_void, url: *const c_char, rev: i64, depth: c_int, git_format: c_int, err_out: *mut *mut c_char) -> *mut c_char;
    fn shim_merge3(
        base_data: *const c_char,
        base_len: usize,
        local_data: *const c_char,
        local_len: usize,
        their_data: *const c_char,
        their_len: usize,
        ignore_ws: c_int,
        out_conflicts: *mut c_int,
        out_len: *mut usize,
        err_out: *mut *mut c_char,
    ) -> *mut c_char;
    fn shim_diff_strings(
        a_data: *const c_char,
        a_len: usize,
        b_data: *const c_char,
        b_len: usize,
        label_a: *const c_char,
        label_b: *const c_char,
        err_out: *mut *mut c_char,
    ) -> *mut c_char;
    fn shim_blame(ctx: *mut c_void, url: *const c_char, peg_rev: i64, start_rev: i64, end_rev: i64, err_out: *mut *mut c_char) -> *mut c_char;
    fn shim_mergeinfo_get(sess: *mut c_void, path: *const c_char, rev: i64, err_out: *mut *mut c_char) -> *mut c_char;
    fn shim_mergeinfo_log(ctx: *mut c_void, src_url: *const c_char, tgt_url: *const c_char, finding_merged: c_int, limit: c_int, err_out: *mut *mut c_char) -> *mut c_char;
    fn shim_commit_ops(
        sess: *mut c_void,
        log_msg: *const c_char,
        n_ops: c_int,
        op_kinds: *const c_int,
        paths: *const *const c_char,
        data_ptrs: *const *const c_char,
        data_lens: *const usize,
        base_revs: *const i64,
        src_urls: *const *const c_char,
        src_revs: *const i64,
        prop_names: *const *const c_char,
        prop_vals: *const *const c_char,
        dry_run: c_int,
        err_out: *mut *mut c_char,
    ) -> *mut c_char;
    fn shim_wc_checkout(ctx: *mut c_void, url: *const c_char, local_abs_path: *const c_char, depth: c_int, rev: i64, err_out: *mut *mut c_char) -> *mut c_char;
    fn shim_wc_update(ctx: *mut c_void, paths: *const *const c_char, n_paths: c_int, depth: c_int, sticky_depth: c_int, make_parents: c_int, rev: i64, err_out: *mut *mut c_char) -> *mut c_char;
    fn shim_wc_merge_ranges(ctx: *mut c_void, src_url: *const c_char, ranges_pairs: *const i64, n_pairs: c_int, target_wcpath: *const c_char, depth: c_int, dry_run: c_int, ignore_mergeinfo: c_int, err_out: *mut *mut c_char) -> *mut c_char;
    fn shim_wc_status(ctx: *mut c_void, path: *const c_char, depth: c_int, err_out: *mut *mut c_char) -> *mut c_char;
    fn shim_wc_commit(ctx: *mut c_void, paths: *const *const c_char, n_paths: c_int, log_msg: *const c_char, depth: c_int, err_out: *mut *mut c_char) -> *mut c_char;
}

pub fn init_svn_env() {
    static INIT: Once = Once::new();
    INIT.call_once(|| unsafe {
        shim_init();
        #[cfg(windows)]
        {
            // Ensure TortoiseSVN DLL directory is searched for its dependencies (intl3_tsvn, libsasl, etc.)
            let svn_bin = default_svn_bin();
            if svn_bin.exists() {
                let wide: Vec<u16> = svn_bin.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
                unsafe extern "system" {
                    fn SetDllDirectoryW(path: *const u16) -> i32;
                    fn AddDllDirectory(path: *const u16) -> *mut c_void;
                }
                AddDllDirectory(wide.as_ptr());
                SetDllDirectoryW(wide.as_ptr());
            }
        }
    });
}

#[cfg(windows)]
pub fn default_svn_bin() -> PathBuf {
    std::env::var("SVNAGENT_SVN_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(env!("SVNAGENT_DEFAULT_SVN_BIN")))
}

#[inline]
fn local_path_for_svn(p: &std::path::Path) -> String {
    if cfg!(windows) {
        p.to_string_lossy().replace('/', "\\")
    } else {
        p.to_string_lossy().into_owned()
    }
}

pub unsafe fn take_err(err_ptr: *mut c_char) -> String {
    if err_ptr.is_null() {
        return "unknown SVN error".to_string();
    }
    let s = CStr::from_ptr(err_ptr).to_string_lossy().into_owned();
    shim_free(err_ptr as *mut c_void);
    s
}

pub unsafe fn take_str(p: *mut c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    let s = CStr::from_ptr(p).to_string_lossy().into_owned();
    shim_free(p as *mut c_void);
    s
}

pub fn canonicalize_uri(u: &str) -> String {
    if !u.contains("://") {
        return u.to_string();
    }
    if let Ok(cu) = CString::new(u) {
        let p = unsafe { shim_canonicalize_uri(cu.as_ptr()) };
        if !p.is_null() {
            return unsafe { take_str(p) };
        }
    }
    u.to_string()
}

pub unsafe fn take_bytes(p: *mut c_char, len: usize) -> Vec<u8> {
    if p.is_null() {
        return Vec::new();
    }
    let v = std::slice::from_raw_parts(p as *const u8, len).to_vec();
    shim_free(p as *mut c_void);
    v
}

pub struct SvnContext {
    ptr: *mut c_void,
}

unsafe impl Send for SvnContext {}
unsafe impl Sync for SvnContext {}

impl SvnContext {
    pub fn new() -> Result<Self, String> {
        init_svn_env();
        let mut err: *mut c_char = std::ptr::null_mut();
        let user = std::env::var("SVNAGENT_SVN_USERNAME").ok().filter(|s| !s.is_empty());
        let pass = std::env::var("SVNAGENT_SVN_PASSWORD").ok().filter(|s| !s.is_empty());
        let user_c = user.as_ref().and_then(|s| CString::new(s.as_str()).ok());
        let pass_c = pass.as_ref().and_then(|s| CString::new(s.as_str()).ok());
        let config_dir = std::env::var("SVNAGENT_SVN_CONFIG_DIR").ok().filter(|s| !s.trim().is_empty());
        let config_dir_c = config_dir.as_ref().and_then(|s| CString::new(s.as_str()).ok());
        let non_interactive = std::env::var("SVNAGENT_SVN_NON_INTERACTIVE")
            .ok()
            .map(|v| v.trim() != "0" && !v.trim().eq_ignore_ascii_case("false"))
            .unwrap_or(true);
        let ptr = unsafe {
            shim_context_create(
                config_dir_c.as_ref().map(|c| c.as_ptr()).unwrap_or(std::ptr::null()),
                user_c.as_ref().map(|c| c.as_ptr()).unwrap_or(std::ptr::null()),
                pass_c.as_ref().map(|c| c.as_ptr()).unwrap_or(std::ptr::null()),
                non_interactive as c_int,
                1, // trust SSL cert failures (same as internal corporate CA setups; auth still enforced)
                &mut err,
            )
        };
        if ptr.is_null() {
            return Err(unsafe { take_err(err) });
        }
        Ok(Self { ptr })
    }

    pub fn open_session(&self, url: &str) -> Result<RawSession, String> {
        let cu = CString::new(url).map_err(|e| e.to_string())?;
        let mut err: *mut c_char = std::ptr::null_mut();
        let p = unsafe { shim_session_open(self.ptr, cu.as_ptr(), &mut err) };
        if p.is_null() {
            return Err(unsafe { take_err(err) });
        }
        Ok(RawSession { ptr: p })
    }
}

impl Drop for SvnContext {
    fn drop(&mut self) {
        unsafe { shim_context_free(self.ptr) };
    }
}

pub struct RawSession {
    ptr: *mut c_void,
}

unsafe impl Send for RawSession {}

impl Drop for RawSession {
    fn drop(&mut self) {
        unsafe { shim_session_free(self.ptr) };
    }
}

impl RawSession {
    pub fn get_url(&self) -> Result<String, String> {
        let mut err: *mut c_char = std::ptr::null_mut();
        let p = unsafe { shim_session_get_url(self.ptr, &mut err) };
        if p.is_null() {
            return Err(unsafe { take_err(err) });
        }
        Ok(unsafe { take_str(p) })
    }

    pub fn reparent(&self, url: &str) -> Result<(), String> {
        let cu = CString::new(url).map_err(|e| e.to_string())?;
        let mut err: *mut c_char = std::ptr::null_mut();
        let ok = unsafe { shim_session_reparent(self.ptr, cu.as_ptr(), &mut err) };
        if ok == 0 {
            return Err(unsafe { take_err(err) });
        }
        Ok(())
    }

    pub fn latest_rev(&self) -> Result<i64, String> {
        let mut err: *mut c_char = std::ptr::null_mut();
        let r = unsafe { shim_get_latest_rev(self.ptr, &mut err) };
        if r < 0 {
            return Err(unsafe { take_err(err) });
        }
        Ok(r)
    }

    pub fn repos_root(&self) -> Result<String, String> {
        let mut err: *mut c_char = std::ptr::null_mut();
        let p = unsafe { shim_get_repos_root(self.ptr, &mut err) };
        if p.is_null() {
            return Err(unsafe { take_err(err) });
        }
        Ok(unsafe { take_str(p) })
    }

    pub fn get_dir(&self, rel_path: &str, rev: i64) -> Result<serde_json::Value, String> {
        let cp = CString::new(rel_path).map_err(|e| e.to_string())?;
        let mut err: *mut c_char = std::ptr::null_mut();
        let p = unsafe { shim_get_dir(self.ptr, cp.as_ptr(), rev, &mut err) };
        if p.is_null() {
            return Err(unsafe { take_err(err) });
        }
        let s = unsafe { take_str(p) };
        serde_json::from_str(&s).map_err(|e| format!("parse get_dir json failed: {}: {}", e, s))
    }

    /// Compact dirent fetch: returns (fetched_rev, Vec<(name, kind, size, changed_rev)>).
    /// `rel_path` must be relative to the session's current URL (use `""` for session root).
    pub fn get_dir_fast(&self, rel_path: &str, rev: i64) -> Result<(i64, Vec<(String, i64, i64, i64)>), String> {
        let cp = CString::new(rel_path).map_err(|e| e.to_string())?;
        let mut err: *mut c_char = std::ptr::null_mut();
        let p = unsafe { shim_get_dir_fast(self.ptr, cp.as_ptr(), rev, &mut err) };
        if p.is_null() {
            return Err(unsafe { take_err(err) });
        }
        let s = unsafe { take_str(p) };
        let v: serde_json::Value = serde_json::from_str(&s).map_err(|e| format!("parse get_dir_fast json: {}", e))?;
        let fetched = v.get("rev").and_then(|x| x.as_i64()).unwrap_or(rev);
        let mut out = Vec::new();
        if let Some(arr) = v.get("entries").and_then(|x| x.as_array()) {
            for item in arr {
                if let Some(a) = item.as_array() {
                    if a.len() >= 4 {
                        let name = a[0].as_str().unwrap_or("").to_string();
                        let kind = a[1].as_i64().unwrap_or(0);
                        let size = a[2].as_i64().unwrap_or(-1);
                        let crev = a[3].as_i64().unwrap_or(0);
                        if !name.is_empty() {
                            out.push((name, kind, size, crev));
                        }
                    }
                }
            }
        }
        Ok((fetched, out))
    }

    /// Raw file bytes fetch (no MD5 calculation, no props JSON). `rel_path` relative to session URL.
    pub fn get_file_raw(&self, rel_path: &str, rev: i64) -> Result<(Vec<u8>, i64), String> {
        let cp = CString::new(rel_path).map_err(|e| e.to_string())?;
        let mut err: *mut c_char = std::ptr::null_mut();
        let mut len: usize = 0;
        let mut crev: i64 = 0;
        let p = unsafe { shim_get_file_raw(self.ptr, cp.as_ptr(), rev, &mut len, &mut crev, &mut err) };
        if p.is_null() {
            return Err(unsafe { take_err(err) });
        }
        let bytes = unsafe { take_bytes(p, len) };
        Ok((bytes, crev))
    }

    /// Stream fulltext of files under `subdirs` (relative paths) or entire session tree if `subdirs` is empty.
    /// Server pushes all file contents in a single streamed update report (`start_empty=TRUE`), no WC needed.
    /// The callback `on_file(relpath, bytes, committed_rev)` returns `true` to stop streaming early.
    pub fn stream_files<F>(&self, target_rev: i64, exclude_dirs: &[String], max_decode_size: i64, on_file: F) -> Result<serde_json::Value, String>
    where
        F: FnMut(&str, &[u8], i64) -> bool,
    {
        struct CbState<F> {
            f: F,
        }
        extern "C" fn trampoline<F: FnMut(&str, &[u8], i64) -> bool>(
            relpath: *const c_char,
            data: *const std::os::raw::c_char,
            len: usize,
            crev: i64,
            baton: *mut c_void,
        ) -> c_int {
            let st = unsafe { &mut *(baton as *mut CbState<F>) };
            let rp = if relpath.is_null() { "" } else { unsafe { CStr::from_ptr(relpath) }.to_str().unwrap_or("") };
            let bytes: &[u8] = if data.is_null() || len == 0 { &[] } else { unsafe { std::slice::from_raw_parts(data as *const u8, len) } };
            if (st.f)(rp, bytes, crev) { 1 } else { 0 }
        }
        let mut state = CbState { f: on_file };
        let list_str = exclude_dirs.join("\n");
        let c_list = CString::new(list_str).map_err(|e| e.to_string())?;
        let mut err: *mut c_char = std::ptr::null_mut();
        let p = unsafe {
            shim_ra_stream_files(
                self.ptr,
                target_rev,
                c_list.as_ptr(),
                max_decode_size,
                trampoline::<F>,
                &mut state as *mut CbState<F> as *mut c_void,
                &mut err,
            )
        };
        if p.is_null() {
            return Err(unsafe { take_err(err) });
        }
        let s = unsafe { take_str(p) };
        serde_json::from_str(&s).map_err(|e| format!("parse stream_files result: {}", e))
    }

    pub fn stat(&self, rel_path: &str, rev: i64) -> Result<serde_json::Value, String> {
        let cp = CString::new(rel_path).map_err(|e| e.to_string())?;
        let mut err: *mut c_char = std::ptr::null_mut();
        let p = unsafe { shim_stat(self.ptr, cp.as_ptr(), rev, &mut err) };
        if p.is_null() {
            return Err(unsafe { take_err(err) });
        }
        let s = unsafe { take_str(p) };
        serde_json::from_str(&s).map_err(|e| format!("parse stat json failed: {}", e))
    }

    pub fn get_file(&self, rel_path: &str, rev: i64) -> Result<(Vec<u8>, serde_json::Value), String> {
        let cp = CString::new(rel_path).map_err(|e| e.to_string())?;
        let mut err: *mut c_char = std::ptr::null_mut();
        let mut meta: *mut c_char = std::ptr::null_mut();
        let mut len: usize = 0;
        let p = unsafe { shim_get_file(self.ptr, cp.as_ptr(), rev, &mut len, &mut meta, &mut err) };
        if p.is_null() {
            return Err(unsafe { take_err(err) });
        }
        let bytes = unsafe { take_bytes(p, len) };
        let mstr = if meta.is_null() { "{}".to_string() } else { unsafe { take_str(meta) } };
        let mv: serde_json::Value = serde_json::from_str(&mstr).unwrap_or(serde_json::json!({}));
        Ok((bytes, mv))
    }

    pub fn log(&self, rel_path: &str, start: i64, end: i64, limit: i32, discover_paths: bool) -> Result<serde_json::Value, String> {
        let cp = CString::new(rel_path).map_err(|e| e.to_string())?;
        let mut err: *mut c_char = std::ptr::null_mut();
        let p = unsafe { shim_log(self.ptr, cp.as_ptr(), start, end, limit, discover_paths as c_int, 0, &mut err) };
        if p.is_null() {
            return Err(unsafe { take_err(err) });
        }
        let s = unsafe { take_str(p) };
        serde_json::from_str(&s).map_err(|e| format!("parse log json failed: {}", e))
    }

    pub fn rev_prop_get(&self, rev: i64, name: &str) -> Result<Option<Vec<u8>>, String> {
        let cn = CString::new(name).map_err(|e| e.to_string())?;
        let mut out_len: usize = 0;
        let mut found: c_int = 0;
        let mut err: *mut c_char = std::ptr::null_mut();
        let p = unsafe { shim_rev_prop_get(self.ptr, rev, cn.as_ptr(), &mut out_len, &mut found, &mut err) };
        if p.is_null() {
            return Err(unsafe { take_err(err) });
        }
        if found == 0 {
            unsafe { shim_free(p as *mut c_void) };
            return Ok(None);
        }
        let bytes = if out_len > 0 {
            unsafe { std::slice::from_raw_parts(p as *const u8, out_len).to_vec() }
        } else {
            Vec::new()
        };
        unsafe { shim_free(p as *mut c_void) };
        Ok(Some(bytes))
    }

    pub fn rev_prop_set(
        &self,
        rev: i64,
        name: &str,
        value: Option<&[u8]>,
        old: Option<Option<&[u8]>>,
    ) -> Result<(), String> {
        let cn = CString::new(name).map_err(|e| e.to_string())?;
        let (has_old, old_ptr, old_len) = match old {
            Some(Some(b)) => (1, b.as_ptr() as *const c_char, b.len()),
            Some(None) => (1, std::ptr::null(), 0),
            None => (0, std::ptr::null(), 0),
        };
        let (val_ptr, val_len) = match value {
            Some(b) => (b.as_ptr() as *const c_char, b.len()),
            None => (std::ptr::null(), 0),
        };
        let mut err: *mut c_char = std::ptr::null_mut();
        let rc = unsafe { shim_rev_prop_set(self.ptr, rev, cn.as_ptr(), val_ptr, val_len, has_old, old_ptr, old_len, &mut err) };
        if rc != 0 {
            return Err(unsafe { take_err(err) });
        }
        Ok(())
    }

    pub fn log_messages(&self, rel_path: &str, start: i64, end: i64, limit: i32) -> Result<serde_json::Value, String> {
        let cp = CString::new(rel_path).map_err(|e| e.to_string())?;
        let mut err: *mut c_char = std::ptr::null_mut();
        let p = unsafe { shim_log(self.ptr, cp.as_ptr(), start, end, limit, 0, 1, &mut err) };
        if p.is_null() {
            return Err(unsafe { take_err(err) });
        }
        let s = unsafe { take_str(p) };
        serde_json::from_str(&s).map_err(|e| format!("parse log json failed: {}", e))
    }

    pub fn proplist(&self, rel_path: &str, rev: i64) -> Result<serde_json::Value, String> {
        let cp = CString::new(rel_path).map_err(|e| e.to_string())?;
        let mut err: *mut c_char = std::ptr::null_mut();
        let p = unsafe { shim_proplist(self.ptr, cp.as_ptr(), rev, &mut err) };
        if p.is_null() {
            return Err(unsafe { take_err(err) });
        }
        let s = unsafe { take_str(p) };
        serde_json::from_str(&s).map_err(|e| format!("parse proplist json failed: {}", e))
    }

    pub fn file_fingerprint(&self, rel_path: &str, rev: i64) -> Result<serde_json::Value, String> {
        let cp = CString::new(rel_path).map_err(|e| e.to_string())?;
        let mut err: *mut c_char = std::ptr::null_mut();
        let p = unsafe { shim_file_fingerprint(self.ptr, cp.as_ptr(), rev, &mut err) };
        if p.is_null() {
            return Err(unsafe { take_err(err) });
        }
        let s = unsafe { take_str(p) };
        serde_json::from_str(&s).map_err(|e| format!("parse fingerprint json failed: {}", e))
    }

    pub fn mergeinfo_get(&self, rel_path: &str, rev: i64) -> Result<serde_json::Value, String> {
        let cp = CString::new(rel_path).map_err(|e| e.to_string())?;
        let mut err: *mut c_char = std::ptr::null_mut();
        let p = unsafe { shim_mergeinfo_get(self.ptr, cp.as_ptr(), rev, &mut err) };
        if p.is_null() {
            return Err(unsafe { take_err(err) });
        }
        let s = unsafe { take_str(p) };
        serde_json::from_str(&s).map_err(|e| format!("parse mergeinfo json failed: {}", e))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn commit_ops(&self, log_msg: &str, ops: &[CommitOp], dry_run: bool) -> Result<serde_json::Value, String> {
        let cm = CString::new(log_msg).map_err(|e| e.to_string())?;
        let n = ops.len() as c_int;
        let kinds: Vec<c_int> = ops.iter().map(|o| o.kind).collect();
        let c_paths: Vec<CString> = ops.iter().map(|o| CString::new(o.path.clone()).unwrap_or_default()).collect();
        let p_paths: Vec<*const c_char> = c_paths.iter().map(|c| c.as_ptr()).collect();

        let c_data: Vec<Option<CString>> = ops
            .iter()
            .map(|o| o.data.as_ref().map(|d| CString::new(d.clone()).unwrap_or_default()))
            .collect();
        // Note: file content can contain NUL bytes! Using CString truncates at NUL.
        // So for binary safety we must pass pointer + length into raw byte Vec (not CString)!
        let raw_data_ptrs: Vec<*const c_char> = ops
            .iter()
            .map(|o| match &o.data {
                Some(v) => v.as_ptr() as *const c_char,
                None => std::ptr::null(),
            })
            .collect();
        let _ = c_data;
        let data_lens: Vec<usize> = ops.iter().map(|o| o.data.as_ref().map(|v| v.len()).unwrap_or(0)).collect();
        let base_revs: Vec<i64> = ops.iter().map(|o| o.base_rev).collect();
        let c_srcs: Vec<Option<CString>> = ops.iter().map(|o| o.src_url.as_ref().map(|s| CString::new(s.clone()).unwrap_or_default())).collect();
        let p_srcs: Vec<*const c_char> = c_srcs.iter().map(|c| c.as_ref().map(|x| x.as_ptr()).unwrap_or(std::ptr::null())).collect();
        let src_revs: Vec<i64> = ops.iter().map(|o| o.src_rev).collect();
        let c_pnames: Vec<Option<CString>> = ops.iter().map(|o| o.prop_name.as_ref().map(|s| CString::new(s.clone()).unwrap_or_default())).collect();
        let p_pnames: Vec<*const c_char> = c_pnames.iter().map(|c| c.as_ref().map(|x| x.as_ptr()).unwrap_or(std::ptr::null())).collect();
        let c_pvals: Vec<Option<CString>> = ops.iter().map(|o| o.prop_val.as_ref().map(|s| CString::new(s.clone()).unwrap_or_default())).collect();
        let p_pvals: Vec<*const c_char> = c_pvals.iter().map(|c| c.as_ref().map(|x| x.as_ptr()).unwrap_or(std::ptr::null())).collect();

        let mut err: *mut c_char = std::ptr::null_mut();
        let p = unsafe {
            shim_commit_ops(
                self.ptr,
                cm.as_ptr(),
                n,
                kinds.as_ptr(),
                p_paths.as_ptr(),
                raw_data_ptrs.as_ptr(),
                data_lens.as_ptr(),
                base_revs.as_ptr(),
                p_srcs.as_ptr(),
                src_revs.as_ptr(),
                p_pnames.as_ptr(),
                p_pvals.as_ptr(),
                dry_run as c_int,
                &mut err,
            )
        };
        if p.is_null() {
            return Err(unsafe { take_err(err) });
        }
        let s = unsafe { take_str(p) };
        serde_json::from_str(&s).map_err(|e| format!("parse commit json failed: {}", e))
    }
}

#[derive(Clone, Debug)]
pub struct CommitOp {
    pub kind: i32, // 1=PUT, 2=MKDIR, 3=RM, 4=CP(file), 5=FPROPSET, 6=FPROPDEL, 7=DPROPSET, 8=DPROPDEL
    pub path: String,
    pub data: Option<Vec<u8>>,
    pub base_rev: i64,
    pub src_url: Option<String>,
    pub src_rev: i64,
    pub prop_name: Option<String>,
    pub prop_val: Option<String>,
    pub skip_eol_normalize: bool,
}

impl CommitOp {
    pub fn put(path: &str, data: Vec<u8>, base_rev: i64) -> Self {
        Self { kind: 1, path: path.to_string(), data: Some(data), base_rev, src_url: None, src_rev: -1, prop_name: None, prop_val: None, skip_eol_normalize: false }
    }
    pub fn mkdir(path: &str) -> Self {
        Self { kind: 2, path: path.to_string(), data: None, base_rev: -1, src_url: None, src_rev: -1, prop_name: None, prop_val: None, skip_eol_normalize: false }
    }
    pub fn rm(path: &str, base_rev: i64) -> Self {
        Self { kind: 3, path: path.to_string(), data: None, base_rev, src_url: None, src_rev: -1, prop_name: None, prop_val: None, skip_eol_normalize: false }
    }
    pub fn cp(path: &str, src_url: &str, src_rev: i64) -> Self {
        Self { kind: 4, path: path.to_string(), data: None, base_rev: -1, src_url: Some(src_url.to_string()), src_rev, prop_name: None, prop_val: None, skip_eol_normalize: false }
    }
    pub fn prop_set(path: &str, name: &str, val: &str, is_dir: bool) -> Self {
        Self { kind: if is_dir { 7 } else { 5 }, path: path.to_string(), data: None, base_rev: -1, src_url: None, src_rev: -1, prop_name: Some(name.to_string()), prop_val: Some(val.to_string()), skip_eol_normalize: false }
    }
    pub fn prop_del(path: &str, name: &str, is_dir: bool) -> Self {
        Self { kind: if is_dir { 8 } else { 6 }, path: path.to_string(), data: None, base_rev: -1, src_url: None, src_rev: -1, prop_name: Some(name.to_string()), prop_val: None, skip_eol_normalize: false }
    }
}

pub fn normalize_eol_to_repo_form(data: &[u8], eol_style_value: &str, repair: bool) -> Result<Vec<u8>, String> {
    let ce = CString::new(eol_style_value).map_err(|e| e.to_string())?;
    let mut out_len: usize = 0;
    let mut err: *mut c_char = std::ptr::null_mut();
    let p = unsafe {
        shim_normalize_eol_to_repo_form(
            data.as_ptr() as *const c_char,
            data.len(),
            ce.as_ptr(),
            repair as c_int,
            &mut out_len,
            &mut err,
        )
    };
    if p.is_null() {
        return Err(unsafe { take_err(err) });
    }
    Ok(unsafe { take_bytes(p, out_len) })
}

pub fn diff_urls(ctx: &SvnContext, url1: &str, rev1: i64, url2: &str, rev2: i64, depth: i32, git_format: bool, ignore_props: bool, ignore_ancestry: Option<bool>) -> Result<String, String> {
    let url1 = canonicalize_uri(url1);
    let url2 = canonicalize_uri(url2);
    let c1 = CString::new(url1).map_err(|e| e.to_string())?;
    let c2 = CString::new(url2).map_err(|e| e.to_string())?;
    let ia = match ignore_ancestry {
        Some(true) => 1,
        Some(false) => 0,
        None => -1,
    };
    let mut err: *mut c_char = std::ptr::null_mut();
    let p = unsafe {
        shim_diff_urls(ctx.ptr, c1.as_ptr(), rev1, c2.as_ptr(), rev2, depth, git_format as c_int, ignore_props as c_int, ia, &mut err)
    };
    if p.is_null() {
        return Err(unsafe { take_err(err) });
    }
    Ok(unsafe { take_str(p) })
}

pub fn diff_summarize(
    ctx: &SvnContext,
    url1: &str,
    rev1: i64,
    url2: &str,
    rev2: i64,
    depth: i32,
    ignore_ancestry: bool,
    timeout_ms: i32,
) -> Result<serde_json::Value, String> {
    let url1 = canonicalize_uri(url1);
    let url2 = canonicalize_uri(url2);
    let c1 = CString::new(url1).map_err(|e| e.to_string())?;
    let c2 = CString::new(url2).map_err(|e| e.to_string())?;
    let mut err: *mut c_char = std::ptr::null_mut();
    let p = unsafe {
        shim_diff_summarize(ctx.ptr, c1.as_ptr(), rev1, c2.as_ptr(), rev2, depth, ignore_ancestry as c_int, timeout_ms, &mut err)
    };
    if p.is_null() {
        return Err(unsafe { take_err(err) });
    }
    let s = unsafe { take_str(p) };
    serde_json::from_str(&s).map_err(|e| format!("parse diff_summarize json failed: {}", e))
}

pub fn diff_change(ctx: &SvnContext, url: &str, rev: i64, depth: i32, git_format: bool) -> Result<String, String> {
    let url = canonicalize_uri(url);
    let cu = CString::new(url).map_err(|e| e.to_string())?;
    let mut err: *mut c_char = std::ptr::null_mut();
    let p = unsafe { shim_diff_change(ctx.ptr, cu.as_ptr(), rev, depth, git_format as c_int, &mut err) };
    if p.is_null() {
        return Err(unsafe { take_err(err) });
    }
    Ok(unsafe { take_str(p) })
}

pub fn merge3(base: &[u8], local: &[u8], their: &[u8], ignore_ws: bool) -> Result<(Vec<u8>, bool), String> {
    let mut conflicts: c_int = 0;
    let mut out_len: usize = 0;
    let mut err: *mut c_char = std::ptr::null_mut();
    let p = unsafe {
        shim_merge3(
            base.as_ptr() as *const c_char, base.len(),
            local.as_ptr() as *const c_char, local.len(),
            their.as_ptr() as *const c_char, their.len(),
            ignore_ws as c_int, &mut conflicts, &mut out_len, &mut err,
        )
    };
    if p.is_null() {
        return Err(unsafe { take_err(err) });
    }
    let bytes = unsafe { take_bytes(p, out_len) };
    Ok((bytes, conflicts != 0))
}

pub fn diff_strings(a: &[u8], b: &[u8], la: &str, lb: &str) -> Result<String, String> {
    let cla = CString::new(la).map_err(|e| e.to_string())?;
    let clb = CString::new(lb).map_err(|e| e.to_string())?;
    let mut err: *mut c_char = std::ptr::null_mut();
    let p = unsafe {
        shim_diff_strings(a.as_ptr() as *const c_char, a.len(), b.as_ptr() as *const c_char, b.len(), cla.as_ptr(), clb.as_ptr(), &mut err)
    };
    if p.is_null() {
        return Err(unsafe { take_err(err) });
    }
    Ok(unsafe { take_str(p) })
}

pub fn blame(ctx: &SvnContext, url: &str, peg: i64, start: i64, end: i64) -> Result<serde_json::Value, String> {
    let cu = CString::new(url).map_err(|e| e.to_string())?;
    let mut err: *mut c_char = std::ptr::null_mut();
    let p = unsafe { shim_blame(ctx.ptr, cu.as_ptr(), peg, start, end, &mut err) };
    if p.is_null() {
        return Err(unsafe { take_err(err) });
    }
    let s = unsafe { take_str(p) };
    serde_json::from_str(&s).map_err(|e| format!("parse blame json failed: {}", e))
}

pub fn mergeinfo_log(ctx: &SvnContext, src_url: &str, tgt_url: &str, finding_merged: bool) -> Result<serde_json::Value, String> {
    let cs = CString::new(src_url).map_err(|e| e.to_string())?;
    let ct = CString::new(tgt_url).map_err(|e| e.to_string())?;
    let mut err: *mut c_char = std::ptr::null_mut();
    let p = unsafe { shim_mergeinfo_log(ctx.ptr, cs.as_ptr(), ct.as_ptr(), finding_merged as c_int, 0, &mut err) };
    if p.is_null() {
        return Err(unsafe { take_err(err) });
    }
    let s = unsafe { take_str(p) };
    serde_json::from_str(&s).map_err(|e| format!("parse mergeinfo_log json failed: {}", e))
}

pub fn wc_checkout(ctx: &SvnContext, url: &str, local_path: &std::path::Path, depth: i32, rev: i64) -> Result<i64, String> {
    let cu = CString::new(url).map_err(|e| e.to_string())?;
    let cl = CString::new(local_path_for_svn(local_path)).map_err(|e| e.to_string())?;
    let mut err: *mut c_char = std::ptr::null_mut();
    let p = unsafe { shim_wc_checkout(ctx.ptr, cu.as_ptr(), cl.as_ptr(), depth, rev, &mut err) };
    if p.is_null() {
        return Err(unsafe { take_err(err) });
    }
    let s = unsafe { take_str(p) };
    s.parse::<i64>().map_err(|e| e.to_string())
}

pub fn wc_update(ctx: &SvnContext, paths: &[PathBuf], depth: i32, sticky: bool, make_parents: bool, rev: i64) -> Result<Vec<i64>, String> {
    let cpaths: Vec<CString> = paths.iter().map(|p| CString::new(local_path_for_svn(p)).unwrap()).collect();
    let ptrs: Vec<*const c_char> = cpaths.iter().map(|p| p.as_ptr()).collect();
    let mut err: *mut c_char = std::ptr::null_mut();
    let p = unsafe { shim_wc_update(ctx.ptr, ptrs.as_ptr(), ptrs.len() as c_int, depth, sticky as c_int, make_parents as c_int, rev, &mut err) };
    if p.is_null() {
        return Err(unsafe { take_err(err) });
    }
    let s = unsafe { take_str(p) };
    serde_json::from_str(&s).map_err(|e| e.to_string())
}

pub fn wc_merge_ranges(ctx: &SvnContext, src_url: &str, ranges: &[(i64, i64)], target_wcpath: &std::path::Path, depth: i32, dry_run: bool, ignore_mergeinfo: bool) -> Result<(), String> {
    let cu = CString::new(src_url).map_err(|e| e.to_string())?;
    let ct = CString::new(local_path_for_svn(target_wcpath)).map_err(|e| e.to_string())?;
    let mut flat: Vec<i64> = Vec::with_capacity(ranges.len() * 2);
    for (s, e) in ranges {
        flat.push(*s);
        flat.push(*e);
    }
    let mut err: *mut c_char = std::ptr::null_mut();
    let p = unsafe {
        shim_wc_merge_ranges(ctx.ptr, cu.as_ptr(), flat.as_ptr(), ranges.len() as c_int, ct.as_ptr(), depth, dry_run as c_int, ignore_mergeinfo as c_int, &mut err)
    };
    if p.is_null() {
        return Err(unsafe { take_err(err) });
    }
    unsafe { shim_free(p as *mut c_void) };
    Ok(())
}

pub fn wc_status(ctx: &SvnContext, path: &std::path::Path, depth: i32) -> Result<Vec<serde_json::Value>, String> {
    let cp = CString::new(local_path_for_svn(path)).map_err(|e| e.to_string())?;
    let mut err: *mut c_char = std::ptr::null_mut();
    let p = unsafe { shim_wc_status(ctx.ptr, cp.as_ptr(), depth, &mut err) };
    if p.is_null() {
        return Err(unsafe { take_err(err) });
    }
    let s = unsafe { take_str(p) };
    serde_json::from_str(&s).map_err(|e| e.to_string())
}

pub fn wc_commit(ctx: &SvnContext, paths: &[PathBuf], log_msg: &str, depth: i32) -> Result<serde_json::Value, String> {
    wc_commit_with_verify(None, ctx, paths, log_msg, depth, None)
}

/// `anchor_url` provides a remote repository URL for post-commit `svn:log` UTF-8 byte readback via a
/// fresh RA session (never shares the WC commit's `client_ctx`).
pub fn wc_commit_with_verify(
    engine_opt: Option<&crate::engine::SvnEngine>,
    ctx: &SvnContext,
    paths: &[PathBuf],
    log_msg: &str,
    depth: i32,
    anchor_url: Option<&str>,
) -> Result<serde_json::Value, String> {
    crate::log_guard::validate_log_text(log_msg)?;
    let norm_log = crate::log_guard::normalize_log_newlines(log_msg);
    let cpaths: Vec<CString> = paths.iter().map(|p| CString::new(local_path_for_svn(p)).unwrap()).collect();
    let ptrs: Vec<*const c_char> = cpaths.iter().map(|p| p.as_ptr()).collect();
    let cm = CString::new(norm_log.as_str()).map_err(|e| e.to_string())?;
    let mut err: *mut c_char = std::ptr::null_mut();
    let p = unsafe { shim_wc_commit(ctx.ptr, ptrs.as_ptr(), ptrs.len() as c_int, cm.as_ptr(), depth, &mut err) };
    if p.is_null() {
        return Err(unsafe { take_err(err) });
    }
    let s = unsafe { take_str(p) };
    let mut v: serde_json::Value = serde_json::from_str(&s).map_err(|e| e.to_string())?;
    if let (Some(eng), Some(anchor), Some(rev)) = (
        engine_opt,
        anchor_url.filter(|u| !u.trim().is_empty()),
        v.get("revision").and_then(|r| r.as_i64()),
    ) {
        if rev > 0 && v.get("committed").and_then(|c| c.as_bool()).unwrap_or(true) {
            v["log_verification"] = crate::log_guard::verify_and_repair_committed_logs(eng, anchor, &[rev], &norm_log, true);
        }
    }
    Ok(v)
}

extern "C" {
    fn shim_mergeinfo_add_revs(
        existing_mergeinfo: *const c_char,
        src_repo_relpath: *const c_char,
        revs: *const i64,
        n_revs: c_int,
        err_out: *mut *mut c_char,
    ) -> *mut c_char;
    fn shim_mergeinfo_filter_eligible(
        existing_mergeinfo: *const c_char,
        src_repo_relpath: *const c_char,
        cand_revs: *const i64,
        n_cand: c_int,
        out_revs: *mut i64,
        err_out: *mut *mut c_char,
    ) -> c_int;
}

pub fn mergeinfo_filter_eligible(existing: &str, src_repo_relpath: &str, cand_revs: &[i64]) -> Result<Vec<i64>, String> {
    let ce = CString::new(existing).unwrap_or_default();
    let cs = CString::new(src_repo_relpath).unwrap_or_default();
    let mut out = vec![0i64; cand_revs.len()];
    let mut err: *mut c_char = std::ptr::null_mut();
    let n = unsafe {
        shim_mergeinfo_filter_eligible(ce.as_ptr(), cs.as_ptr(), cand_revs.as_ptr(), cand_revs.len() as c_int, out.as_mut_ptr(), &mut err)
    };
    if n < 0 {
        return Err(unsafe { take_err(err) });
    }
    out.truncate(n as usize);
    Ok(out)
}

pub fn mergeinfo_add_revs(existing: &str, src_repo_relpath: &str, revs: &[i64]) -> Result<String, String> {
    let ce = CString::new(existing).unwrap_or_default();
    let cs = CString::new(src_repo_relpath).unwrap_or_default();
    let mut err: *mut c_char = std::ptr::null_mut();
    let p = unsafe { shim_mergeinfo_add_revs(ce.as_ptr(), cs.as_ptr(), revs.as_ptr(), revs.len() as c_int, &mut err) };
    if p.is_null() {
        return Err(unsafe { take_err(err) });
    }
    Ok(unsafe { take_str(p) })
}

extern "C" {
    fn shim_wc_revert(ctx: *mut c_void, path: *const c_char, recursive: c_int, err_out: *mut *mut c_char) -> *mut c_char;
    fn shim_wc_cleanup(ctx: *mut c_void, path: *const c_char, err_out: *mut *mut c_char) -> *mut c_char;
}

pub fn wc_revert(ctx: &SvnContext, path: &std::path::Path, recursive: bool) -> Result<(), String> {
    let cp = CString::new(local_path_for_svn(path)).map_err(|e| e.to_string())?;
    let mut err: *mut c_char = std::ptr::null_mut();
    let p = unsafe { shim_wc_revert(ctx.ptr, cp.as_ptr(), recursive as c_int, &mut err) };
    if p.is_null() {
        return Err(unsafe { take_err(err) });
    }
    unsafe { shim_free(p as *mut c_void) };
    Ok(())
}

pub fn wc_cleanup(ctx: &SvnContext, path: &std::path::Path) -> Result<(), String> {
    let cp = CString::new(local_path_for_svn(path)).map_err(|e| e.to_string())?;
    let mut err: *mut c_char = std::ptr::null_mut();
    let p = unsafe { shim_wc_cleanup(ctx.ptr, cp.as_ptr(), &mut err) };
    if p.is_null() {
        return Err(unsafe { take_err(err) });
    }
    unsafe { shim_free(p as *mut c_void) };
    Ok(())
}

extern "C" {
    fn shim_wc_resolve_paths(ctx: *mut c_void, paths: *const *const c_char, n_paths: c_int, choice: *const c_char, err_out: *mut *mut c_char) -> *mut c_char;
}

pub fn wc_resolve_paths(ctx: &SvnContext, paths: &[PathBuf], choice: &str) -> Result<(), String> {
    let cpaths: Vec<CString> = paths.iter().map(|p| CString::new(local_path_for_svn(p)).unwrap()).collect();
    let ptrs: Vec<*const c_char> = cpaths.iter().map(|p| p.as_ptr()).collect();
    let cc = CString::new(choice).map_err(|e| e.to_string())?;
    let mut err: *mut c_char = std::ptr::null_mut();
    let p = unsafe { shim_wc_resolve_paths(ctx.ptr, ptrs.as_ptr(), ptrs.len() as c_int, cc.as_ptr(), &mut err) };
    if p.is_null() {
        return Err(unsafe { take_err(err) });
    }
    unsafe { shim_free(p as *mut c_void) };
    Ok(())
}

pub fn md5_hex(data: &[u8]) -> String {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
        5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
        4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
        6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
        0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
        0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
        0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
        0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
        0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
        0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
    ];
    let mut a0: u32 = 0x67452301;
    let mut b0: u32 = 0xefcdab89;
    let mut c0: u32 = 0x98badcfe;
    let mut d0: u32 = 0x10325476;
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut m = [0u32; 16];
        for i in 0..16 {
            m[i] = u32::from_le_bytes([chunk[i * 4], chunk[i * 4 + 1], chunk[i * 4 + 2], chunk[i * 4 + 3]]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let tmp = d;
            d = c;
            c = b;
            b = b.wrapping_add(a.wrapping_add(f).wrapping_add(K[i]).wrapping_add(m[g]).rotate_left(S[i]));
            a = tmp;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    let mut out = String::with_capacity(32);
    for v in [a0, b0, c0, d0] {
        for b in v.to_le_bytes() {
            out.push_str(&format!("{:02x}", b));
        }
    }
    out
}

#[cfg(test)]
mod md5_tests {
    #[test]
    fn rfc1321_vectors() {
        assert_eq!(super::md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(super::md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(super::md5_hex(b"message digest"), "f96b697d7cb7938d525a2f31aaf161d0");
        assert_eq!(
            super::md5_hex(b"abcdefghijklmnopqrstuvwxyz"),
            "c3fcd3d76192e4007dfb496cca67e13b"
        );
    }
}
