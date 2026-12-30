use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn read_pe_exports(dll_path: &Path) -> Vec<String> {
    let data = fs::read(dll_path).expect("read dll");
    let u16 = |o: usize| u16::from_le_bytes([data[o], data[o + 1]]) as usize;
    let u32 = |o: usize| u32::from_le_bytes([data[o], data[o + 1], data[o + 2], data[o + 3]]) as usize;
    let pe = u32(0x3c);
    let nsec = u16(pe + 6);
    let opt_sz = u16(pe + 20);
    let opt = pe + 24;
    let magic = u16(opt);
    let dd = opt + if magic == 0x20b { 112 } else { 96 };
    let exp_rva = u32(dd);
    let sec_off = opt + opt_sz;
    let mut secs = Vec::new();
    for i in 0..nsec {
        let o = sec_off + i * 40;
        let vsz = u32(o + 8);
        let va = u32(o + 12);
        let rsz = u32(o + 16);
        let rptr = u32(o + 20);
        secs.push((va, vsz.max(rsz), rptr));
    }
    let r2o = |rva: usize| -> usize {
        for &(va, sz, rptr) in &secs {
            if rva >= va && rva < va + sz {
                return rptr + (rva - va);
            }
        }
        rva
    };
    let eo = r2o(exp_rva);
    let ord_base = u32(eo + 16);
    let nnames = u32(eo + 24);
    let aof = u32(eo + 28);
    let aon = u32(eo + 32);
    let aoo = u32(eo + 36);
    let exp_end = exp_rva + u32(dd + 4);
    let mut out = Vec::new();
    for i in 0..nnames {
        let nrva = u32(r2o(aon) + i * 4);
        let no = r2o(nrva);
        let mut end = no;
        while data[end] != 0 {
            end += 1;
        }
        let name = String::from_utf8_lossy(&data[no..end]).to_string();
        let ord_idx = u16(r2o(aoo) + i * 2);
        let frva = u32(r2o(aof) + ord_idx * 4);
        if frva < exp_rva || frva >= exp_end {
            out.push(format!("  {} @ {}", name, ord_base + ord_idx));
        }
    }
    out
}

fn find_tool(env_var: &str, name: &str, vs_rel: &str) -> PathBuf {
    if let Ok(v) = env::var(env_var) {
        let p = PathBuf::from(v);
        if p.is_file() {
            return p;
        }
    }
    if let Ok(vs) = env::var("VSINSTALLDIR") {
        let p = PathBuf::from(vs).join(vs_rel);
        if p.is_file() {
            return p;
        }
    }
    let vswhere = PathBuf::from(r"C:\Program Files (x86)\Microsoft Visual Studio\Installer\vswhere.exe");
    if vswhere.is_file() {
        if let Ok(out) = Command::new(&vswhere)
            .args([
                "-latest",
                "-products",
                "*",
                "-requires",
                "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
                "-property",
                "installationPath",
            ])
            .output()
        {
            let inst = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !inst.is_empty() {
                let msvc_root = PathBuf::from(inst).join("VC").join("Tools").join("MSVC");
                if let Ok(rd) = fs::read_dir(&msvc_root) {
                    let mut vers: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|x| x.path())).collect();
                    vers.sort();
                    if let Some(last) = vers.last() {
                        let p = last.join(vs_rel);
                        if p.is_file() {
                            return p;
                        }
                    }
                }
            }
        }
    }
    PathBuf::from(name)
}

fn make_import_lib(def_path: &Path, out_lib: &Path) {
    let lib_exe = find_tool(
        "SVNAGENT_LIB_EXE",
        "lib.exe",
        r"VC\Tools\MSVC\placeholder\bin\Hostx64\x64\lib.exe",
    );
    let lib_exe = if lib_exe.file_name().map(|n| n == "lib.exe").unwrap_or(false)
        && !lib_exe.is_absolute()
    {
        lib_exe
    } else if lib_exe.is_absolute() && !lib_exe.is_file() {
        // fallback via vswhere
        find_tool("SVNAGENT_LIB_EXE", "lib.exe", r"bin\Hostx64\x64\lib.exe")
    } else {
        lib_exe
    };
    let status = Command::new(&lib_exe)
        .arg(format!("/def:{}", def_path.display()))
        .arg("/machine:x64")
        .arg(format!("/out:{}", out_lib.display()))
        .status()
        .expect("run lib.exe");
    assert!(status.success(), "lib.exe failed for {}", def_path.display());
}

