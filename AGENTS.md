# AGENTS.md — svn-agent

本工程是一个**零工作副本（Zero-Checkout）SVN 远程客户端、MCP 服务与提交前代码审阅工作台**，面向 AI 编码 Agent。

## 技术栈与构建约束
- **纯 Rust + C++ 原生桥接**：严禁引入 Python 作为运行时依赖，严禁 fork `svn.exe` / `svnmucc.exe` 子进程（读取、提交、合并都直接调用 `libsvn_tsvn.dll` 的 RA / diff / merge / WC 接口）。
- 构建辅助：`py -3 build.py` 自动定位 `vswhere` 与 Windows SDK 环境变量并执行 `cargo build --release`。
- 链接库：通过 `build.rs` 读取 `libsvn_tsvn.dll` / `libapr_tsvn.dll` / `libaprutil_tsvn.dll`（默认在 `%ProgramFiles%\TortoiseSVN\bin` 或环境变量 `SVNAGENT_SVN_BIN` 下查找）的 PE 导出表生成 `.def` 与 `.lib` 导入库。
- C++ 头文件位于 `native/include/`（Subversion / APR，Apache-2.0）。
- **通用性铁律**：源码、测试与文档中**严禁硬编码任何特定公司/组织的内网 SVN 域名、内部路径、个人用户名或特定工单号格式**。仓库特定配置（默认仓库根、提交说明格式校验正则 `message_regex`、本地 WC 搜索目录等）统一放在仓库外的 `<data_dir>/config.json`（见 `src/config.rs`），通过环境变量覆盖。

## 重要开发铁律
1. **RA 编辑器会话纪律**：一旦 `svn_ra_get_commit_editor3` 开启编辑事务，在 `close_edit`/`abort_edit` 之前**绝对禁止在同一个 `svn_ra_session_t` 上调用 `svn_ra_stat`、`get_file`、`get_log2` 等非编辑器函数**（协议死锁）。所有预检必须在开启事务前批量预取进 `pre_stat_cache`（见 `native/shim_commit.cpp`）。
2. **SVN node kind 枚举**：`svn_node_file = 1`、`svn_node_dir = 2`。
3. **SVN 路径与 Session 基准**：
   - 提交编辑器 `add_file`/`open_file`/`open_directory` 接收的 `path` 必须是**相对 commit session URL** 的路径。
   - `commit_ops` 将 session 开在 `base_url` 上，传 base_url 相对路径（`src/engine.rs` 会确保 ops 落在 `base_url` 内）。
   - 只读路径通过 `Engine::with_session_at` 按目标 URL 所属 `repos_root` 池化 session，shim 内 `sh_resolve_url_to_relpaths` 负责相对 session URL 的路径转换。
