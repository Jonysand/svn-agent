# AGENTS.md — svn-agent

本工程是一个**零工作副本（Zero-Checkout）SVN 远程客户端、MCP 服务与提交前代码审阅工作台**，面向 AI 编码 Agent。

## 技术栈与构建约束
- **纯 Rust + C++ 原生桥接**：严禁引入 Python 作为运行时依赖，严禁 fork `svn.exe` / `svnmucc.exe` 子进程（读取、提交、合并都直接调用原生 libsvn 的 RA / diff / merge / WC 接口）。
- 构建辅助：`py -3 build.py`（Windows 自动定位 `vswhere` 与 Windows SDK）；macOS / Linux 执行 `python3 build.py`（或直接 `cargo build --release`）。前置依赖：macOS 需 `brew install subversion`（Xcode/系统自带 svn 通常不含头文件）。
- 链接库：
  - Windows：`build.rs` 读取 `libsvn_tsvn.dll` / `libapr_tsvn.dll` / `libaprutil_tsvn.dll`（`%ProgramFiles%\TortoiseSVN\bin` 或 `SVNAGENT_SVN_BIN`）的 PE 导出表生成 `.lib`，头文件用 `native/include/`。
  - macOS：`build.rs` 查找 Homebrew（`/opt/homebrew`、`/usr/local`，可用 `SVNAGENT_SVN_PREFIX` 等环境变量覆盖）的 `libsvn_*-1.dylib`、`libapr-1`、`libaprutil-1`，**优先使用系统安装的 Subversion/APR 头文件**（切勿在 macOS 包含 `native/include` 下的 Win32 `apr.h`，否则 ABI 不匹配），自动添加 rpath 保证脱离 `DYLD_LIBRARY_PATH` 运行。
- 跨平台铁律：所有本地文件路径拼接用 `PathBuf::join`（禁止 `join(rel.replace('/', "\\"))`），传给 `libsvn` 的本地路径仅在 Windows 下转换分隔符（见 `src/ffi.rs` 的 `local_path_for_svn`）；`file://` URL 必须走 `review::path_to_file_url`（POSIX 下是 `file:///abs/path` 三斜杠）；打开 HTML 在 macOS 用 `open`、Linux 用 `xdg-open`、Windows 用 `ShellExecuteW`；默认数据目录 macOS 为 `~/Library/Application Support/SvnCliForAgent`。
- **测试禁止弹桌面浏览器**：测试脚本里的 `review_create` / `review open` 必须显式传 `open=False` 或 `--no-open`（macOS `open` 是异步交给 LaunchServices 的，测试 `finally` 删临时目录后浏览器才读文件会弹“找不到文件”）；CI/自动化环境也可设 `SVNAGENT_NO_OPEN=1` 全局抑制打开浏览器。
- **通用性铁律**：源码、测试与文档中**严禁硬编码任何特定公司/组织的内网 SVN 域名、内部路径、个人用户名或特定工单号格式**。仓库特定配置（默认仓库根、提交说明格式校验正则 `message_regex`、本地 WC 搜索目录等）统一放在仓库外的 `<data_dir>/config.json`（见 `src/config.rs`），通过环境变量覆盖。

