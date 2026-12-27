#![allow(non_camel_case_types, non_snake_case, dead_code)]

use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_void};
use std::sync::Once;
use std::path::PathBuf;

extern "C" {
    fn shim_init();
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
    fn shim_log(
        sess: *mut c_void,
        path: *const c_char,
        start_rev: i64,
        end_rev: i64,
        limit: c_int,
        discover_paths: c_int,
        err_out: *mut *mut c_char,
    ) -> *mut c_char;
    fn shim_dated_rev(sess: *mut c_void, epoch_micros: i64, err_out: *mut *mut c_char) -> *mut c_char;
    fn shim_proplist(sess: *mut c_void, path: *const c_char, rev: i64, err_out: *mut *mut c_char) -> *mut c_char;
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
        // Ensure TortoiseSVN DLL directory is searched for its dependencies (intl3_tsvn, libsasl, etc.)
        let svn_bin = default_svn_bin();
        if svn_bin.exists() {
            let wide: Vec<u16> = svn_bin.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
            unsafe extern "system" {
                fn SetDllDirectoryW(path: *const u16) -> i32;
                fn SetDefaultDllDirectories(flags: u32) -> i32;
                fn AddDllDirectory(path: *const u16) -> *mut c_void;
            }
            // LoadLibraryEx flags already resolved dependencies of statically linked DLLs at process start via PE import table.
            // Adding DLL directory helps any dynamically loaded modules (e.g., iconv/sasl).
            AddDllDirectory(wide.as_ptr());
            SetDllDirectoryW(wide.as_ptr());
        }
    });
}

pub fn default_svn_bin() -> PathBuf {
    std::env::var("SVNAGENT_SVN_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(env!("SVNAGENT_DEFAULT_SVN_BIN")))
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
        let ptr = unsafe {
            shim_context_create(
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                1,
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
        let p = unsafe { shim_log(self.ptr, cp.as_ptr(), start, end, limit, discover_paths as c_int, &mut err) };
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
}

impl CommitOp {
    pub fn put(path: &str, data: Vec<u8>, base_rev: i64) -> Self {
        Self { kind: 1, path: path.to_string(), data: Some(data), base_rev, src_url: None, src_rev: -1, prop_name: None, prop_val: None }
    }
    pub fn mkdir(path: &str) -> Self {
        Self { kind: 2, path: path.to_string(), data: None, base_rev: -1, src_url: None, src_rev: -1, prop_name: None, prop_val: None }
    }
    pub fn rm(path: &str, base_rev: i64) -> Self {
        Self { kind: 3, path: path.to_string(), data: None, base_rev, src_url: None, src_rev: -1, prop_name: None, prop_val: None }
    }
    pub fn cp(path: &str, src_url: &str, src_rev: i64) -> Self {
        Self { kind: 4, path: path.to_string(), data: None, base_rev: -1, src_url: Some(src_url.to_string()), src_rev, prop_name: None, prop_val: None }
    }
    pub fn prop_set(path: &str, name: &str, val: &str, is_dir: bool) -> Self {
        Self { kind: if is_dir { 7 } else { 5 }, path: path.to_string(), data: None, base_rev: -1, src_url: None, src_rev: -1, prop_name: Some(name.to_string()), prop_val: Some(val.to_string()) }
    }
    pub fn prop_del(path: &str, name: &str, is_dir: bool) -> Self {
        Self { kind: if is_dir { 8 } else { 6 }, path: path.to_string(), data: None, base_rev: -1, src_url: None, src_rev: -1, prop_name: Some(name.to_string()), prop_val: None }
    }
}

pub fn diff_urls(ctx: &SvnContext, url1: &str, rev1: i64, url2: &str, rev2: i64, depth: i32, git_format: bool, ignore_props: bool, ignore_ancestry: Option<bool>) -> Result<String, String> {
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
    let cl = CString::new(local_path.to_string_lossy().replace('/', "\\")).map_err(|e| e.to_string())?;
    let mut err: *mut c_char = std::ptr::null_mut();
    let p = unsafe { shim_wc_checkout(ctx.ptr, cu.as_ptr(), cl.as_ptr(), depth, rev, &mut err) };
    if p.is_null() {
        return Err(unsafe { take_err(err) });
    }
    let s = unsafe { take_str(p) };
    s.parse::<i64>().map_err(|e| e.to_string())
}

pub fn wc_update(ctx: &SvnContext, paths: &[PathBuf], depth: i32, sticky: bool, make_parents: bool, rev: i64) -> Result<Vec<i64>, String> {
    let cpaths: Vec<CString> = paths.iter().map(|p| CString::new(p.to_string_lossy().replace('/', "\\")).unwrap()).collect();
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
    let ct = CString::new(target_wcpath.to_string_lossy().replace('/', "\\")).map_err(|e| e.to_string())?;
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
    let cp = CString::new(path.to_string_lossy().replace('/', "\\")).map_err(|e| e.to_string())?;
    let mut err: *mut c_char = std::ptr::null_mut();
    let p = unsafe { shim_wc_status(ctx.ptr, cp.as_ptr(), depth, &mut err) };
    if p.is_null() {
        return Err(unsafe { take_err(err) });
    }
    let s = unsafe { take_str(p) };
    serde_json::from_str(&s).map_err(|e| e.to_string())
}

pub fn wc_commit(ctx: &SvnContext, paths: &[PathBuf], log_msg: &str, depth: i32) -> Result<serde_json::Value, String> {
    let cpaths: Vec<CString> = paths.iter().map(|p| CString::new(p.to_string_lossy().replace('/', "\\")).unwrap()).collect();
    let ptrs: Vec<*const c_char> = cpaths.iter().map(|p| p.as_ptr()).collect();
    let cm = CString::new(log_msg).map_err(|e| e.to_string())?;
    let mut err: *mut c_char = std::ptr::null_mut();
    let p = unsafe { shim_wc_commit(ctx.ptr, ptrs.as_ptr(), ptrs.len() as c_int, cm.as_ptr(), depth, &mut err) };
    if p.is_null() {
        return Err(unsafe { take_err(err) });
    }
    let s = unsafe { take_str(p) };
    serde_json::from_str(&s).map_err(|e| e.to_string())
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
    let cp = CString::new(path.to_string_lossy().replace('/', "\\")).map_err(|e| e.to_string())?;
    let mut err: *mut c_char = std::ptr::null_mut();
    let p = unsafe { shim_wc_revert(ctx.ptr, cp.as_ptr(), recursive as c_int, &mut err) };
    if p.is_null() {
        return Err(unsafe { take_err(err) });
    }
    unsafe { shim_free(p as *mut c_void) };
    Ok(())
}

pub fn wc_cleanup(ctx: &SvnContext, path: &std::path::Path) -> Result<(), String> {
    let cp = CString::new(path.to_string_lossy().replace('/', "\\")).map_err(|e| e.to_string())?;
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
    let cpaths: Vec<CString> = paths.iter().map(|p| CString::new(p.to_string_lossy().replace('/', "\\")).unwrap()).collect();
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