4. **服务器权限与 SVN API 边界情况**：
   - 部分服务器限制根路径浏览，`svn_ra_get_log2` 的 `paths` 参数**必须传非空数组**（空字符串表示 session 根），传 `NULL` 会被解释为仓库根而触发权限拒绝（`Item is not readable`）。
   - 若仓库根本身无读权限，仅传非空 `paths` 仍可能报 `E175013 Access to '/svn/!svn/rvr/<rev>' forbidden`；此时使用 `with_session_anchored(url, |s| s.log("", ...))` 将 session reparent 到目标子树再请求。
   - `svn_client_diff*` 的 `header_encoding` 必须显式传 `"UTF-8"`（Windows 非控制台编码探测下传 `NULL` 可能触发断言崩溃）。
   - `svn_client_diff7` 跨分支目录对比必须 `ignore_ancestry=TRUE` 且 `git_format=FALSE`（`git_format=TRUE` 叠加 `ignore_ancestry` 会把未变文件输出成假删除/假新增）；跨分支单文件 diff 使用 `engine.diff` 的内存双版本 diff；`ignore_props=true` 时 `properties_only` 必须为 `FALSE`（二者互斥）。
   - **`svn_client_ctx_t` 不可拷贝后调用**：libsvn 内部用 `offsetof(private_ctx, public_ctx)` 反推 `private_ctx` 指针，必须对 `svn_client_create_context2` 返回的原始指针设置字段并加锁串行使用，拷贝结构体会触发 `ctx.c magic_null` 断言。
   - 同一个 `svn_ra_session_t` 只能被单线程使用；并行网络请求通过 `Engine` 多槽会话池（`try_lock` 抢占独立 session 槽）实现。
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
- **单文件 HTML 审阅包（跨会话 / Codex 重启提交首选）**：创建任何审阅单时会自动在 `src/review/bundle.rs` 导出 `review_html_path`（自包含 `.html`，内嵌文本 diff `hunks` 及文本字节 `old_b64`/`new_b64` + `base_rev` + `base_url`/`dst_url` + `content_sha256`/`commit_sha256`；**二进制文件绝不内嵌字节，只存 `binary: true`、`old_size`/`new_size`、可选 `new_md5`、`source_url`、`source_rev` 标记**），**双击 `file://` 直接离线打开即可审阅 diff，不依赖本地 HTTP 服务或 `review_server.json`**。
  - **审阅入口统一铁律（适用于任意工作目录下的 Agent）**：默认审阅入口永远是 `review_html_path`（本地 `.html` 文件路径），`review_url` 字段固定返回该 HTML 的 `file://` URL，**绝不返回 `http://127.0.0.1/.../r/...` 作为默认 `review_url`**。给用户的最终回复里必须直接给出 `review_html_path`（或 `file://` 链接），不要引导用户去 `http://` 在线审阅页。
  - **HTTP `/r/<id>` 默认也是精简视图**：即便有人手动访问 `http://127.0.0.1:<port>/r/<id>?k=...`，服务端也直接返回与本地 `.html` 完全一致的精简自包含 diff HTML；只有显式加 `?workbench=1`（或传 `workbench: true`）才进入旧的在线交互工作台。`/r/<id>` 复用已有 `.html` 时必须核对 `content_sha256`/`iteration`/`state` 与当前 `review.json` 一致，不一致先重新导出再返回。
  - **全局提示一致性**：审阅契约不仅写在本仓库 `AGENTS.md`，还同步写在 MCP `initialize` 的 `result.instructions`、`tool_specs()` 的 `description` 以及 `post_process_review_created` 返回的 `next_step` 中——严禁在任何一处写「打开 review_url 点批准」「把在线链接发给用户」之类旧文案。
  - 用户确认后把 HTML 路径给 Agent：调用 `svn_review_commit` 传 `review_file` + `approve_first: true`（仅当用户明确要求提交时），或 CLI `svn-agent review commit --file <path> --approve-first`（可选 `--files` / `--message` 覆盖）。`svn_review_get`、`svn_review_dry_run`、`svn_review_open` 同样支持 `review_file`。
  - **离线页纯 diff 审阅**：不出现「待审阅」标签、复选框、已阅/未阅筛选、「提交说明」输入行、「选择一并提交此项」按钮、文件卡片内长段文字横幅或底部快捷键提示行；仅保留一行目标 URL 与「复制提交指令给 Agent」「复制文件路径」「打开其他 HTML」按钮 + 纯 diff 视图。部分文件/改说明/二进制覆盖由用户在对话中告知 Agent 通过参数透传（`included_files` / `message` / `binary_file_overrides`）。
  - **完整性铁律**：提交前必须同时校验 ① `content_sha256`（含展示用 hunks 与二进制标记字段 `new_md5`/`new_size`/`source_url`/`source_rev`）② 每个文本文件 `old_b64`/`new_b64` 的 SHA-1 等于 `old_blob`/`new_blob` key ③ 用 `old_b64`/`new_b64` 现场调用 `diff_strings` + `build_diff_model` 重算的行序列与内嵌 `hunks` **完全一致**。给 Agent 返回的 diff 也必须从原始字节现场重算，绝不信任展示字段。
  - **二进制提交解析规则（`ReviewStore::resolve_binary_bytes_for_file`）**：`binary=true` 的条目提交时按优先级解析字节——① `binary_file_overrides` 指定的用户本地二进制文件路径；② `new_blob`（仅历史兼容）；③ 全局 CAS 按 `new_md5` 命中；④ 按不可变的 `source_url` @ `source_rev` 经 `engine.cat` 拉取并强校验字节大小（若有 `new_md5` 同时校验 MD5）后存入全局 MD5 CAS 复用。解析出的字节通过 `binary_md5` 指针传给 `engine.commit_ops`，绝不把大 base64 塞回 JSON。
  - **防重复提交回执**：提交成功写 `<data_dir>/review_receipts/<commit_sha256>.json` 与 `<html>.receipt.json` 并回写 HTML；在线 `review_id` 提交与离线 `review_file` 提交共用同一回执账本。重复提交返回 `duplicate_blocked: true`（除非显式 `force_recommit=true`）。
  - **绝不隐式拉起 HTTP 服务**：`open=false` 或离线 HTML 导出路径中严禁调用会触发 `ensure_review_server` 的函数（`open_browser_url` 只拼字符串）。daemon 通过 `daemon_build_id()` 指纹拒绝旧版 daemon 进程。
- 涉及修改代码并提交时，默认优先生成审阅单让用户过目：
   - MCP：`svn_edit` / `svn_commit` / `svn_merge` 传 `review: true`，或调用 `svn_review_create`（`edit`/`ops`/`merge`/`sparse_wc_merge`/`wc_local`/`branch_compare`）。
- **跨分支差异审阅（只读）**：使用 `svn_compare`（`url1`/`url2` 支持目录或文件，`review: true`）或 `svn_review_create`（`kind: "branch_compare"`）。生成的审阅单为只读模式，不可提交/批准，用于给用户展示分支差异并收集评论。
  - CLI：顶层 `edit` / `commit` / `merge` 加 `--review`。