## 重要开发铁律
1. **RA 编辑器会话纪律**：一旦 `svn_ra_get_commit_editor3` 开启编辑事务，在 `close_edit`/`abort_edit` 之前**绝对禁止在同一个 `svn_ra_session_t` 上调用 `svn_ra_stat`、`get_file`、`get_log2` 等非编辑器函数**（协议死锁）。所有预检必须在开启事务前批量预取进 `pre_stat_cache`（见 `native/shim_commit.cpp`）。
2. **SVN node kind 枚举**：`svn_node_file = 1`、`svn_node_dir = 2`。
3. **SVN 路径与 Session 基准**：
   - 提交编辑器 `add_file`/`open_file`/`open_directory` 接收的 `path` 必须是**相对 commit session URL** 的路径。
   - `commit_ops` 将 session 开在 `base_url` 上，传 base_url 相对路径（`src/engine.rs` 会确保 ops 落在 `base_url` 内）。
   - 只读路径通过 `Engine::with_session_at` 按目标 URL 所属 `repos_root` 池化 session，shim 内 `sh_resolve_url_to_relpaths` 负责相对 session URL 的路径转换。
   - **权限受限提交铁律（authz 父目录不可读场景）**：服务端常只授予 `/branches/branch_a`、`/trunk` 等子树读写权限，而不授予 `/branches` 或 `/` 本身的读权限。SVN 提交编辑器在事务根下执行 `open_directory("branches")` 会触发父目录读权限拒绝（`E175013`/`E170001`），但**直接把 session 开在可读子树 `A` 上（`open_root`）不会访问其父目录**。
     - 所有零 WC 提交统一走 `engine.commit_ops` / `commit_native_ops_with_authz_plan` + `src/commit_plan.rs` 自动规划授权事务根：若所有目标目录及其到公共根之间的**中间祖先目录均可读**，合并为**单个原子 revision**；若公共祖先不可读（或分属不同授权子树），自动按最深可读祖先链**拆分为最小数量的授权事务根分组**分别提交（每个分组内部仍为原子 revision）。
     - **禁止 Agent 为了绕开权限把 `base_url` 手工抬到 `/svn` 后失败后拆成多个 `wc_local` 审阅单**。跨分支改动直接建**一张 `kind="ops"` 审阅单**（`ops[].path` 传完整 URL 或相对 `base_url` 路径，HTML 统一展示 diff），提交引擎自动完成授权根拆分与汇总（返回 `split_by_authz: true`、`revisions: [...]`、`commit_base_urls`）。
     - **预检全回滚保证**：`dry_run=true` 时对所有分组分别执行服务端事务预检并全部 `abort_edit`；任一分组失败则整体返回 `dry_run_ok: false`，远端零写入。
     - **部分提交恢复**：正式提交时若前序子组成功、后续子组失败，引擎返回 `__PARTIAL_COMMIT__{...}` 结构化错误并附 `committed_file_urls`；`ReviewStore::commit_review`（含 `review_file` 渠道，自动重导出 HTML）会**自动将已提交成功的文件标记 `included=false`**，重试同一审阅单只会提交剩余未提交文件，绝不重复提交已入库内容。
     - `build_commit_ops_with_binary_opts` 构造提交 ops 时**一律使用 `files[].url` 绝对 URL**，不再使用相对 `base_url` 的 `path`（跨分支 `base_url` 下 `path` 可能是 URL 或深层相对路径，避免前缀错位）。
     - `merge.rs` 直接合并提交同样调用 `commit_native_ops_with_authz_plan`（以 `dst_url` 为基准），不得在 `repo_root` 直接开事务。
   - **零 WC EOL 归一化铁律（`src/eol_guard.rs`）**：所有零 WC 写入统一在 `engine.commit_native_ops_with_authz_plan_opts` 入口先执行 `eol_guard::apply_eol_guard`（在 `plan_groups` / RA 事务预演 / 正式提交之前，确保 `dry_run` 预演与正式提交行为一致）。
     - 转换必须调用 libsvn 原生函数（`shim_normalize_eol_to_repo_form` -> `svn_subst_eol_style_from_value` + `svn_subst_stream_translated_to_normal_form`，纯内存回调流 `svn_stream_copy3`），**绝不自己写死「仓库一律存 LF」**（libsvn 1.14 与 1.16 中 `svn:eol-style=CRLF` 的仓库 normal form 均直接存 CRLF，`native`/`LF` 均存 LF）。`repair` 对 `CRLF`/`LF`/`CR` 传 `true`、对 `native` 传 `false`，与官方 `svn commit` 一致。
     - 优先级：同一事务内的 `propset`/`propdel svn:eol-style` > 远端目标文件 `svn:eol-style`；远端属性按仓库根池键 `|eol_props_w<N>` 用固定 8 个专属会话并行 `proplist` 预取（避免按文件 URL 建池撑爆 `sessions` 缓存并驱逐业务会话），仓库根不可读时回退 `with_session_anchored`；文件不存在（`E160013`/`E200009`/`E175007` 或 `not found`）视为无属性；其他属性读取错误必须中止提交，绝不静默绕过。无 `svn:eol-style` 的文件保持原字节不动。
     - 显式二进制（`CommitOp::skip_eol_normalize = true`，由 `binary_md5` 或零 WC 二进制合并设置）保持原始字节不做 EOL 转换；若目标最终同时有二进制 `svn:mime-type`（非 `text/*`，同事务 `propset`/`propdel` 优先于远端属性）与 `svn:eol-style`，返回明确错误拒绝混淆提交。
     - 同一文件的内容与属性修改由 `shim_commit.cpp` 合并进单次 `open/add` → `props` → `close` 周期，EOL 保护在 `CommitOp` 阶段处理字节即可，无需改变编辑器调用顺序。
   - **提交日志（`svn:log`）UTF-8 乱码护栏铁律（`src/log_guard.rs`）**：
     - **严禁引导 Agent 直接执行 `svn commit -m "中文"`**（本机代码页 936/GBK 会产生乱码）。若必须调用外部 `svn` CLI，必须先用 Python 写 **UTF-8 无 BOM** 临时文件：`open(p,'wb').write(msg.encode('utf-8'))`（**禁止用 `.ps1` 脚本、`Out-File`、`>` 生成**），再执行 `svn commit <files> -F <p> --encoding UTF-8`（漏写 `--encoding UTF-8` 会写成 `ä¸­æ–‡` 乱码）。修复乱码 log 可用 `svn propset svn:log --revprop -r <REV> -F <file> --encoding UTF-8` 或原生 `svn-agent fix-log`。
     - svn-agent 所有提交/合并/审阅入口统一走 `log_guard::validate_log_text`（覆盖 `engine.commit_native_ops_with_authz_plan_opts`、`ffi::wc_commit`、`config::validate_commit_message`、`store.create_from_drafts` 与 `apply_client_patch`），拦截 BOM、NUL、`U+FFFD`、C1 控制符及经**可逆验证**确认的 `UTF-8→GBK` / `UTF-8→Latin-1/CP1252` 错码；**`dry_run` 和 `allow_placeholder_message=true` 均不得绕过**。正常中文严禁误伤（改动检测阈值必须跑 `log_guard` 单测）。
     - **原生 UTF-8 直写 + `message_file` 支持**：MCP `message_file` 参数与 CLI `--message-file` 支持读取 UTF-8 **无 BOM** 文件（`log_guard::read_message_file_strict` 严格拒绝 BOM、UTF-16、GBK/ANSI、NUL 与 `.ps1`），进程内以 UTF-8 直传 libsvn `revprop_table` / `log_msg_func3`（不经控制台代码页）。
     - **提交后回读验证与自动修复**：非 `dry_run` 提交返回 `log_verification`，在进程内回读 `svn:log` 原始字节比对，被改写时用 `shim_rev_prop_set`（`svn_ra_change_rev_prop2` / `svn_client_revprop_set2`）原子修复并二次回读；绝不因校验报错让上层误判提交失败而重试。
     - **乱码 log 修复工具（`fix-log` / `svn_fix_log`）**：通过 RA `svn_ra_rev_prop` / `svn_ra_change_rev_prop2` 直接读写 UTF-8 原始字节（零临时文件），支持 `message` / `message_file` 显式指定或 `auto=true` 可逆自动还原；含 `U+FFFD` 等不可无损还原的错码绝不盲目覆盖。服务端未开启 `pre-revprop-change` 时返回原始错误信息。
