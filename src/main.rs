#![recursion_limit = "256"]
#![allow(dead_code, unused_imports, non_snake_case)]
mod cache;
mod compare;
mod commit_plan;
mod config;
mod daemon;
mod eol_guard;
mod engine;
mod ffi;
mod log_guard;
mod mcp;
mod merge;
mod path_filter;
mod remote_tree;
mod review;
mod search;
mod tools;
mod wcdb;

use clap::{Parser, Subcommand};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use cache::default_data_dir;

#[derive(Parser)]
#[command(
    name = "svn-agent",
    version,
    about = "Zero-checkout, high-speed SVN remote client & AI agent bridge (native Rust + libsvn RA)"
)]
struct Cli {
    /// Repository root URL (defaults to config.json repo_root or SVNAGENT_REPO_ROOT; full URLs work without it)
    #[arg(long, global = true)]
    repo_root: Option<String>,

    /// Data/cache directory (defaults to %LOCALAPPDATA%\\SvnCliForAgent on Windows, ~/Library/Application Support/SvnCliForAgent on macOS)
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,

    /// Connect to resident daemon for instant shared RA sessions & warm caches (auto-starts daemon if needed)
    #[arg(long, global = true)]
    daemon: bool,

    /// Print compact JSON instead of pretty JSON
    #[arg(long, global = true)]
    compact: bool,

    /// Print timing info to stderr
    #[arg(long, global = true)]
    timing: bool,