fn brew_prefix(formula: &str) -> Option<PathBuf> {
    let out = Command::new("brew").args(["--prefix", formula]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.is_empty() {
        None
    } else {
        let p = PathBuf::from(s);
        if p.is_dir() {
            Some(p)
        } else {
            None
        }
    }
}

fn find_subdir_with_file(prefixes: &[PathBuf], rel_subdir: &str, marker: &str) -> Option<PathBuf> {
    for p in prefixes {
        let d = p.join(rel_subdir);
        if d.join(marker).is_file() {
            return Some(d);
        }
    }
    None
}

fn configure_unix_svn(out_dir: &Path, target_os: &str) {
    let mut prefixes: Vec<PathBuf> = Vec::new();
    for key in ["SVNAGENT_SVN_PREFIX", "SVNAGENT_SVN_BIN"] {
        if let Ok(v) = env::var(key) {
            let p = PathBuf::from(v);
            if p.is_dir() {
                prefixes.push(p.clone());
                if p.file_name().map(|n| n == "bin").unwrap_or(false) {
                    if let Some(parent) = p.parent() {
                        prefixes.push(parent.to_path_buf());
                    }
                }
            }
        }
    }
    if let Some(p) = brew_prefix("subversion") {
        prefixes.push(p);
    }
    for cand in [
        "/opt/homebrew/opt/subversion",
        "/usr/local/opt/subversion",
        "/opt/local",
        "/usr/local",
        "/usr",
    ] {
        prefixes.push(PathBuf::from(cand));
    }

    let svn_include = if let Ok(v) = env::var("SVNAGENT_SVN_INCLUDE_DIR") {
        let p = PathBuf::from(v);
        assert!(p.join("svn_ra.h").is_file(), "svn_ra.h not found in {}", p.display());
        p
    } else {
        let mut inc_candidates: Vec<PathBuf> = Vec::new();
        for p in &prefixes {
            inc_candidates.push(p.join("include/subversion-1"));
            inc_candidates.push(p.join("include/subversion-2"));
            inc_candidates.push(p.join("include"));
        }
        inc_candidates
            .into_iter()
            .find(|d| d.join("svn_ra.h").is_file() && d.join("svn_client.h").is_file())
            .unwrap_or_else(|| {
                panic!(
                    "Subversion development headers not found on {}. Install them first (macOS: `brew install subversion`), or set SVNAGENT_SVN_INCLUDE_DIR / SVNAGENT_SVN_PREFIX.",
                    target_os
                )
            })
    };

    let svn_lib = if let Ok(v) = env::var("SVNAGENT_SVN_LIB_DIR") {
        PathBuf::from(v)
    } else {
        let lib_dir = find_subdir_with_file(&prefixes, "lib", "libsvn_client-1.dylib")
            .or_else(|| find_subdir_with_file(&prefixes, "lib", "libsvn_client-1.so"))
            .or_else(|| find_subdir_with_file(&prefixes, "lib64", "libsvn_client-1.so"))
            .unwrap_or_else(|| {
                panic!(
                    "Subversion shared libraries (libsvn_client-1) not found. Set SVNAGENT_SVN_LIB_DIR or SVNAGENT_SVN_PREFIX."
                )
            });
        lib_dir
    };

    let mut apr_prefixes: Vec<PathBuf> = Vec::new();
    if let Ok(v) = env::var("SVNAGENT_APR_PREFIX") {
        apr_prefixes.push(PathBuf::from(v));
    }
    if let Some(p) = brew_prefix("apr") {
        apr_prefixes.push(p);
    }
    for cand in ["/opt/homebrew/opt/apr", "/usr/local/opt/apr", "/opt/local", "/usr/local", "/usr"] {
        apr_prefixes.push(PathBuf::from(cand));
    }
    let apr_include = if let Ok(v) = env::var("SVNAGENT_APR_INCLUDE_DIR") {
        PathBuf::from(v)
    } else {
        find_subdir_with_file(&apr_prefixes, "include/apr-1", "apr.h")
            .or_else(|| find_subdir_with_file(&apr_prefixes, "include", "apr.h"))
            .unwrap_or_else(|| panic!("APR headers (apr.h) not found. Install apr or set SVNAGENT_APR_INCLUDE_DIR."))
    };
    let apr_lib_dir = find_subdir_with_file(&apr_prefixes, "lib", "libapr-1.dylib")
        .or_else(|| find_subdir_with_file(&apr_prefixes, "lib", "libapr-1.so"));

    let mut apu_prefixes: Vec<PathBuf> = Vec::new();
    if let Ok(v) = env::var("SVNAGENT_APR_UTIL_PREFIX") {
        apu_prefixes.push(PathBuf::from(v));
    }
    if let Some(p) = brew_prefix("apr-util") {
        apu_prefixes.push(p);
    }
    for cand in ["/opt/homebrew/opt/apr-util", "/usr/local/opt/apr-util", "/opt/local", "/usr/local", "/usr"] {
        apu_prefixes.push(PathBuf::from(cand));
    }
    let apu_include = if let Ok(v) = env::var("SVNAGENT_APR_UTIL_INCLUDE_DIR") {
        PathBuf::from(v)
    } else {
        find_subdir_with_file(&apu_prefixes, "include/apr-1", "apu.h")
            .or_else(|| find_subdir_with_file(&apu_prefixes, "include", "apu.h"))
            .unwrap_or_else(|| panic!("APR-util headers (apu.h) not found. Install apr-util or set SVNAGENT_APR_UTIL_INCLUDE_DIR."))
    };
    let apu_lib_dir = find_subdir_with_file(&apu_prefixes, "lib", "libaprutil-1.dylib")
        .or_else(|| find_subdir_with_file(&apu_prefixes, "lib", "libaprutil-1.so"));

    let fallback_bin = svn_bin_dir_fallback();
    let svn_bin_dir = prefixes
        .iter()
        .map(|p| p.join("bin"))
        .find(|d| d.join("svn").is_file())
        .unwrap_or_else(|| PathBuf::from(&fallback_bin));
    println!("cargo:rustc-env=SVNAGENT_DEFAULT_SVN_BIN={}", svn_bin_dir.display());
    println!("cargo:rerun-if-env-changed=SVNAGENT_SVN_PREFIX");
    println!("cargo:rerun-if-env-changed=SVNAGENT_SVN_INCLUDE_DIR");
    println!("cargo:rerun-if-env-changed=SVNAGENT_SVN_LIB_DIR");
    println!("cargo:rerun-if-env-changed=SVNAGENT_APR_PREFIX");
    println!("cargo:rerun-if-env-changed=SVNAGENT_APR_INCLUDE_DIR");
    println!("cargo:rerun-if-env-changed=SVNAGENT_APR_UTIL_PREFIX");
    println!("cargo:rerun-if-env-changed=SVNAGENT_APR_UTIL_INCLUDE_DIR");
    println!("cargo:rerun-if-env-changed=SVNAGENT_SVN_BIN");

    println!("cargo:rustc-link-search=native={}", svn_lib.display());
    for lib in [
        "svn_client-1",
        "svn_ra-1",
        "svn_wc-1",
        "svn_delta-1",
        "svn_diff-1",
        "svn_subr-1",
    ] {
        if target_os == "macos" {
            println!("cargo:rustc-link-lib=dylib={}", lib);
        } else {
            println!("cargo:rustc-link-lib={}", lib);
        }
    }
    if let Some(d) = &apr_lib_dir {
        println!("cargo:rustc-link-search=native={}", d.display());
    }
    if let Some(d) = &apu_lib_dir {
        println!("cargo:rustc-link-search=native={}", d.display());
    }
    if target_os == "macos" {
        println!("cargo:rustc-link-lib=dylib=apr-1");
        println!("cargo:rustc-link-lib=dylib=aprutil-1");
        for rpath in std::iter::once(&svn_lib).chain(apr_lib_dir.iter()).chain(apu_lib_dir.iter()) {
            println!("cargo:rustc-link-arg=-Wl,-rpath,{}", rpath.display());
        }
    } else {
        println!("cargo:rustc-link-lib=apr-1");
        println!("cargo:rustc-link-lib=aprutil-1");
    }

    let _ = out_dir;
    // Do NOT include native/include on non-Windows: it contains Win32-generated apr.h/apu.h
    // whose type layouts and macros are ABI-incompatible with Unix APR.
    let mut build = cc::Build::new();
    build
        .cpp(true)
        .std("c++17")
        .file("native/shim_core.cpp")
        .file("native/shim_commit.cpp")
        .include(&svn_include)
        .include(&apr_include)
        .include(&apu_include)
        .warnings(false);
    build.flag_if_supported("-Wno-deprecated-declarations");
    build.compile("svn_agent_shim");
}

fn svn_bin_dir_fallback() -> String {
    if let Ok(path) = env::var("PATH") {
        for d in env::split_paths(&path) {
            if d.join("svn").is_file() {
                return d.to_string_lossy().to_string();
            }
        }
    }
    "/usr/bin".to_string()
}

fn main() {
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    if target_os != "windows" {
        configure_unix_svn(&out_dir, &target_os);
        emit_common_build_metadata();
        return;
    }

    let mut svn_bin = env::var("SVNAGENT_SVN_BIN").unwrap_or_else(|_| r"C:\Program Files\TortoiseSVN\bin".to_string());
    let mut search_dirs = vec![PathBuf::from(&svn_bin)];
    for sub in [

        r"C:\Program Files\Subversion\bin",
    ] {
        search_dirs.push(PathBuf::from(sub));
    }
    if let Ok(p) = env::var("PATH") {
        for d in env::split_paths(&p) {
            search_dirs.push(d);
        }
    }
    for d in &search_dirs {
        if d.join("libsvn_tsvn.dll").is_file() {
            svn_bin = d.to_string_lossy().to_string();
            break;
        }
    }

    for (dll, lib) in [
        ("libsvn_tsvn.dll", "libsvn_tsvn.lib"),
        ("libapr_tsvn.dll", "libapr_tsvn.lib"),
        ("libaprutil_tsvn.dll", "libaprutil_tsvn.lib"),
    ] {
        let dll_path = PathBuf::from(&svn_bin).join(dll);
        assert!(dll_path.is_file(), "missing {}", dll_path.display());
        let exports = read_pe_exports(&dll_path);
        let def_path = out_dir.join(format!("{}.def", lib));
        let content = format!("LIBRARY {}\nEXPORTS\n{}\n", dll, exports.join("\n"));
        fs::write(&def_path, content).unwrap();
        make_import_lib(&def_path, &out_dir.join(lib));
    }

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=libsvn_tsvn");
    println!("cargo:rustc-link-lib=libapr_tsvn");
    println!("cargo:rustc-link-lib=libaprutil_tsvn");
    println!("cargo:rustc-link-lib=Ws2_32");
    println!("cargo:rustc-link-lib=Advapi32");
    println!("cargo:rustc-link-lib=Crypt32");
    println!("cargo:rustc-link-lib=Secur32");
    println!("cargo:rustc-link-lib=Shell32");
    println!("cargo:rustc-env=SVNAGENT_DEFAULT_SVN_BIN={}", svn_bin);
    println!("cargo:rerun-if-env-changed=SVNAGENT_SVN_BIN");

    cc::Build::new()
        .cpp(true)
        .std("c++17")
        .file("native/shim_core.cpp")
        .file("native/shim_commit.cpp")
        .include("native/include")
        .flag("/EHsc")
        .flag("/bigobj")
        .warnings(false)
        .define("_CRT_SECURE_NO_WARNINGS", None)
        .compile("svn_agent_shim");

    emit_common_build_metadata();
}

fn emit_common_build_metadata() {
    println!("cargo:rerun-if-changed=native/shim_core.cpp");
    println!("cargo:rerun-if-changed=native/shim_commit.cpp");
    println!("cargo:rerun-if-changed=native/shim_internal.h");
    println!("cargo:rerun-if-changed=src/review/ui.html");
    println!("cargo:rerun-if-changed=src/review/bundle_ui.js");

    // Code fingerprint for daemon build_id matching so stale daemon processes are never reused after source edits.
    let mut code_hash: u64 = 1469598103934665603;
    let mut src_files: Vec<PathBuf> = Vec::new();
    collect_files_rec(&PathBuf::from("src"), &mut src_files);
    for entry in ["native/shim_core.cpp", "native/shim_commit.cpp", "native/shim_internal.h"] {
        src_files.push(PathBuf::from(entry));
    }
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=native/include");
        collect_files_rec(&PathBuf::from("native/include"), &mut src_files);
    }
    src_files.sort();
    for p in &src_files {
        if let Ok(bytes) = fs::read(p) {
            for &b in p.to_string_lossy().as_bytes().iter().chain(bytes.iter()) {
                code_hash = (code_hash ^ b as u64).wrapping_mul(1099511628211);
            }
        }
        println!("cargo:rerun-if-changed={}", p.display());
    }
    println!("cargo:rustc-env=SVNAGENT_CODE_HASH={:016x}", code_hash);

    // Build-time JS syntax check for embedded review UI (only if node is available)
    if let Ok(mut html) = std::fs::read_to_string("src/review/ui.html") {
        if let Ok(bundle_js) = std::fs::read_to_string("src/review/bundle_ui.js") {
            let safe_js = bundle_js.replace("</script", "<\\/script").replace("<!--", "<\\!--");
            html = html.replace("// __BUNDLE_UI_JS_PLACEHOLDER__", &safe_js);
        }
        if let (Some(a), Some(b)) = (html.find("<script>"), html.rfind("</script>")) {
            let js = &html[a + 8..b];
            if let Ok(tmp) = std::env::var("OUT_DIR") {
                let p = PathBuf::from(tmp).join("review_ui_check.js");
                if std::fs::write(&p, js).is_ok() {
                    if let Ok(out) = std::process::Command::new("node").arg("--check").arg(&p).output() {
                        if !out.status.success() {
                            panic!(
                                "Embedded review UI JavaScript syntax error:\n{}",
                                String::from_utf8_lossy(&out.stderr)
                            );
                        }
                    }
                }
            }
        }
    }
    if let Ok(js) = std::fs::read_to_string("src/review/viz_ui.js") {
        if let Ok(tmp) = std::env::var("OUT_DIR") {
            let p = PathBuf::from(tmp).join("viz_ui_check.js");
            if std::fs::write(&p, js).is_ok() {
                if let Ok(out) = std::process::Command::new("node").arg("--check").arg(&p).output() {
                    if !out.status.success() {
                        panic!(
                            "Embedded Codex visualize JS syntax error:\n{}",
                            String::from_utf8_lossy(&out.stderr)
                        );
                    }
                }
            }
        }
    }
}

fn collect_files_rec(dir: &Path, out: &mut Vec<PathBuf>) {
    if let Ok(rd) = fs::read_dir(dir) {
        for ent in rd.flatten() {
            let p = ent.path();
            if p.is_dir() {
                collect_files_rec(&p, out);
            } else if matches!(p.extension().and_then(|s| s.to_str()), Some("rs" | "cpp" | "h" | "html" | "js")) {
                out.push(p);
            }
        }
    }
}