4. **服务器权限与 SVN API 边界情况**：
   - 部分服务器限制根路径浏览，`svn_ra_get_log2` 的 `paths` 参数**必须传非空数组**（空字符串表示 session 根），传 `NULL` 会被解释为仓库根而触发权限拒绝（`Item is not readable`）。
   - 若仓库根本身无读权限，仅传非空 `paths` 仍可能报 `E175013 Access to '/svn/!svn/rvr/<rev>' forbidden`；此时使用 `with_session_anchored(url, |s| s.log("", ...))` 将 session reparent 到目标子树再请求。
   - `svn_client_diff*` 的 `header_encoding` 必须显式传 `"UTF-8"`（Windows 非控制台编码探测下传 `NULL` 可能触发断言崩溃）。
   - `svn_client_diff7` 跨分支目录对比必须 `ignore_ancestry=TRUE` 且 `git_format=FALSE`（`git_format=TRUE` 叠加 `ignore_ancestry` 会把未变文件输出成假删除/假新增）；跨分支单文件 diff 使用 `engine.diff` 的内存双版本 diff；`ignore_props=true` 时 `properties_only` 必须为 `FALSE`（二者互斥）。
   - **`svn_client_ctx_t` 不可拷贝后调用**：libsvn 内部用 `offsetof(private_ctx, public_ctx)` 反推 `private_ctx` 指针，必须对 `svn_client_create_context2` 返回的原始指针设置字段并加锁串行使用，拷贝结构体会触发 `ctx.c magic_null` 断言。
   - 同一个 `svn_ra_session_t` 只能被单线程使用；并行网络请求通过 `Engine` 多槽会话池（`try_lock` 抢占独立 session 槽）实现。