    #[command(subcommand)]
    cmd: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Cat a remote file URL (or relative path inside repo)
    Cat {
        url: String,
        #[arg(short = 'r', long, default_value = "-1", allow_hyphen_values = true)]
        rev: i64,
        #[arg(long, default_value = "1")]
        line_start: i64,
        #[arg(long, default_value = "0")]
        line_count: i64,
        /// Write raw bytes to stdout without JSON wrapper
        #[arg(long)]
        raw: bool,
    },
    /// Read many remote file URLs in parallel (space separated, or '-' to read list from stdin)
    CatMany {
        urls: Vec<String>,
        #[arg(long, default_value = "-1")]
        rev: i64,
    },
    /// List remote directory entries (non-recursive, instant)
    Ls {
        url: String,
        #[arg(short = 'r', long, default_value = "-1")]
        rev: i64,
    },
    /// Stat remote file or directory
    Info {
        url: String,
        #[arg(short = 'r', long, default_value = "-1")]
        rev: i64,
    },
    /// List properties of a remote directory or file
    Proplist {
        url: String,
        #[arg(short = 'r', long, default_value = "-1")]
        rev: i64,
    },
    /// Remote commit log
    Log {
        url: String,
        #[arg(long, default_value = "-1")]
        #[arg(short = 'r', long, default_value = "-1")]
        start_rev: i64,
        #[arg(long, default_value = "-1")]
        end_rev: i64,
        #[arg(short = 'l', long, default_value = "20")]
        limit: i32,
        #[arg(long)]
        paths: bool,
    },
    /// Remote unified diff
    Diff {
        url1: String,
        url2: Option<String>,
        #[arg(long)]
        rev1: Option<i64>,
        #[arg(long)]
        rev2: Option<i64>,
        #[arg(long)]
        change_rev: Option<i64>,
        #[arg(long, default_value = "3")]
        depth: i32,
    },
    /// Blame remote file
    Blame {
        url: String,
        #[arg(long, default_value = "-1")]
        start_rev: i64,
        #[arg(long, default_value = "-1")]
        end_rev: i64,
    },
    /// Regex grep across remote SVN files without full checkout
    Grep {
        url: String,
        pattern: String,
        #[arg(long)]
        ext: Option<String>,
        #[arg(long)]
        path_pattern: Option<String>,
        /// Max candidate files to scan (0 = unlimited, never silently truncate cross-directory hits)
        #[arg(long, default_value = "0")]
        max_files: usize,
        #[arg(long, default_value = "200")]
        max_hits: usize,
        /// Max subdirectory depth to descend (0 = unlimited)
        #[arg(long, default_value = "0")]
        max_depth_dirs: usize,
        /// Skip files larger than this many bytes before downloading (default 2 MiB, 0 = unlimited)
        #[arg(long, default_value = "2097152")]
        max_file_size: i64,
        /// Include binary-extension files and files containing NUL bytes
        #[arg(long, default_value = "false")]
        include_binary: bool,
        /// Directory names to skip (repeatable)
        #[arg(long = "exclude-dir")]
        exclude_dirs: Vec<String>,
        /// Revision to scan (-1 = HEAD)
        #[arg(short = 'r', long, default_value = "-1")]
        rev: i64,
        /// Max milliseconds for candidate enumeration before returning partial results (0 = unlimited)
        #[arg(long, default_value = "25000")]
        enum_time_budget_ms: u64,
        /// File content read mode: auto/ra (default: parallel RA per file) or stream (opt-in directory svndiff streaming)
        #[arg(long, default_value = "auto")]
        read_mode: String,
        /// Explicit opt-in to skip auto-generated data table directories (data/, Lib, Doc, openspec, pycharm_debug)
        #[arg(long, default_value = "false")]
        code_only: bool,
        #[arg(long, default_value = "false")]
        case_insensitive: bool,
    },
    /// Fast cross-branch / cross-URL compare for files or directories (server-side summarize + parallel fetch)
    Compare {
        url1: String,
        url2: Option<String>,
        /// Subdirectory name or relative path to align and compare inside url1/url2 base dirs
        #[arg(long)]
        subpath: Option<String>,
        #[arg(long)]
        rev1: Option<i64>,
        #[arg(long)]
        rev2: Option<i64>,
        #[arg(long, default_value = "infinity")]
        depth: String,
        #[arg(long, default_value = "auto")]
        mode: String,
        #[arg(long)]
        ignore_props: bool,
        #[arg(long, default_value = "200")]
        max_fulltext_files: usize,
        /// Return diffs in JSON output
        #[arg(long, default_value = "false")]
        with_diff: bool,
        /// Produce a read-only branch_compare review sheet and open browser UI
        #[arg(long)]
        review: bool,
        /// Do not auto-open browser when --review is used
        #[arg(long)]
        no_open: bool,
        /// Custom output path for the exported self-contained HTML review bundle
        #[arg(long = "html-out")]
        html_out: Option<String>,
    },
    /// Find files/directories by name regex via parallel remote ls (zero checkout)
    FindPaths {
        url: String,
        pattern: String,
        #[arg(long, default_value = "6")]
        max_depth: usize,
        #[arg(long, default_value = "50")]
        max_results: usize,
        #[arg(long)]
        exclude_dirs: Vec<String>,
        #[arg(long)]
        ext: Option<String>,
    },
    /// Edit a remote file directly without checkout (dry_run defaults to true unless --commit)
    Edit {
        url: String,
        #[arg(long)]
        old: Option<String>,
        #[arg(long)]
        new: Option<String>,
        #[arg(long)]
        regex: Option<String>,
        /// Read full new file content from a local file path, or '-' for stdin
        #[arg(long)]
        from_file: Option<String>,
        #[arg(long)]
        expected_rev: Option<i64>,
        #[arg(long)]
        commit: bool,
        /// Produce a pre-commit review sheet and open browser UI (never commits directly)
        #[arg(long)]
        review: bool,
        /// Commit message (defaults to configured placeholder or "svn-agent edit")
        #[arg(long)]
        message: Option<String>,
        /// Read UTF-8 (without BOM) commit message from a file (preferred for Chinese logs; rejects BOM/GBK/UTF-16/.ps1)
        #[arg(long = "message-file", alias = "log-file")]
        message_file: Option<String>,
    },
    /// Commit a JSON array of zero-WC operations
    Commit {
        #[arg(long)]
        base_url: Option<String>,
        /// JSON string of ops array, or @path/to/ops.json, or '-' for stdin
        #[arg(long)]
        ops: String,
        /// UTF-8 commit message (native libsvn UTF-8 write; never passes through OS console code pages)
        #[arg(long)]
        message: Option<String>,
        /// Read UTF-8 (without BOM) commit message from a file (takes precedence over --message; write via Python open(p,'wb').write(msg.encode('utf-8')), never via .ps1)
        #[arg(long = "message-file", alias = "log-file")]
        message_file: Option<String>,
        #[arg(long)]
        dry_run: bool,
        /// Produce a pre-commit review sheet and open browser UI (never commits directly)
        #[arg(long)]
        review: bool,
    },
    /// Merge revisions from source URL to destination URL (zero checkout by default)
    Merge {
        #[arg(long)]
        src: String,
        #[arg(long)]
        dst: String,
        /// Comma separated revisions e.g. 12001,12002
        #[arg(long)]
        revs: Option<String>,
        #[arg(long)]
        issue: Option<String>,
        #[arg(long, default_value = "zero_wc")]
        mode: String,
        #[arg(long, default_value = "postpone")]
        resolve_policy: String,
        /// Perform commit (otherwise dry-run preview)
        #[arg(long)]
        commit: bool,
        #[arg(long)]
        dry_run: bool,
        /// Produce a merge review sheet (including conflicts) and open browser UI
        #[arg(long)]
        review: bool,
        /// Commit message (defaults to configured placeholder or "svn-agent merge")
        #[arg(long)]
        message: Option<String>,
        /// Read UTF-8 (without BOM) commit message from a file (takes precedence over --message)
        #[arg(long = "message-file", alias = "log-file")]
        message_file: Option<String>,
    },
    /// Fix an existing garbled or wrong SVN commit log (svn:log revprop) via native UTF-8 RA revprop calls (zero temp files)
    FixLog {
        /// Any readable repository or subtree URL in the repository (RA session anchor)
        #[arg(long, short = 'u')]
        url: String,
        /// Revision number whose svn:log to fix
        #[arg(long, short = 'r')]
        rev: i64,
        /// Correct UTF-8 commit message
        #[arg(long)]
        message: Option<String>,
        /// Path to a UTF-8 WITHOUT BOM message file (takes precedence over --message)
        #[arg(long = "message-file", alias = "log-file")]
        message_file: Option<String>,
        /// Automatically restore reversible mojibake when no --message/--message-file is given (default true; use --auto=false to disable)
        #[arg(long, default_value_t = true, num_args = 0..=1, default_missing_value = "true", action = clap::ArgAction::Set)]
        auto: bool,
        /// Preview proposed log without writing revprop
        #[arg(long)]
        dry_run: bool,
    },
    /// Find revisions matching a Redmine issue on source URL
    FindRevs {
        url: String,
        issue: String,
        /// Max revision-number span to scan backwards from HEAD (parallel bucketed & cached). Default 12000.
        #[arg(long, default_value = "12000")]
        scan_limit: i32,
        /// Explicit oldest revision to scan (overrides scan_limit span when given)
        #[arg(long)]
        from_rev: Option<i64>,
        /// Explicit newest revision to scan (defaults to HEAD)
        #[arg(long)]
        to_rev: Option<i64>,
    },
    /// Local WC cache info
    LocalWcs,
    /// Cache statistics
    Stats,
    /// MCP stdio server for AI agents (Codex / Claude Code / Cursor)
    Mcp {
        /// Forward tool calls to resident daemon if running
        #[arg(long)]
        daemon: bool,
    },
    /// Resident daemon (keeps libsvn RA sessions & caches hot in memory)
    Daemon {
        #[command(subcommand)]
        action: DaemonAction,
    },
    /// Call an internal tool by JSON arguments (for scripting/benchmarks)
    Call {
        tool: String,
        /// JSON object arguments, or @file.json, or '-' for stdin
        args: Option<String>,
    },
    /// Pre-commit diff review artifacts and local browser UI
    Review {
        #[command(subcommand)]
        action: ReviewAction,
    },
}