- **零工作副本合并审阅（`kind: "merge"`, `mode: "zero_wc"`）性能与安全规则**：
  - 合并引擎 IO 架构：并行拉取各 revision 日志 → 汇总去重所有 `(url, rev)` 源版本与目标 HEAD → 先用 `shim_file_fingerprint`（`svn_ra_get_file(stream=NULL)` + `stat` 只取 size/created_rev/mime，**零 body 下载**，单次 ~100ms）预筛二进制 → 只并行下载 CAS 未命中的**文本**内容 → 纯内存按序三方合并（末尾比对目标初态直接复用预取内存缓存，**绝不重复拉取远端文件**）。
  - 合并草稿按文件分三类：干净文本三方合并（默认 `included=true`, `conflicted=false`）；文本冲突带 `<<<<<<<` 标记（`conflicted=true` 硬阻断提交，Agent 须用 `svn_review_update` 传 `resolved_overrides` 或提交时透传解决并自动重算/校验 HTML）；二进制冲突与“源修改但目标缺失”的树冲突（默认 `included=false`、`conflicted=false` 的「待选择」项，二进制卡片只展示大小/来源版本标记，用户在对话中口头告诉 Agent 要一并提交哪些项，由 Agent 在提交时用 `included_files` 勾选即可，无需重新 merge）。
  - **禁止对二进制执行行级 `diff_strings` 或 `merge3`**，绝不把冲突标记写进二进制，**也绝不把二进制字节内嵌进 HTML / review blobs 目录**（二进制只存标记；提交时才按标记取一次字节）。
  - **按单号查提交（`find_revs_by_issue`）**：禁止传 `limit=N, end_rev=1` 让服务端按可读条数无限回溯（权限受限仓库服务端会扫上百万版本号导致 50s+ 超时）。必须用 `shim_log(message_only=1)` 只请求 `svn:log`、按固定版本号窗口（1500 rev/桶）**12 路并行**拉取并写入 SQLite 表 `log_msg_buckets`（不可变历史桶缓存 24h，HEAD 桶 30s）。`scan_limit` 参数语义为**最大扫描版本号跨度**（默认 12000）。
  - `extra.merge_backend` 只存摘要，**绝不存 `changed_files` 全量 base64**；部分合并（排除了部分冲突项）时默认 `record_mergeinfo=false`，避免整版 mergeinfo 掩盖漏合文件。
- 创建后把 **`review_html_path`**（本地 `.html` 文件路径）发给用户审阅 diff，不要自行立刻提交。
- 用户提意见后，用 `svn_review_update`（`file_id`+`content`、`resolved_overrides` 或 `rebuild`）修改并原地刷新同一 `review_id` 与 HTML（保留评论，轮次递增），再把同一 `review_html_path` 发给用户。
- 仅当用户在对话中明确表示已审阅并要求提交时，才调用 `svn_review_commit`（传 `review_file=<HTML路径>` + `approve_first=true`，可选 `message` / `included_files` / `resolved_overrides`）。

## 代码与测试位置
- 核心模块：`src/engine.rs`（会话池/RA/提交）、`src/merge.rs`（合并）、`src/search.rs`（检索）、`src/review/`（审阅单存储、diff 解析、HTTP 服务、内嵌 UI）。
- 前端内嵌在 `src/review/ui.html`；`build.rs` 会在有 `node` 时自动执行 `node --check` 校验其 JS 语法。
- 离线审阅包前端逻辑位于独立的 `src/review/bundle_ui.js`（`review::ui_html()` 在运行时替换 `// __BUNDLE_UI_JS_PLACEHOLDER__` 并转义 `</script` 为 `<\/script`），保持独立 `.js` 文件方便 `node --check` 且避免多层字符串转义出错。
- 审阅 HTTP 服务仅在显式 `workbench: true`、`review server start` 或手动打开工作台链接时按需拉起，运行在**独立专用进程**（`review server run`），不在宿主进程内嵌监听。`current_build_id()` 使用 `SVNAGENT_CODE_HASH`（全源码指纹），升级二进制后旧版本独立服务会通过鉴权 `/api/shutdown` 优雅退出并由新进程接管（token 持久化在 `<data_dir>/review_server.token`，保证旧 `?k=` 链接升级后仍有效）。后台派生进程使用 Win32 `CreateProcessW(bInheritHandles=FALSE)`，**严禁改成继承句柄**；停止服务只准走鉴权 `/api/shutdown` 优雅退出，**严禁 `TerminateProcess` 外部 PID**。

## 修改后自检
- `py -3 build.py`（零警告编译）
- `py -3 -c "import sys; sys.path.insert(0, 'tests'); import e2e_local_repo as t; t.test_local_full_lifecycle()"`
- `py -3 tests/e2e_review_ui.py`
- `py -3 tests/e2e_compare_review.py`
- `py -3 tests/e2e_grep_remote.py`（纯远端 `grep` 正则路径剪枝、零本地 WC 污染、增量目录缓存与大小保护）
- `node tests/browser_ui_check.mjs`（本机有 Edge/Chrome 时）
- `py -3 tests/e2e_review_bundle.py`
- `node tests/offline_bundle_browser_check.mjs`
- `node tests/panel_toggles_and_compact_ui.mjs`
- `py -3 tests/verify_remote_https_abort_and_mcp.py`（默认仅测 MCP stdio 协议；设 `SVNAGENT_TEST_REMOTE_URL` 后追加远端 dry-run 验证）