- **libsvn 线程安全与池隔离铁律（尤其 macOS Keychain / Cyrus SASL）**：`auth_baton`（含 macOS 钥匙串 `SecKeychainSetUserInteractionAllowed` 首次 `dispatch_once` 与 `~/.subversion/auth` 文件读写）和 `svn_client_ctx_t` **绝不跨线程并发共享**；多个并发 `apr_pool_create`/`apr_pool_destroy` **绝不挂在同一个共享父池 `ctx->pool` 的子池链表上**（父池子链表非线程安全，会导致间歇性 `apr_thread_mutex_lock`/`_xzm_xzone_malloc` 段错误）。因此：每个 `ShSession` 必须用 `apr_pool_create(&pool, NULL)` 独立根池、独立的 `cfg` 哈希副本与独立的 `auth_baton`；`open_session`/`reparent` 及所有 `svn_client_*` 分别用 `global_open_mutex()` 与 `client_diff_mutex()` 串行保护握手/认证（keep-alive 数据请求仍在各 session 独立池上并行执行，不持锁）。
- **仓库根与锚点区分（`repo_root` ≠ `repos_root`）**：`--repo-root` 只是锚点 URL（可能是子目录，也可能是尚未创建的新分支目录），**绝不能把 `--repo-root` 直接塞进 `roots_cache` 当作 `svn_ra_get_repos_root2` 返回的仓库根**。`resolve_repos_root_for` 必须沿 `sample_url` 父目录向上找到能打开 session 的祖先取 `repos_root()`。会话池 key 的 `<open_url>` 前缀必须真实可打开（如 `with_session_anchored` 用目标 URL 自身作池 key），否则 `borrow_session_slot` 会拿不存在的目标 URL 去 `open_session` 失败。
- **提交编辑器单文件单 open 铁律**：`shim_commit.cpp` 中同一文件在同一事务里**只能 `open_file`/`add_file` 一次、`close_file` 一次**；`PUT`/`CP` 内容变更与该文件的所有 `propset`/`propdel` 必须在同一个文件句柄内完成（否则第二次 open 或按开事务前的 `pre_stat_cache` 判断新文件不存在都会失败）。
- **macOS 钥匙串 ACL 特性**：macOS 上 `passtype=keychain` 的凭据有程序白名单；ad-hoc 签名（`cargo build` 默认产物）每次重新编译 CDHash 都会变，重新编译后首次访问会弹一次系统钥匙串授权框，必须点**“始终允许”**（或测试时通过 `SVNAGENT_SVN_USERNAME`/`SVNAGENT_SVN_PASSWORD` 在内存环境变量中传递凭据，或设 `SVNAGENT_SVN_NON_INTERACTIVE=0` 允许弹出一次性授权框）。`SVNAGENT_SVN_CONFIG_DIR` 可指定 libsvn 配置目录；传入显式 `SVNAGENT_SVN_USERNAME`+`PASSWORD` 或 `SVNAGENT_SVN_NO_AUTH_CACHE=1` 时禁止把凭据写入磁盘缓存。测试 `svn` CLI 子进程必须带 `--config-dir` 隔离。
- **macOS 原子安装铁律**：安装二进制必须用“同目录临时文件 + `os.replace`/`mv` 原子替换”，**绝不原地覆写正在被 MCP/daemon 进程映射的二进制**（否则 Code Signature Invalid，新进程全部 `SIGKILL` 退出码 137）。
5. **用户工作副本保护**：读取 `.svn/wc.db` 必须使用 `mode=ro&immutable=1` 只读方式。`sparse_wc` 目录属于工具自身，`reset`/`resolve`/`commit` 等破坏性操作必须做 `starts_with(engine.sparse_wc_root)` 硬路径校验，绝不触碰用户工作副本。
6. **`grep` 纯远端零本地 WC 铁律与 `path_pattern` 契约**：
   - `grep`（`svn_grep`）**默认且始终**走纯远端 RA + 工具自有 CAS 缓存（`use_local_wc` 恒为 `false`），**绝不读取本地工作副本的 `wc.db` 或文件内容**（本地 WC 可能有未提交改动或版本落后，混入结果会导致误判行号和逻辑）。`call_tool` 入口也不得为 `grep` 触发 `wc_index.ensure_loaded`。
   - `path_pattern` 是**相对搜索目标 `url` 的 POSIX 相对路径**正则（例如 `url` 为源码根目录时，`^(pkg_a|pkg_b)/` 匹配 `pkg_a/...`、`pkg_b/...`）。严禁拿仓库根相对路径（`trunk/src/...`）或裸文件名去匹配 `^...` 目录前缀。
   - 目录剪枝必须使用 `src/path_filter.rs` 的 Thompson NFA 状态集模拟（`can_match_under_dir`），保证**零假阴性**；禁止回退到字符串前缀硬猜（遇到 `^`/`(`/`[` 就放弃剪枝会盲扫几千个目录）。
   - 远端候选枚举通过 `src/remote_tree.rs` 的增量目录缓存：依据 SVN 不变量“目录 `last_changed_rev` 是其所有子孙最大 `changed_rev`”，当子目录的 `last_changed_rev <= 缓存 fetched_rev` 时该子树未发生任何变化，免网络复用缓存；否则精确拉取 `get_dir_fast(..., head_rev)`。
   - 默认跳过常见二进制扩展名（`.exe`/`.dll`/`.pdb`/`.png` 等）与超过 `max_file_size`（默认 2MiB）的文件，绝不把大文件 `from_utf8_lossy` 拉成字符串扫正则；被跳过的文件必须计入 `skipped_binary_extension_files`/`skipped_large_files` 并置 `complete: false`，绝不静默漏检。`max_files` 与 `max_depth_dirs` 默认均为 `0`（不截断/不限深度）。
   - 并行下载使用 `with_exclusive_thread_session` 为每个工作线程分配专属池 key（`<base>|<pool>_w<idx>`），整个循环持锁复用同一 `RawSession`，严禁每次请求重新借锁/reparent，也严禁多线程共用同一 session。