#[derive(Subcommand)]
enum ReviewAction {
    /// Create a review sheet and open browser UI (kind: edit | ops | merge | sparse_wc_merge | wc_local)
    Create {
        #[arg(long, default_value = "")]
        kind: String,
        #[arg(long)]
        url: Option<String>,
        #[arg(long)]
        old: Option<String>,
        #[arg(long)]
        new: Option<String>,
        #[arg(long)]
        from_file: Option<String>,
        #[arg(long)]
        base_url: Option<String>,
        #[arg(long)]
        ops: Option<String>,
        #[arg(long)]
        src: Option<String>,
        #[arg(long)]
        dst: Option<String>,
        #[arg(long)]
        revs: Option<String>,
        #[arg(long)]
        issue: Option<String>,
        #[arg(long)]
        wc_path: Option<String>,
        #[arg(long, default_value = "zero_wc")]
        mode: String,
        #[arg(long, default_value = "")]
        title: String,
        #[arg(long)]
        message: Option<String>,
        /// Read UTF-8 (without BOM) commit message from a file (takes precedence over --message)
        #[arg(long = "message-file", alias = "log-file")]
        message_file: Option<String>,
        /// Do not auto-open browser
        #[arg(long)]
        no_open: bool,
        /// Custom output path for the self-contained HTML review bundle
        #[arg(long = "html-out")]
        html_out: Option<String>,
        /// For wc_local: only include these local files (comma-separated relative paths or filenames)
        #[arg(long = "include-files")]
        include_files: Option<String>,
    },
    /// List review artifacts
    List {
        #[arg(long, default_value = "50")]
        limit: usize,
        #[arg(long)]
        state: Option<String>,
    },
    /// Show review detail (with diffs)
    Show {
        id: Option<String>,
        /// Path to a self-contained .html review bundle
        #[arg(long = "file")]
        file: Option<String>,
        /// Omit diffs and only show summary
        #[arg(long, default_value = "false")]
        brief: bool,
        /// Verify review content_sha256 matches what was reviewed on screen
        #[arg(long = "expect-sha256")]
        expect_sha256: Option<String>,
    },
    /// Open the self-contained diff HTML for a review (file://); omit id/file to list pending reviews on stdout
    Open {
        id: Option<String>,
        /// Open a self-contained .html review bundle directly (file://, no server needed)
        #[arg(long = "file")]
        file: Option<String>,
        /// Do not open the browser; only print review_url and review_html_path
        #[arg(long)]
        no_open: bool,
    },
    /// Run server-side transaction dry-run (0 writes)
    DryRun {
        id: Option<String>,
        /// Path to a self-contained .html review bundle
        #[arg(long = "file")]
        file: Option<String>,
        #[arg(long)]
        message: Option<String>,
        /// Read UTF-8 (without BOM) message file (takes precedence over --message)
        #[arg(long = "message-file", alias = "log-file")]
        message_file: Option<String>,
        #[arg(long = "expect-sha256")]
        expect_sha256: Option<String>,
        #[arg(long)]
        files: Option<String>,
    },
    /// Export a self-contained single-file HTML review bundle
    Export {
        id: Option<String>,
        /// Input HTML bundle to re-export
        #[arg(long = "file")]
        file: Option<String>,
        #[arg(long)]
        out: Option<String>,
    },
    /// Export a Codex Visualize inline fragment and print its visualize reference token
    Visualize {
        id: Option<String>,
        /// Path to a self-contained .html review bundle
        #[arg(long = "file")]
        file: Option<String>,
        /// Codex thread id (defaults to CODEX_THREAD_ID / CODEX_SESSION_ID)
        #[arg(long = "thread-id")]
        thread_id: Option<String>,
    },
    /// Commit a reviewed HTML bundle or review ID
    Commit {
        id: Option<String>,
        /// Path to a self-contained .html review bundle
        #[arg(long = "file")]
        file: Option<String>,
        #[arg(long)]
        message: Option<String>,
        /// Read UTF-8 (without BOM) message file (takes precedence over --message)
        #[arg(long = "message-file", alias = "log-file")]
        message_file: Option<String>,
        /// Comma-separated file IDs (f1,f3) or paths to include (HTML bundle commit)
        #[arg(long)]
        files: Option<String>,
        #[arg(long, default_value = "false")]
        approve_first: bool,
        #[arg(long, default_value = "false")]
        allow_placeholder_message: bool,
        #[arg(long, default_value = "false")]
        force_recommit: bool,
        /// Expected content_sha256 from a reviewed HTML page
        #[arg(long = "expect-sha256")]
        expect_sha256: Option<String>,
    },
    /// Check or stop legacy standalone review HTTP servers from older versions (no server can be started)
    Server {
        #[command(subcommand)]
        action: ReviewServerAction,
    },
}