7. **安全测试规范**：
   - **严禁向远端真实仓库提交任何测试 revision 或测试文件！**
   - 对远端仓库验证写事务/合并逻辑时，只准 `dry_run=true`（内部 `abort_edit` 回滚）或只读调用。
   - 完整写入、合并、审阅闭环测试使用 `tests/e2e_local_repo.py` 与 `tests/e2e_review_ui.py`（临时 `svnadmin create` 仓库，测完自动清理）。

## 提交前审阅工作流（人机协同约定）
- **单文件 HTML 审阅包（唯一审阅产物）**：创建任何审阅单时会在 `src/review/bundle.rs` 导出 `review_html_path`（自包含 `.html`，内嵌文本 diff `hunks` 与文本字节 `old_b64`/`new_b64` + `base_rev` + `base_url`/`dst_url` + `content_sha256`/`commit_sha256`；**二进制文件绝不内嵌字节，只存 `binary: true`、`old_size`/`new_size`、可选 `new_md5`、`source_url`、`source_rev` 标记**）。`review_url` 返回该 HTML 的 `file://` URL。把 `review_html_path`（或 `file://` 链接）发给用户审阅即可。
  - **无后台服务架构**：审阅展示、哈希自校验、审阅记录读取（`svn_review_get`）、预演（`svn_review_dry_run`）、修改（`svn_review_update`）与提交（`svn_review_commit`）全部直接在当前 CLI / MCP 进程内完成，直接调用 `libsvn_tsvn.dll` RA 接口与本地文件存储，不需要任何常驻 HTTP 服务进程或后台 daemon。
  - **审阅页面形态**：纯 diff 视图（无状态标签、复选框、已阅筛选、提交说明输入框或审批按钮）；顶部仅一行目标 URL（只读对比为 A → B）与「复制提交指令给 Agent」「复制文件路径」「打开其他 HTML」按钮；支持并排/行内切换、字号字体调节、超宽行横向滚动、上一处/下一处 diff 跳转、文件列表与详情面板显隐。部分文件/改说明/二进制覆盖/冲突解决由用户在对话中告知 Agent，通过提交参数透传（`included_files` / `message` / `binary_file_overrides` / `resolved_overrides`）。
  - **跨会话提交**：用户在对话中确认后，Agent 调用 `svn_review_commit` 传 `review_file=<HTML路径>` + `approve_first: true`（可选 `message` / `included_files` / `resolved_overrides`），或 CLI `svn-agent review commit --file <path> --approve-first`。`svn_review_get`、`svn_review_dry_run`、`svn_review_open` 同样支持 `review_file`。
  - **Codex Visualize 内嵌审阅交付（Codex 环境默认）**：在 Codex 会话中（通过 MCP `params._meta["x-codex-turn-metadata"].thread_id`、显式 `codex_thread_id` 参数或 `CODEX_THREAD_ID` / `clientInfo.name` / 父进程检测识别），审阅创建/更新/导出工具与 CLI（`review create` / `review update` / `review export` / `review open`）除 `review_html_path` 外还会返回 `codex_visualize_ref` 与 `codex_visualize_path`，并默认不再弹出外部桌面浏览器。
    - 片段由 `src/review/viz.rs` + `src/review/viz_ui.js` 生成：符合 Codex Visualize 规范的纯 HTML fragment（无 `<!doctype>`/`<html>`/`<head>`/`<body>`，小于 1MB，大 diff 自动按上下文行/文件/行数预算降级并显示截断提示），写入当前线程目录 `<CODEX_HOME>/visualizations/<YYYY>/<MM>/<DD>/<thread_id>/svn-review-<sha12>-<iter>.html`（UUIDv7 的日期按线程 ID 前 48 位毫秒时间戳 UTC 换算，与 Codex `module 95351` 严格一致）。`codex_visualize_ref` 为 `\uE200visualize\uE202{"path":"...","mode":"wide"}\uE201`。
    - **内嵌 diff 版式铁律（防宿主全局 CSS 与横向滚动错位）**：片段内禁止使用 `<table>`/`position: sticky` 做行号列。并排模式每个 hunk 为 `.sv-split-hunk`（flex 行，固定左右各 50%），每侧 `.sv-side` 内部固定放一个 `.sv-gut-col`（`flex: 0 0 44px`，不参与横向滚动）与一个独立横向滚动容器 `.sv-code-scroll`（`overflow-x: auto`），内部包一层 `.sv-code-body`（`width` 由 `equalizeCodeWidths` 统一设为同一文件左右最大内容宽度，保证左右两侧 `scrollWidth` 一致、横滑到最右也不串位）；代码行 `.sv-code-line` 必须 `white-space: pre !important` 且禁止换行/溢出到相邻窗格。`@@` 分隔条 `.sv-hbar` 放在横向滚动区外（普通 block），不被横向滚动裁掉。所有关键布局 CSS 挂 `#__VIZ_ROOT_ID__` 作用域并加 `!important` 抵御宿主全局样式。
    - **Agent 展示纪律**：拿到 `codex_visualize_ref` 后，必须在**本轮最终回复 `final`** 中**单独占一行原样输出**该字符串（Codex 的行锚定正则要求该行除引用外不能有任何其他文字；`path` 统一用正斜杠 `/` 避免 JSON 反斜杠转义丢失；保留开头 `\uE200`、中间 `\uE202` 与结尾 `\uE201` 字符，不要放进代码块，不要在 `commentary` 里输出），Codex 会直接把它渲染成内嵌交互 diff。若返回没有 `codex_visualize_ref`（例如旧 MCP 进程未重启）或需要把已有 HTML 重新内嵌展示，主动调用 `svn_review_visualize(review_file=<HTML路径>)` 或 CLI `svn-agent review visualize --file <HTML路径>`。
    - **卡片能力**：并排/行内切换、字符级高亮、超宽行横向滚动、字号调节（默认 14px）、上一处/下一处变更块跳转、文件选择/连续看全部、主题自适应；非只读审阅卡片上的「确认提交给 Agent」按钮通过 `window.openai.sendFollowUpMessage` 把 `review_html_path` + `expected_content_sha256` + `approve_first=true` 指令发回当前会话（用户点击才发送，仍需用户主动点击确认），「复制提交指令」「复制 HTML 路径」按钮用于跨会话/跨渠道交付。二进制文件只显示标记（大小/MD5/`source_url`/`source_rev`），绝不把 base64 放进片段。
    - **指纹一致性铁律**：`post_process_review_created` 等返回给 Agent 的 `content_sha256` 必须取自导出的 HTML bundle（`html_info["content_sha256"]`，含从 blob 重算的 hunks），不能取 `create_from_drafts` 初始返回的未水合哈希；`review_commit`（含 `review_file` 渠道）、`review_get`、`review_dry_run` 均在传入非空 `expected_content_sha256` 时强校验 `compute_content_sha256`。
    - **非 Codex 环境**：不返回 `codex_visualize_ref`，保持原有 `file://` HTML 交付。显式传 `open=true` 或 `presentation="html"` 可强制走外部浏览器。
  - **完整性铁律**：提交前必须同时校验 ① `content_sha256`（含展示用 hunks 与二进制标记字段 `new_md5`/`new_size`/`source_url`/`source_rev`）② 每个文本文件 `old_b64`/`new_b64` 的 SHA-1 等于 `old_blob`/`new_blob` key ③ 用 `old_b64`/`new_b64` 现场调用 `diff_strings` + `build_diff_model` 重算的行序列与内嵌 `hunks` **完全一致**。给 Agent 返回的 diff 也必须从原始字节现场重算，绝不信任展示字段。
  - **二进制提交解析规则（`ReviewStore::resolve_binary_bytes_for_file`）**：`binary=true` 的条目提交时按优先级解析字节——① `binary_file_overrides` 指定的用户本地二进制文件路径；② `new_blob`（仅历史兼容）；③ 全局 CAS 按 `new_md5` 命中；④ 按不可变的 `source_url` @ `source_rev` 经 `engine.cat` 拉取并强校验字节大小（若有 `new_md5` 同时校验 MD5）后存入全局 MD5 CAS 复用。解析出的字节通过 `binary_md5` 指针传给 `engine.commit_ops`，绝不把大 base64 塞回 JSON。
  - **防重复提交回执**：提交成功写 `<data_dir>/review_receipts/<commit_sha256>.json` 与 `<html>.receipt.json` 并回写 HTML；重复提交返回 `duplicate_blocked: true`（除非显式 `force_recommit=true`）。