#[derive(Subcommand)]
enum ReviewServerAction {
    Status,
    Stop,
}

#[derive(Subcommand)]
enum DaemonAction {
    Run,
    Start,
    Stop,
    Status,
}

fn read_text_arg(s: &str) -> Result<String, String> {
    if s == "-" {
        let mut buf = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut buf).map_err(|e| e.to_string())?;
        Ok(log_guard::normalize_log_newlines(&buf))
    } else if let Some(path) = s.strip_prefix('@') {
        let bytes = std::fs::read(path).map_err(|e| format!("read {} failed: {}", path, e))?;
        log_guard::decode_message_bytes_strict(&bytes, path)
    } else {
        Ok(log_guard::normalize_log_newlines(s))
    }
}

/// Resolve CLI --message / --message-file (and legacy @file / '-' stdin) into a UTF-8 message string.
fn resolve_cli_message(message: &Option<String>, message_file: &Option<String>, fallback: Option<String>) -> Result<Option<String>, String> {
    if let Some(mf) = message_file.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(Some(log_guard::read_message_file_strict(mf)?));
    }
    if let Some(m) = message {
        if m == "-" || m.starts_with('@') {
            return Ok(Some(read_text_arg(m)?));
        }
        return Ok(Some(log_guard::normalize_log_newlines(m)));
    }
    Ok(fallback.map(|m| log_guard::normalize_log_newlines(&m)))
}

fn print_value(v: &Value, compact: bool) {
    if compact {
        println!("{}", serde_json::to_string(v).unwrap_or_default());
    } else {
        println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
    }
}

fn main() {
    // Ensure stdin/stdout binary mode on Windows so cat --raw and MCP binary pipes are never CRLF-mangled.
    #[cfg(windows)]
    unsafe {
        unsafe extern "system" {
            fn GetStdHandle(nStdHandle: i32) -> *mut std::ffi::c_void;
            fn SetStdHandle(nStdHandle: i32, handle: *mut std::ffi::c_void) -> i32;
            fn _setmode(fd: i32, mode: i32) -> i32;
        }
        let _ = (GetStdHandle, SetStdHandle);
        _setmode(0, 0x8000); // _O_BINARY
        _setmode(1, 0x8000);
        _setmode(2, 0x8000);
    }

    let cli = Cli::parse();
    let data_dir = cli.data_dir.clone().unwrap_or_else(default_data_dir);
    let t_start = Instant::now();

    let result: Result<Value, String> = run(&cli, &data_dir);
    match result {
        Ok(v) => {
            if !v.is_null() {
                print_value(&v, cli.compact);
                if cli.timing {
                    eprintln!("[svn-agent] total wall time: {:.1} ms", t_start.elapsed().as_secs_f64() * 1000.0);
                }
            }
        }
        Err(e) => {
            let err_obj = json!({"ok": false, "error": e});
            eprintln!("{}", serde_json::to_string(&err_obj).unwrap_or_else(|_| e.clone()));
            std::process::exit(1);
        }
    }
}

fn run(cli: &Cli, data_dir: &PathBuf) -> Result<Value, String> {
    // Non-engine subcommands
    match &cli.cmd {
        Commands::Mcp { daemon } => {
            let use_daemon = *daemon || cli.daemon;
            mcp::run_mcp(cli.repo_root.clone(), Some(data_dir.clone()), use_daemon)?;
            return Ok(Value::Null);
        }
        Commands::Daemon { action } => {
            return match action {
                DaemonAction::Run => {
                    daemon::run_daemon(cli.repo_root.clone(), data_dir.clone())?;
                    Ok(json!({"stopped": true}))
                }
                DaemonAction::Start => {
                    let ok = daemon::ensure_daemon_running(cli.repo_root.as_deref(), data_dir);
                    Ok(json!({"running": ok, "status": daemon::daemon_status(data_dir)}))
                }
                DaemonAction::Stop => daemon::stop_daemon(data_dir),
                DaemonAction::Status => Ok(daemon::daemon_status(data_dir)),
            };
        }
        Commands::Review { action } => match action {
            ReviewAction::Server { action } => {
                return match action {
                    ReviewServerAction::Status => Ok(review::server::review_status_value(data_dir)),
                    ReviewServerAction::Stop => Ok(review::server::stop_review_server(data_dir)),
                };
            }
            _ => {}
        },
        _ => {}
    }

    // For Cat --raw, write exact file bytes directly (no UTF-8 lossy conversion so binary files stay byte-exact).
    if let Commands::Cat { url, rev, line_start, line_count, raw: true } = &cli.cmd {
        let engine = engine::SvnEngine::new(cli.repo_root.clone(), Some(data_dir.clone()))?;
        let (bytes, _eff_rev, _meta, _src) = engine.cat(url, *rev)?;
        let out_bytes = if *line_count > 0 || *line_start > 1 {
            let text = String::from_utf8_lossy(&bytes);
            let lines: Vec<&str> = text.split('\n').collect();
            let ls = (*line_start).max(1) as usize - 1;
            let ls = ls.min(lines.len());
            let le = if *line_count > 0 { (ls + *line_count as usize).min(lines.len()) } else { lines.len() };
            lines[ls..le].join("\n").into_bytes()
        } else {
            bytes
        };
        use std::io::Write;
        std::io::stdout().write_all(&out_bytes).map_err(|e| e.to_string())?;
        std::io::stdout().flush().ok();
        return Ok(Value::Null);
    }

    let (tool_name, args) = build_tool_args(&cli.cmd, data_dir)?;
    dispatch_via_best_route(cli, data_dir, tool_name, &args)
}

fn dispatch_via_best_route(cli: &Cli, data_dir: &PathBuf, tool_name: &str, args: &Value) -> Result<Value, String> {
    let mut args = args.clone();
    if review::viz::is_codex_environment(&args) {
        if let Some(tid) = review::viz::resolve_thread_id(&args) {
            if let Some(obj) = args.as_object_mut() {
                obj.entry("_codex_thread_id".to_string()).or_insert(json!(tid));
            }
        }
    }
    if cli.daemon {
        let timeout = match tool_name {
            "grep" | "merge" | "commit" | "cat_many" | "compare" | "find_paths" | "review_create" | "review_visualize" => Duration::from_secs(300),
            _ => Duration::from_secs(60),
        };
        match daemon::try_daemon_tool(data_dir, tool_name, &args, timeout) {
            Ok(v) => return Ok(v),
            Err(_) => {
                let _ = daemon::ensure_daemon_running(cli.repo_root.as_deref(), data_dir);
                if let Ok(v) = daemon::try_daemon_tool(data_dir, tool_name, &args, timeout) {
                    return Ok(v);
                }
                // fall through to in-process execution
            }
        }
    }
    let engine = engine::SvnEngine::new(cli.repo_root.clone(), Some(data_dir.clone()))?;
    if tool_name == "local_wcs" || tool_name == "scan_local_wcs" {
        engine.scan_local_wcs(&[]);
    }
    tools::call_tool(&engine, tool_name, &args)
}