- 涉及修改代码并提交时，默认优先生成 HTML 审阅包让用户过目：
  - MCP：`svn_edit` / `svn_commit` / `svn_merge` 传 `review: true`，或调用 `svn_review_create`（`edit`/`ops`/`merge`/`sparse_wc_merge`/`wc_local`/`branch_compare`）。CLI：顶层 `edit` / `commit` / `merge` 加 `--review`。
- **跨分支差异审阅（只读）**：使用 `svn_compare`（`url1`/`url2` 支持目录或文件，`review: true`）或 `svn_review_create`（`kind: "branch_compare"`）。生成只读 HTML 审阅包，不可提交，顶部「复制差异说明给 Agent」供把 HTML 路径交给 Agent 分析差异。
- **零工作副本合并审阅（`kind: "merge"`, `mode: "zero_wc"`）性能与安全规则**：
  - 合并引擎 IO 架构：并行拉取各 revision 日志 → 汇总去重所有 `(url, rev)` 源版本与目标 HEAD → 先用 `shim_file_fingerprint`（`svn_ra_get_file(stream=NULL)` + `stat` 只取 size/created_rev/mime，**零 body 下载**，单次 ~100ms）预筛二进制 → 只并行下载 CAS 未命中的**文本**内容 → 纯内存按序三方合并（末尾比对目标初态直接复用预取内存缓存，**绝不重复拉取远端文件**）。
  - 合并草稿按文件分三类：干净文本三方合并（默认 `included=true`, `conflicted=false`）；文本冲突带 `<<<<<<<` 标记（`conflicted=true` 硬阻断提交，Agent 须用 `svn_review_update` 传 `resolved_overrides` 解决并自动重算 HTML，或在提交时用 `resolved_overrides` 透传）；二进制冲突与“源修改但目标缺失”的树冲突（默认 `included=false`、`conflicted=false` 的「待选择」项，由用户在对话中告诉 Agent 是否用 `included_files` 勾选一并提交，无需重新 merge）。
  - **禁止对二进制执行行级 `diff_strings` 或 `merge3`**，绝不把冲突标记写进二进制，**也绝不把二进制字节内嵌进 HTML / review blobs 目录**（二进制只存标记；提交时才按标记取一次字节）。
  - **按单号查提交（`find_revs_by_issue`）**：禁止传 `limit=N, end_rev=1` 让服务端按可读条数无限回溯（权限受限仓库服务端会扫上百万版本号导致 50s+ 超时）。必须用 `shim_log(message_only=1)` 只请求 `svn:log`、按固定版本号窗口（1500 rev/桶）**12 路并行**拉取并写入 SQLite 表 `log_msg_buckets`（不可变历史桶缓存 24h，HEAD 桶 30s）。`scan_limit` 参数语义为**最大扫描版本号跨度**（默认 12000）。
  - `extra.merge_backend` 只存摘要，**绝不存 `changed_files` 全量 base64**；部分合并（排除了部分冲突项）时默认 `record_mergeinfo=false`，避免整版 mergeinfo 掩盖漏合文件。