fn build_tool_args(cmd: &Commands, _data_dir: &PathBuf) -> Result<(&'static str, Value), String> {
    match cmd {
        Commands::Cat { url, rev, line_start, line_count, raw: _ } => Ok((
            "cat",
            json!({"url": url, "rev": rev, "line_start": line_start, "line_count": line_count}),
        )),
        Commands::CatMany { urls, rev } => {
            let mut list = urls.clone();
            if list.len() == 1 && list[0] == "-" {
                let txt = read_text_arg("-")?;
                list = txt.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
            }
            Ok(("cat_many", json!({"urls": list, "rev": rev})))
        }
        Commands::Ls { url, rev } => Ok(("ls", json!({"url": url, "rev": rev}))),
        Commands::Info { url, rev } => Ok(("info", json!({"url": url, "rev": rev}))),
        Commands::Proplist { url, rev } => Ok(("proplist", json!({"url": url, "rev": rev}))),
        Commands::Log { url, start_rev, end_rev, limit, paths } => Ok((
            "log",
            json!({"url": url, "start_rev": start_rev, "end_rev": end_rev, "limit": limit, "with_paths": paths}),
        )),
        Commands::Diff { url1, url2, rev1, rev2, change_rev, depth } => {
            let mut v = json!({
                "url1": url1,
                "url2": url2,
                "rev1": rev1.unwrap_or(-1),
                "rev2": rev2.unwrap_or(-1),
                "depth": depth,
            });
            if let Some(cr) = change_rev {
                v["change_rev"] = json!(cr);
            }
            Ok(("diff", v))
        }
        Commands::Blame { url, start_rev, end_rev } => {
            Ok(("blame", json!({"url": url, "start_rev": start_rev, "end_rev": end_rev})))
        }
        Commands::Grep { url, pattern, ext, path_pattern, max_files, max_hits, max_depth_dirs, max_file_size, include_binary, exclude_dirs, rev, enum_time_budget_ms, read_mode, code_only, case_insensitive } => Ok((
            "grep",
            json!({
                "url": url, "pattern": pattern, "ext": ext, "path_pattern": path_pattern,
                "max_files": max_files, "max_hits": max_hits, "max_depth_dirs": max_depth_dirs,
                "max_file_size": max_file_size, "include_binary": include_binary,
                "exclude_dirs": exclude_dirs, "rev": rev, "enum_time_budget_ms": enum_time_budget_ms,
                "read_mode": read_mode, "code_only": code_only,
                "case_insensitive": case_insensitive,
            }),
        )),
        Commands::Compare { url1, url2, subpath, rev1, rev2, depth, mode, ignore_props, max_fulltext_files, with_diff, review, no_open, html_out } => {
            Ok(("compare", json!({
                "url1": url1, "url2": url2, "subpath": subpath,
                "rev1": rev1.unwrap_or(-1), "rev2": rev2.unwrap_or(-1),
                "depth": depth, "mode": mode, "ignore_props": ignore_props,
                "max_fulltext_files": max_fulltext_files, "include_diffs": *with_diff,
                "review": review, "open": !no_open, "html_out": html_out,
            })))
        }
        Commands::FindPaths { url, pattern, max_depth, max_results, exclude_dirs, ext } => Ok((
            "find_paths",
            json!({"url": url, "pattern": pattern, "max_depth": max_depth, "max_results": max_results, "exclude_dirs": exclude_dirs, "ext": ext}),
        )),
        Commands::Edit { url, old, new, regex, from_file, expected_rev, commit, review, message, message_file } => {
            let cfg = crate::config::load_config(_data_dir);
            let default_msg = cfg.message_placeholder.clone().map(|p| format!("{} svn-agent remote edit", p)).unwrap_or_else(|| "svn-agent remote edit".into());
            let msg = resolve_cli_message(message, message_file, Some(default_msg))?.unwrap_or_default();
            let mut v = json!({
                "url": url,
                "old_text": old,
                "new_text": new.clone().unwrap_or_default(),
                "regex": regex,
                "expected_rev": expected_rev.unwrap_or(-1),
                "dry_run": if *review { true } else { !commit },
                "review": review,
                "open": true,
                "message": msg,
            });
            if let Some(fp) = from_file {
                let content = if fp == "-" {
                    read_text_arg("-")?
                } else {
                    std::fs::read_to_string(fp).map_err(|e| format!("read from_file {} failed: {}", fp, e))?
                };
                v["content"] = json!(content);
            }
            Ok(("edit", v))
        }
        Commands::Commit { base_url, ops, message, message_file, dry_run, review } => {
            let txt = read_text_arg(ops)?;
            let parsed: Value = serde_json::from_str(&txt).map_err(|e| format!("invalid ops JSON: {}", e))?;
            let bu = base_url.clone().or_else(|| crate::config::load_config(_data_dir).default_url.clone()).ok_or("commit --review/--dry-run requires --base-url (or set default_url in config.json)")?;
            let cfg = crate::config::load_config(_data_dir);
            let fallback = cfg.message_placeholder.clone().map(|p| format!("{} svn-agent commit", p)).unwrap_or_else(|| "svn-agent commit".into());
            let msg = resolve_cli_message(message, message_file, Some(fallback))?.unwrap_or_default();
            Ok(("commit", json!({"base_url": bu, "ops": parsed, "message": msg, "dry_run": dry_run, "review": review, "open": true})))
        }
        Commands::Merge { src, dst, revs, issue, mode, resolve_policy, commit, dry_run, review, message, message_file } => {
            let cfg = crate::config::load_config(_data_dir);
            let default_msg = cfg.message_placeholder.clone().map(|p| format!("{} svn-agent merge", p)).unwrap_or_else(|| "svn-agent merge".into());
            let msg = resolve_cli_message(message, message_file, Some(default_msg))?.unwrap_or_default();
            let mut v = json!({
                "src_url": src,
                "dst_url": dst,
                "mode": mode,
                "resolve_policy": resolve_policy,
                "commit": commit,
                "dry_run": *dry_run || !*commit || *review,
                "review": review,
                "open": true,
                "message": msg,
            });
            if let Some(rs) = revs {
                let nums: Vec<i64> = rs
                    .split(',')
                    .filter_map(|s| s.trim().parse::<i64>().ok())
                    .collect();
                v["revs"] = json!(nums);
            }
            if let Some(iss) = issue {
                v["issue"] = json!(iss);
            }
            Ok(("merge", v))
        }
        Commands::FindRevs { url, issue, scan_limit, from_rev, to_rev } => {
            let mut v = json!({"src_url": url, "issue": issue, "scan_limit": scan_limit});
            if let Some(fr) = from_rev { v["end_rev"] = json!(fr); }
            if let Some(tr) = to_rev { v["start_rev"] = json!(tr); }
            Ok(("find_merge_revs", v))
        }
        Commands::FixLog { url, rev, message, message_file, auto, dry_run } => {
            let mut v = json!({"url": url, "rev": rev, "auto": auto, "dry_run": dry_run});
            if let Some(mf) = message_file.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                // Resolve relative message_file against CLI invocation cwd (not daemon cwd)
                v["message_file"] = json!(std::fs::canonicalize(mf).map(|p| p.to_string_lossy().to_string()).unwrap_or_else(|_| mf.to_string()));
            } else if let Some(m) = message {
                if m == "-" || m.starts_with('@') {
                    v["message"] = json!(read_text_arg(m)?);
                } else {
                    v["message"] = json!(log_guard::normalize_log_newlines(m));
                }
            }
            Ok(("fix_log", v))
        }
        Commands::LocalWcs => Ok(("local_wcs", json!({}))),
        Commands::Stats => Ok(("stats", json!({}))),
        Commands::Call { tool, args } => {
            let obj: Value = match args {
                Some(s) => {
                    let txt = read_text_arg(s)?;
                    serde_json::from_str(&txt).map_err(|e| format!("invalid args JSON: {}", e))?
                }
                None => json!({}),
            };
            // Leak-free static name via mapping
            let mapped = crate::tools::dispatch_tool_name(tool.as_str(), &obj);
            let static_name: &'static str = match mapped {
                "cat" => "cat",
                "cat_many" => "cat_many",
                "ls" => "ls",
                "info" => "info",
                "log" => "log",
                "diff" => "diff",
                "diff_c" => "diff_c",
                "blame" => "blame",
                "proplist" => "proplist",
                "grep" => "grep",
                "compare" => "compare",
                "find_paths" => "find_paths",
                "edit" => "edit",
                "commit" => "commit",
                "merge" => "merge",
                "find_merge_revs" => "find_merge_revs",
                "local_wcs" => "local_wcs",
                "scan_local_wcs" => "scan_local_wcs",
                "stats" => "stats",
                "ping" => "ping",
                "clear_cache" => "clear_cache",
                other => {
                    // For custom tool names, execute directly via leaked string
                    Box::leak(other.to_string().into_boxed_str())
                }
            };
            Ok((static_name, obj))
        }
        Commands::Review { action } => match action {
            ReviewAction::Create { kind, url, old, new, from_file, base_url, ops, src, dst, revs, issue, wc_path, mode, title, message, message_file, no_open, html_out, include_files } => {
                let k = if kind.is_empty() {
                    if ops.is_some() { "ops" } else if dst.is_some() { "merge" } else if wc_path.is_some() { "wc_local" } else { "edit" }
                } else { kind.as_str() };
                let mut v = json!({
                    "kind": k, "mode": mode, "open": !no_open,
                });
                if !title.is_empty() { v["title"] = json!(title); }
                if let Some(inf) = include_files {
                    v["include_files"] = json!(inf.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect::<Vec<_>>());
                }
                if let Some(m) = resolve_cli_message(message, message_file, None)? { v["message"] = json!(m); }
                if let Some(u) = url { v["url"] = json!(u); }
                if let Some(o) = old { v["old_text"] = json!(o); }
                if let Some(n) = new { v["new_text"] = json!(n); }
                if let Some(fp) = from_file {
                    let content = read_text_arg(&format!("@{}", fp)).or_else(|_| if fp == "-" { read_text_arg("-") } else { std::fs::read_to_string(fp).map_err(|e| e.to_string()) })?;
                    v["content"] = json!(content);
                }
                if let Some(b) = base_url { v["base_url"] = json!(b); }
                if let Some(o) = ops {
                    v["ops"] = serde_json::from_str(&read_text_arg(o)?).map_err(|e| format!("ops JSON invalid: {}", e))?;
                }
                if let Some(s) = src { v["src_url"] = json!(s); }
                if let Some(d) = dst { v["dst_url"] = json!(d); }
                if let Some(r) = revs {
                    v["revs"] = json!(r.split(',').filter_map(|s| s.trim().parse::<i64>().ok()).collect::<Vec<i64>>());
                }
                if let Some(i) = issue { v["issue"] = json!(i); }
                if let Some(w) = wc_path { v["wc_path"] = json!(w); }
                if let Some(h) = html_out { v["html_out"] = json!(h); }
                Ok(("review_create", v))
            }
            ReviewAction::List { limit, state } => Ok(("review_list", json!({"limit": limit, "state": state}))),
            ReviewAction::Show { id, file, brief, expect_sha256 } => {
                let mut v = json!({"with_diff": !brief});
                if let Some(i) = id { v["review_id"] = json!(i); }
                if let Some(f) = file { v["review_file"] = json!(f); }
                if let Some(s) = expect_sha256 { v["expected_content_sha256"] = json!(s); }
                Ok(("review_get", v))
            }
            ReviewAction::Open { id, file, no_open } => {
                let mut v = json!({"open": !no_open});
                if let Some(i) = id { v["review_id"] = json!(i); }
                if let Some(f) = file { v["review_file"] = json!(f); }
                Ok(("review_open", v))
            }
            ReviewAction::Visualize { id, file, thread_id } => {
                let mut v = json!({});
                if let Some(i) = id { v["review_id"] = json!(i); }
                if let Some(f) = file { v["review_file"] = json!(f); }
                if let Some(t) = thread_id { v["codex_thread_id"] = json!(t); }
                Ok(("review_visualize", v))
            }
            ReviewAction::DryRun { id, file, message, message_file, expect_sha256, files } => {
                let mut v = json!({"message": message});
                if let Some(m) = resolve_cli_message(message, message_file, None)? { v["message"] = json!(m); }
                if let Some(i) = id { v["review_id"] = json!(i); }
                if let Some(f) = file { v["review_file"] = json!(f); }
                if let Some(s) = expect_sha256 { v["expected_content_sha256"] = json!(s); }
                if let Some(fl) = files {
                    v["included_files"] = json!(fl.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect::<Vec<_>>());
                }
                Ok(("review_dry_run", v))
            }
            ReviewAction::Export { id, file, out } => {
                let mut v = json!({});
                if let Some(i) = id { v["review_id"] = json!(i); }
                if let Some(f) = file { v["review_file"] = json!(f); }
                if let Some(o) = out { v["out"] = json!(o); }
                Ok(("review_export", v))
            }
            ReviewAction::Commit { id, file, message, message_file, files, approve_first, allow_placeholder_message, force_recommit, expect_sha256 } => {
                let mut v = json!({"approve_first": approve_first, "allow_placeholder_message": allow_placeholder_message, "force_recommit": force_recommit});
                if let Some(i) = id { v["review_id"] = json!(i); }
                if let Some(f) = file { v["review_file"] = json!(f); }
                if let Some(s) = expect_sha256 { v["expected_content_sha256"] = json!(s); }
                if let Some(m) = resolve_cli_message(message, message_file, None)? { v["message"] = json!(m); }
                if let Some(fl) = files {
                    v["included_files"] = json!(fl.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect::<Vec<_>>());
                }
                Ok(("review_commit", v))
            }
            ReviewAction::Server { .. } => unreachable!(),
        },
        _ => Err("unsupported command".into()),
    }
}