- 创建后把 **`review_html_path`** 发给用户审阅 diff，不要自行立刻提交。
- 用户提意见后，用 `svn_review_update`（`file_id`+`content`、`resolved_overrides` 或 `rebuild`）修改并原地刷新同一 `review_id` 与 HTML（轮次递增），再把同一 `review_html_path` 发给用户。
- 仅当用户在对话中明确表示已审阅并要求提交时，才调用 `svn_review_commit`（传 `review_file=<HTML路径>` + `approve_first=true`）。

## 代码与测试位置
- 核心模块：`src/engine.rs`（会话池/RA/提交）、`src/merge.rs`（合并）、`src/search.rs`（检索）、`src/review/`（审阅包导出与校验、diff 解析、提交与本地存储、内嵌 HTML 前端）。
- 前端内嵌在 `src/review/ui.html`；`build.rs` 会在有 `node` 时自动执行 `node --check` 校验其 JS 语法。
- 审阅包前端纯 diff 逻辑位于独立的 `src/review/bundle_ui.js`（`review::ui_html()` 在运行时替换 `// __BUNDLE_UI_JS_PLACEHOLDER__` 并转义 `</script` 为 `<\/script`），保持独立 `.js` 文件方便 `node --check` 且避免多层字符串转义出错。
- 移动端与跨设备约定：`store.get_meta()` 不含 `hunks`（只在导出 HTML 时重建），因此按 `review_id` 校验 `expected_content_sha256` 或计算跨渠道防重 `commit_sha256` 时**必须**使用 `bundle::content_sha256_for_store_meta` / `bundle::hydrate_meta_hunks`，保证与 HTML 内嵌哈希一致。行号列宽由 CSS 变量 `--gut-w`/`--sign-w` 与 `.gut-col`/`.sign-col` 统一驱动，修改断点时保持 `gut-sticky` 偏移与 `computeDiffTableMetrics` 一致。

## 修改后自检
- Windows: `py -3 build.py` / macOS: `python3 build.py`（零警告编译）
- `py -3 -c "import sys; sys.path.insert(0, 'tests'); import e2e_local_repo as t; t.test_local_full_lifecycle()"`（macOS: `python3` 替代 `py -3`）
- `tests/e2e_review_ui.py`、`tests/e2e_compare_review.py`、`tests/e2e_grep_remote.py`、`tests/e2e_authz_commit.py`（本地 `svnserve` + `authz-db`）、`tests/e2e_review_bundle.py`、`tests/e2e_merge_zero_wc.py`、`tests/e2e_mobile_handoff.py`、`tests/verify_remote_https_abort_and_mcp.py` 均已支持 Windows 与 macOS（macOS 下使用 `python3` 运行，测试内自动使用 `svn-agent` 与 `Path.as_uri()`）。
- `py -3 tests/e2e_log_guard.py`（本地隔离仓库验证提交说明 UTF-8 乱码护栏、`message_file` 严格无 BOM 校验、外部 `svn -F` 漏写 `--encoding UTF-8` 乱码复现与 `fix-log` 原生修复）
- `tests/e2e_eol_guard.py`（本地隔离仓库验证零 WC 提交 EOL 保护：CRLF 归一化防 `--store-pristine no` 工作副本 E155017、同批 propset/propdel 覆盖、混合换行拦截、二进制保护；兼容 Windows 与 macOS。`--store-pristine` CLI 标志为 SVN 1.15+ 特性，1.14 客户端自动回退普通 checkout 并直接校验仓库字节）
- `node tests/browser_ui_check.mjs`（本机有 Edge/Chrome 时）
- `py -3 tests/e2e_review_bundle.py`
- `node tests/offline_bundle_browser_check.mjs`
- `node tests/panel_toggles_and_compact_ui.mjs`
- `node tests/mobile_ui_check.mjs`（移动端 iPhone/Android 视口、安全区、底部跳转条、抽屉手势、字体面板）
- `py -3 tests/e2e_codex_visualize.py`（Codex `_meta` 线程识别、visualize 片段目录/命名/引用格式、二进制不内嵌、超大 diff <1MB 预算裁剪、`expected_content_sha256` 门禁）
- `node tests/codex_visualize_browser_check.mjs`（Codex visualize 片段并排/行内渲染、字符高亮、横向滚动联动与行号不串列断言、宿主恶意 CSS 免疫、字号调节、上一处/下一处变更块跳转、文件切换、`sendFollowUpMessage` 确认提交指令）
- `py -3 tests/e2e_mobile_handoff.py`（手机 HTML 复制 `review_id` + `expected_content_sha256` 跨设备提交闭环）
- `py -3 tests/verify_remote_https_abort_and_mcp.py`（默认仅测 MCP stdio 协议；设 `SVNAGENT_TEST_REMOTE_URL` 后追加远端 dry-run 验证）
