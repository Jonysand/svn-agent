# svn-agent (SvnCliForAgent)

面向 **AI 编码 Agent** 的高性能 **零 Checkout（Zero-Working-Copy）** SVN 远程客户端、MCP 服务与 **提交前 Diff 审阅工作台**。

> **核心目标**：不 checkout 完整分支、不逐个 `export`，让 AI Agent 按需高速阅读任意分支代码；修改代码时**不 checkout 直接原子提交**（带并发乐观锁保护）；合并时**完全不 checkout（纯内存三方合并）**，或在工具自带的**极小稀疏工作副本**上调用官方 `svn merge` 引擎，绝不动你的用户工作副本；提交前可先生成**审阅单（Review Sheet）**在浏览器中审阅 diff、批注、改代码、解决冲突，确认后再提交。

纯 **Rust + C++17** 原生实现，运行时**不依赖 Python**、**不 fork `svn.exe` / `svnmucc.exe`**。

---

## 1. 技术方案与为什么快

传统 `svn cat` / `svn ls` 每次都要新起进程、重新解析配置、重新认证握手（单次通常 120~250ms）；而大型仓库全量 checkout 又会产生海量 `.svn` 元数据与文件。

`svn-agent` 的做法：

1. **直接链接本机 TortoiseSVN 原生 `libsvn_tsvn.dll`**（SVN 1.16，内置 serf WebDAV 客户端与全部 RA / diff / mergeinfo API）。在 Windows 上通过读取 PE 导出表自动生成 `.def` 和导入库 `.lib`。
2. **进程内 RA Session 长连接池**：按仓库根缓存复用 HTTPS keep-alive 连接，`reparent()` 零网络切换路径；开启常驻守护进程或 MCP 常驻会话后，多数请求只需 **1 个 HTTP RTT（~10–20ms）**。如果传的是完整仓库内文件/目录 URL，**未配置 `repo_root` 时也能自动发现所属仓库根**。
3. **原生认证缓存复用**：调用官方 `svn_cmdline_create_auth_baton2`，自动使用 `%APPDATA%\Subversion\auth` 下已有的凭据缓存（Wincrypt DPAPI），无需在工具里保存密码。内部自签名证书支持 `trust_all_certs`（可在 shim 中调整）。
4. **内容寻址缓存（CAS）与不可变版本缓存**：拉过的文件内容按哈希写入本地 CAS；显式请求历史版本时直接命中本地磁盘。本地已有的 SVN 工作副本 `.svn/wc.db` **仅以只读 `mode=ro&immutable=1` 方式**读取元数据与 SHA1 校验和用于加速，**绝不修改用户工作副本、绝不触发 textbase 回写**。
5. **直接驱动 RA Commit Editor（与 `svnmucc` 同一底层机制）**：
   - 支持 `put` / `mkdir` / `rm` / `cp` / `propset` / `propdel` 混合在**一次原子事务**提交。
   - 自动补齐不存在的中间目录。
   - **乐观锁防并发覆盖**：以文件读取时的 `committed_rev`（`created_rev`）作为基线；提交时若服务端文件已被他人更新，事务自动中止（`Out of date`），绝不静默覆盖。
   - **安全预演（`dry_run=true`）**：完整执行 `open_root` → 所有 PUT/MKCOL/PROPPATCH → 最后 `abort_edit` 回滚，验证权限与冲突且**远端 0 写入**。

---

## 2. 实测性能参考

在典型内网 SVN（WebDAV over HTTPS）环境下实测参考：

| 操作 | 传统 `svn.exe` 子进程 | `svn-agent` 冷启动 CLI | `svn-agent` MCP / 守护进程（常驻 RA 复用） |
|---|---:|---:|---:|
| `info`（stat） | ~150ms | ~110ms | ~10–20ms |
| `ls`（列目录） | ~120–140ms | ~115–120ms | **~6–10ms**（跨分支同样） |
| `cat`（读单文件） | ~230ms | ~130ms | **~15–30ms** |
| `cat_many`（并行读多文件） | 10 文件串行 ~1.1s | — | **8 文件并行 ~185ms** |
| `log -l 10` | ~165ms | ~115ms | **~12ms**（自动兼容历史 GBK 非 UTF-8 日志转码） |
| 单文件 / 跨分支单文件 diff | 跨分支官方不支持 | ~200ms | **~5–9ms**（原生拉两版内存 diff） |
| `proplist` | ~130ms | ~100ms | **~4ms** |
| 零 WC 跨分支三方合并预演 | `svn merge` 必须 checkout | — | **~300ms**（含拉取三方版本与冲突计算） |
| 提交服务端事务预演（dry_run） | 需 checkout | — | **~220ms**（事务完整执行后回滚，0 写入） |

> 数值受网络 RTT 与服务端负载影响，仅供参考。

---

## 3. 构建与安装

### 3.1 前置条件（Windows）
- Rust stable（MSVC toolchain）与 Visual Studio C++ 构建工具（含 `lib.exe` / `link.exe` / Windows SDK）
- 已安装 TortoiseSVN（其 `bin` 目录含 `libsvn_tsvn.dll`、`libapr_tsvn.dll`、`libaprutil_tsvn.dll`），或通过环境变量 `SVNAGENT_SVN_BIN` 指定含这些 DLL 的目录。

### 3.2 一键构建与安装

`build.py` / `install.py` 只是方便开发者配置 MSVC 环境的辅助脚本，**工具运行本身完全不依赖 Python**。你也可以手动在 VS Native Tools 终端执行 `cargo build --release`。

```bash
# 1. 自动定位 MSVC 环境并编译 release 二进制
py -3 build.py

# 2. 安装到 %LOCALAPPDATA%\SvnCliForAgent\bin
py -3 install.py
# 可选参数：
#   --path         追加安装目录到用户 PATH
#   --codex-mcp    执行 codex mcp add svn-agent -- <exe> mcp 注册到 Codex
```

### 3.3 接入 MCP 客户端

#### Codex CLI
```bash
codex mcp add svn-agent -- "%LOCALAPPDATA%\SvnCliForAgent\bin\svn-agent.exe" mcp
```
或者在 `~/.codex/config.toml`：
```toml
[mcp_servers.svn-agent]
command = 'C:\Users\<YourUser>\AppData\Local\SvnCliForAgent\bin\svn-agent.exe'
args = ["mcp"]
```

#### Claude Code / Cursor
- Claude Code：`claude mcp add svn-agent -- "C:\Users\<YourUser>\AppData\Local\SvnCliForAgent\bin\svn-agent.exe" mcp`
- Cursor / 标准 MCP JSON：
  ```json
  {
    "mcpServers": {
      "svn-agent": {
        "command": "C:\\Users\\<YourUser>\\AppData\\Local\\SvnCliForAgent\\bin\\svn-agent.exe",
        "args": ["mcp"]
      }
    }
  }
  ```

重启对应客户端后，Agent 即可直接调用 `svn_cat`、`svn_compare`、`svn_review_create` 等 30 个工具。

---

## 4. 配置说明（可选，完全通用）

大部分场景**不需要配置文件**：传完整 SVN URL 即可工作。

如需配置默认仓库根、默认工作 URL、自动搜索本地工作副本的根目录、或提交说明（commit message）的格式校验（例如部分仓库要求提交说明带工单号前缀），可创建配置文件：

- 默认路径：`%LOCALAPPDATA%\SvnCliForAgent\config.json`（即 `<data_dir>/config.json`，`<data_dir>` 可通过全局 `--data-dir` 或环境变量 `SVNAGENT_DATA_DIR` 修改）
- 也可通过环境变量 `SVNAGENT_CONFIG` 指定任意配置文件路径。

参考 [`config.example.json`](config.example.json)：
```json
{
  "repo_root": "https://svn.example.com/repos/myproject",
  "default_url": "https://svn.example.com/repos/myproject/trunk/src",
  "message_placeholder": "",
  "message_regex": "",
  "message_hint": "",
  "wc_search_roots": ["D:\\work"]
}
```

字段说明：
- `repo_root`：仓库根 URL（不传时可用环境变量 `SVNAGENT_REPO_ROOT` 或 `--repo-root`；传完整 URL 时会自动探测）。
- `default_url`：MCP 工具未传 `url` 时的默认目录（不传时可用 `SVNAGENT_DEFAULT_URL`）。
- `message_regex` / `message_placeholder` / `message_hint`：可选的提交说明格式校验。例如仓库提交钩子要求 `refs #单号` 格式，可设置 `"message_placeholder": "refs #000000"`, `"message_regex": "refs\\s*#\\d+"`。默认留空表示**只做非空校验**，适配任意 SVN 仓库。
- `wc_search_roots`：本地工作副本元数据只读索引的搜索根目录列表（也可用环境变量 `SVNAGENT_WC_ROOTS` 分号分隔指定）。未配置时自动浅层扫描用户目录下的 `work` / `code` / `projects` 等常见目录。

---

## 5. MCP 工具清单（30 个）

### 5.1 远程代码阅读与检索（0 Checkout）

| 工具名 | 作用 |
|---|---|
| `svn_cat` | 读取远程文件（支持 `rev`、`line_start`、`line_count`） |
| `svn_cat_many` | 多文件并行读取（`urls` 数组，`concurrency` 并发度） |
| `svn_ls` | 列远程目录直接子项（非递归，~10ms） |
| `svn_info` | 查询远程文件/目录存在性、大小、`created_rev`、最后修改人 |
| `svn_log` | 查远程日志（可带 `with_paths=true` 拿变更文件列表） |
| `svn_diff` | 版本间 diff、`change_rev` 单版本 diff、跨分支文件/目录 diff（跨 URL 自动 `ignore_ancestry` + 非 git 格式，避免 libsvn git 格式假删除/新增噪声） |
| `svn_compare` | **跨分支目录/文件对比（推荐）**：`auto` 模式先用服务端 `diff_summarize` 筛出真实内容有差异的文件（自动忽略 cherry-pick 版本号不同但内容相同的文件），再用多槽并行 RA 池只拉这些文件做本地 diff；支持 `subpath` 传子模块名在两侧根目录间自动对齐相对路径；支持 `review: true` 生成只读对比审阅单 |
| `svn_find_paths` | 按名称正则并行查找远程文件/目录路径（有覆盖本地 WC 时直接毫秒级查只读 `wc.db` 元数据；否则走多槽并行远端目录枚举，不下载文件内容） |
| `svn_blame` | 远程逐行追责（revision / author / date / 行内容） |
| `svn_proplist` | 查看远程目录/文件属性（`svn:mergeinfo` 等） |
| `svn_grep` | **纯远端零本地 WC 正则代码搜索**（绝不读取本地工作副本文件，始终钉在同一个 HEAD `rev`）：`path_pattern` 按**相对 `url` 的路径**做零假阴性 NFA 目录剪枝（支持 `^`、`(...\|...)`、`$` 等任意正则）；远端目录清单缓存利用 SVN `last_changed_rev` 单调性做增量复用，二次枚举毫秒级完成；默认跳过二进制扩展名与 >2MiB 超大文件并透明汇报 `skipped_*` 与 `complete` 标志；`path_pattern_branch_exists` 自动探测字面分支目录在远端是否存在 |
| `svn_find_issue_revs` | 按 issue 关键字（如工单号）在源分支查找关联提交 revision |
| `svn_stats` | 查看缓存命中率、RA 请求计数、数据目录位置 |
| `svn_local_wcs` | 列出本机已发现的 SVN 工作副本及 URL / BASE 版本 |

### 5.2 零 Checkout 写入与合并

| 工具名 | 作用 |
|---|---|
| `svn_edit` | 零 WC 编辑单个文件（`old_text`/`new_text` 精确替换、`regex`、或 `content` 全文），支持 `expected_rev` 乐观锁与 `dry_run`；传 `review: true` 只生成审阅单 |
| `svn_commit` | 多操作单次原子提交（`put`/`rm`/`mkdir`/`cp`/`propset`/`propdel`）；传 `review: true` 只生成审阅单 |
| `svn_merge` | 分支合并（`mode='zero_wc'` 纯内存三方合并，零 checkout；`mode='sparse_wc'` 官方 merge 引擎隔离稀疏 WC）；传 `review: true` 只生成审阅单并自动导出跨会话可用的单文件 HTML。**二进制文件绝不内嵌进 HTML**：审阅页只展示二进制大小变化与精确源版本标记（如 `45.5 MB, r2610535`），合并预演阶段也不下载二进制 body（通过元数据指纹判断冲突）。确认一并提交后，Agent 提交时会按精确源版本拉取字节并校验大小/MD5 后写入；也可用 `binary_file_overrides` 指定本地二进制文件覆盖。对“源修改但目标缺失”不静默新建，以「待选择」卡片默认不勾选展示 |
| `svn_sparse_wc_resolve` | 将稀疏 WC 中的冲突文件标记为已解决 |
| `svn_sparse_wc_commit` | 提交稀疏 WC 中的合并结果 |
| `svn_sparse_wc_status` | 查看稀疏 WC 的 `status` |
| `svn_sparse_wc_reset` | 清理/重置工具自有的稀疏 WC（有硬路径保护，绝不碰用户 WC） |

### 5.3 提交前审阅（Review Sheet）

详见 [第 6 节](#6-提交前代码审阅review-sheet)。

---

## 6. 提交前代码审阅（Review Sheet）

### 6.1 是什么（默认产出跨会话可用的单文件 HTML 审阅包）
改完代码后先生成一份审阅单，**自动导出一份完全自包含的单文件 HTML 审阅包（`review_html_path`）**，双击即可在浏览器离线审阅 diff，确认后把 HTML 路径交给任意会话的 Agent 直接提交。

#### 跨会话 / Codex 重启后提交（推荐主流程）
传统在线审阅链接（`http://127.0.0.1:<port>/r/<id>?k=...`）依赖本地常驻 HTTP 服务进程和端口，Codex 退出、重启、升级二进制后就可能失效；而 `.html` 审阅包把**全部 diff、原始文件精确字节（base64）、`base_url`/`dst_url`、每个文件的乐观锁 `base_rev`、提交说明、SHA-256 完整性哈希**全部打包进一个 HTML 文件里。

**默认交付契约（任何工作目录下一致）**：创建审阅单默认返回 `review_html_path`（本地 `.html` 路径）和指向它的 `review_url`（`file://` 形式），并把 `next_step` 明确写为「把 `review_html_path` 发给用户审阅」。即使有人打开 HTTP 的 `/r/<id>` 链接，默认也渲染**同一个精简 diff HTML**（不带「待审阅」标签、复选框、「提交说明」输入行或批准按钮）；只有显式加 `?workbench=1`（或工具参数 `workbench: true`）才会打开旧的在线交互工作台。MCP `initialize` 的 `instructions` 也会向所有目录下的客户端同步这套规则。

**你只需要做两件事**：
1. **双击 HTML 文件看 diff**（`file://` 直接打开，**0 网络请求**，不需要本地审阅服务在线）。离线页为极简纯审阅设计：没有「待审阅」状态标签、没有勾选框/已阅标记、没有「提交说明」输入行、不需要写评论——只有一条紧凑信息栏（目标 URL、「复制提交指令给 Agent」「复制文件路径」「打开其他 HTML」按钮）和清晰的代码 diff（并排/行内切换、超宽行左右滑块、上一处/下一处 diff 跳转、字体与字号设置、左侧文件列表显隐）。
2. **把 HTML 文件路径发给任意会话的 Agent**，说一句话：
   > 「提交这个审阅 HTML 文件：`D:\...\svn-review-commit-rv-xxx.html`」

Agent 只需调用现有的 `svn_review_commit` 工具（传 `review_file` 参数），或者直接运行 CLI：
```bash
# 让 Agent 看这个 HTML 里有什么变更（自动从原始字节重算 diff）
svn-agent review show --file "D:\path\to\svn-review-commit-xxx.html"

# 服务端事务预演（0 写入，提前检查权限/冲突/提交说明钩子）
svn-agent review dry-run --file "D:\path\to\svn-review-commit-xxx.html"

# 正式提交（自动校验 SHA-256、乐观锁、防重复提交回执，预演通过后原子提交）
svn-agent review commit --file "D:\path\to\svn-review-commit-xxx.html" --approve-first

# 只提交其中一部分文件（例如 f1 和 f3），或临时换提交说明（无需改 HTML）
svn-agent review commit --file "D:\path\to\svn-review-commit-xxx.html" --approve-first --files "f1,f3" --message "refs #12345 ..."

# 重新导出某审阅单为 HTML / 把导出文件存到指定路径
svn-agent review export <review_id> --out "D:\reviews\my-change.html"
```

**HTML 审阅包的安全与可靠性保证**：
- **离线永不失效**：不依赖 HTTP 服务端口、`token` 或 `review.json` 目录；跨会话、跨天、Codex 完全重启后仍然可提交，甚至换到另一台装了 `svn-agent` 和凭据的电脑也能提交（零 WC 提交）。
- **防篡改三重校验**：校验包级 `content_sha256` + 每个文件原始字节 SHA-1 哈希 + **强制检查展示给你的 diff 行与 `new_b64` 原始字节重新计算的 diff 完全一致**（杜绝「看到的是 A，实际提交的是 B」）；给 Agent 的 diff 永远从原始字节实时重算。离线 HTML 打开时也会自动在浏览器内自校验 SHA-256，不一致立即红条警告并禁用导出。
- **防重复提交账本（Receipt）**：提交成功后写入本地 `<data_dir>/review_receipts/<commit_sha256>.json` 和 HTML 同目录的 `<文件名>.receipt.json`，并把回执状态写回 HTML 本身。同一份内容再次提交时直接返回「此前已提交为 rXXXX，本次未执行写入」，不会写出第二个 revision；在线网页提交与 HTML 提交共用这套防重账本。
- **未批准/冲突/占位说明硬拦截**：传 `approve_first=true` 才会执行「用户在对话中明确授权」的一步提交；否则一律拒绝；冲突文件、空提交说明或不符合 `message_regex` / `message_placeholder` 的说明同样拒绝。
- **只读对比包不可提交**：跨分支只读对比（`branch_compare`）同样会导出 HTML 方便存档或发给同事看，但标记 `readonly=true`，后端硬门禁永久拒绝提交。

![并排 Diff 审阅界面](docs/review_split_diff.png)

![合并冲突与 mergeinfo 展示](docs/review_merge_conflict.png)

![深色主题解决冲突](docs/review_dark_resolved.png)

![字体与字号实时设置面板](docs/review_font_settings.png)

![并排左右独立横向滑块与联动滚动](docs/review_horizontal_scroll.png)

![跨分支只读对比审阅（branch_compare）](docs/review_branch_compare.png)

审阅单文件存放在 `%LOCALAPPDATA%\SvnCliForAgent\reviews\<review_id>\`（`review.json` + 新旧文件 `blobs/`）。

### 6.1.1 跨分支差异只读对比（branch_compare）
只想看两个分支/目录/文件的逻辑差异（而不是准备一次提交）时，使用 `svn_compare` 加 `review: true`（CLI `svn-agent compare <url1> <url2> --review`）：
- 生成 `branch_compare` 只读审阅单，默认导出精简 diff HTML 并在浏览器打开（返回 `review_html_path` 与 `file://` 的 `review_url`），并排展示差异与字符级高亮；
- **不会向 SVN 提交任何内容**，界面无提交/审批按钮，后端硬门禁拦截误提交；
- 顶部一行展示基准 A → 目标 B URL，并提供「复制差异说明给 Agent」按钮，一键把对比 HTML 路径粘贴回对话让 Agent 分析。

### 6.2 界面能力（精简 diff 页 + 可选在线交互工作台）

默认打开的是**精简 diff 审阅页**（本地 `.html` 或 HTTP `/r/<id>` 均为同一视图）。若需要行内改代码、行号评论、勾选文件或浏览器内预演/提交，可显式传 `workbench: true`（或 URL 加 `?workbench=1`）打开在线交互工作台，以下工作台专属能力仅在该模式下出现：
- **Diff 视图**：并排对比 / 行内 Diff 切换、行内改动字符级高亮、属性变更单独展示、自动换行、只看未阅、深浅色主题。
- **超宽代码横向滑块（左右双栏独立 + 联动）**：并排视图左（A）、右（B）两栏各自拥有独立的横向滑块，**默认从第 0 列同时展示两侧代码开头**，无需先滑过左栏才能看到右栏；开启工具栏「**联动横滑**」（默认开启，也可取消）时，拖动任意一侧滑块另一侧按比例同步跟随。左右滑动时**各自行号栏与 `+` 评论按钮吸左固定**，hunk 头和行内评论框始终贴合所在栏可视区宽度；支持鼠标拖动滑块、`Shift + 滚轮`、悬停代码按 `←` / `→`（`Shift` 加速）、点文件头「⇄ 可横滑」翻一屏，或用 `n`/`p` 跳到超宽行 diff 时两侧分别自动横移到改动词可见位置。列宽按当前字体与字号像素级测宽自适应，调大字号列宽实时跟随且不打断正在输入的评论/编辑；勾选「自动换行」则左右两侧同步折行且自动保持逐行等高对齐。
- **字体与字号自定义**：默认字号 **14px**（支持 `11–24px` 步进、滑块、数字输入与常用尺寸预设）；默认字体按平台自动选择——**Windows 为微软雅黑（Microsoft YaHei）**，**macOS 为 SF Mono**；内置 Consolas / Cascadia / JetBrains Mono / Fira Code / Menlo / 系统等宽等多种预设，并支持输入任意本机已安装字体名实时预览与生效。配置持久化在浏览器 `localStorage`，刷新页面不丢失，一键「恢复默认」。
- **「上一处 diff / 下一处 diff」快速审阅**：工具栏常驻 `↑ 上一处 diff` / `下一处 diff ↓` 按钮与当前位置计数（如 `3 / 18`），按**连续变更块**分组（自动跨 hunk、跨文件连续跳转，首末处支持循环），定位时带左侧强调条、上下边框框选与短暂闪烁提示，并自动展开目标折叠文件、同步左侧文件列表选中态；每个文件头也提供「N 处 diff」一键直达按钮。
- **文件选择与审阅状态**：勾选要提交的文件（未勾选不提交）、标记已阅、文件名搜索过滤。
- **行内评论与驳回**：点行号旁 `+` 写针对某行的意见；写整体意见并驳回后，可一键「复制修改意见给 Agent」。
- **直接改代码与解决冲突**：界面内直接编辑文件内容并重新计算 diff；冲突文件保留 `<<<<<<< TARGET / >>>>>>> SOURCE` 标记，支持一键采用 SOURCE / TARGET 或手工编辑，未解决冲突时**硬拦截提交**。
- **服务端事务预演**：在服务端开启事务执行全部操作后 `abort_edit` 回滚（0 写入），提前暴露权限/冲突/钩子问题。
- **原地更新（Agent 改后刷新同一审阅单）**：Agent 按意见改完后可调用 `svn_review_update`（`rebuild: true` 或指定修改参数）原地刷新同一个 `review_id`（链接不变、历史评论保留、`iteration` 递增），页面自动检测提示。

#### 审阅页快捷键（焦点不在输入框时生效）

| 快捷键 | 作用 |
|---|---|
| `n` / `Alt+↓` / `Ctrl+]` | 下一处 diff（末处循环回第 1 处） |
| `p` / `Shift+N` / `Alt+↑` / `Ctrl+[` | 上一处 diff（首处循环到末处） |
| `j` / `k` | 切到下一个 / 上一个文件 |
| `s` | 切换并排对比 / 行内 Diff |
| `t` | 打开 / 关闭字体与字号设置面板 |
| `←` / `→`（按住 `Shift` 加速） | 横向左移 / 右移当前代码区域（鼠标悬停的代码块或当前 diff 所在代码块） |
| `/` | 聚焦文件名搜索框 |
| `Esc` | 关闭字体面板 / 弹窗 / 行内评论输入框，或取消输入框焦点 |

### 6.3 安全机制
1. **未批准 Agent 不可提交**：Agent 调 `svn_review_commit` 时若状态不是 `approved` 会拒绝（除非用户在对话中明确指示提交，传 `approve_first=true`）。
2. **批准指纹校验**：标记 `approved` 时会记录内容与提交说明的 SHA1 指纹，批准后再修改内容会导致指纹不匹配并拒绝提交，必须重新审阅。
3. **提交说明与冲突门禁**：若配置了 `message_placeholder` / `message_regex`，占位或不符格式的提交说明会被拦截（可显式 `allow_placeholder_message` 覆盖）；未解决冲突一律拦截。
4. **乐观锁 + 服务端预演双保险**：正式提交前先跑一遍事务 dry-run 回滚；文件 `base_rev` 乐观锁确保不覆盖并发修改，失败时审阅单保留为 `approved` 可重试。
5. **只读对比审阅硬门禁**：`branch_compare` 审阅单专用于查看两个远端版本/分支的差异，界面不显示提交/审批按钮，后端 `commit` / `approve` / 事务预演一律拒绝写操作；支持行内评论、整体备注与一键复制对比结论给 Agent。
6. **独立审阅服务 + 构建指纹**：审阅 HTTP 服务运行在独立的专用后台进程（不在 MCP/daemon 宿主进程内监听），带编译版本 `build_id` 指纹校验，二进制升级后自动切换到新版服务，不会把旧进程当新服务复用；停止操作走鉴权 HTTP 优雅退出，绝不 `TerminateProcess` 宿主进程。
7. **本地 Web 服务安全**：仅绑定 `127.0.0.1`（端口 `47960..47995`），随机 token 校验（URL `?k=` 或 `X-Review-Token`），拒绝非 `127.0.0.1` 的 Host 头（防 DNS rebinding）与跨域 Origin POST。

### 6.4 审阅相关 MCP 工具

| 工具名 | 作用 |
|---|---|
| `svn_review_create` | 通用创建审阅单：**自动生成 `review_html_path` 单文件自包含 HTML**；`kind` 支持 `edit`、`ops`、`merge`（`mode` 可选 `zero_wc`/`sparse_wc`）、`wc_local`、`branch_compare`（只读）；可用 `html_out` 指定 HTML 保存路径 |
| `svn_review_list` | 列出待审/已批准/已提交/已驳回审阅单 |
| `svn_review_get` | 读取审阅状态与 diff；支持传 `review_id` **或** `review_file`（HTML 审阅包路径） |
| `svn_review_update` | 按意见修改（`file_id`+`content` 或 `resolved_overrides`），或传 `rebuild` 原地刷新 diff |
| `svn_review_dry_run` | 执行服务端事务 dry-run 预演（0 写入）；支持 `review_id` 或 `review_file` |
| `svn_review_open` | 打开浏览器界面；传 `review_file` 直接以 `file://` 打开离线 HTML（不拉起服务） |
| `svn_review_commit` | 提交已审阅内容：支持 `review_id` **或 `review_file`（HTML 审阅包路径）**；支持 `message`/`included_files` 覆盖、防重复提交回执、`force_recommit` |
| `svn_review_export` | 从 `review_id` 或 `review_file` 导出 / 重新导出一份自包含 `.html` 审阅包到指定 `out` 路径 |
| `svn_review_server` | 管理本地审阅 HTTP 服务（`status`/`start`/`stop`） |

---

## 7. 典型工作流（CLI 示例）

以下假设 `set PY=https://svn.example.com/repos/myproject/trunk/src`（PowerShell 用 `$PY = "..."`）。

### 7.1 日常按需阅读代码
```bash
# 列出目录
svn-agent ls %PY%

# 读取文件前 80 行（--raw 直接输出原文）
svn-agent cat %PY%/main.py --line-start 1 --line-count 80

# 并行读取多个文件
svn-agent cat-many %PY%/main.py %PY%/app.py %PY%/config.py

# 正则搜索（纯远端，不读取本地 WC；path_pattern 相对 %PY% 根路径匹配）
svn-agent grep %PY% "PATCH_LEVEL_DEFAULT\s*=" --path-pattern "^(src/core|src/client)/"

# 按文件名后缀在任意深度搜索（自动剪枝目录，跳过二进制与超大文件）
svn-agent grep %PY% "FEATURE_FLAG_ENABLE" --path-pattern "module_config\.py$"

# 用户明确要求跳过导表产物目录（data/、Lib/、Doc/、openspec/、pycharm_debug/）做快速粗搜
svn-agent grep %PY% "FEATURE_FLAG_ENABLE" --code-only --exclude-dir client/data

# 跨分支单文件 diff
svn-agent diff %PY%/app.py https://svn.example.com/repos/myproject/branches/release/src/app.py

# 最近 20 条提交（带变更文件列表）
svn-agent log -l 20 %PY% --paths
```

如希望 CLI 也共享热连接池，加 `--daemon`（自动后台拉起守护进程）：
```bash
svn-agent --daemon cat %PY%/main.py --line-count 50
svn-agent daemon status
svn-agent daemon stop
```

### 7.2 修改代码（可选先审阅）
```bash
# 直接预览修改（不提交）
svn-agent edit %PY%/config.py --old '"level": "info"' --new '"level": "debug"'

# 直接提交（乐观锁）
svn-agent edit %PY%/config.py --old '"level": "info"' --new '"level": "debug"' --expected-rev 1001 --commit --message "fix log level"

# 生成审阅单并打开浏览器审阅（不提交）
svn-agent edit %PY%/config.py --old '"level": "info"' --new '"level": "debug"' --message "fix log level" --review

# 多操作原子提交审阅单
svn-agent commit --base-url %PY% --message "multi-file edit" --review --ops '[
  {"action":"put","path":"a.py","content":"print(1)\n"},
  {"action":"put","path":"sub/b.py","content":"print(2)\n"}
]'
```

### 7.3 合并代码
```bash
# 内存三方合并预览（不 checkout、不提交）
svn-agent merge --src https://svn.example.com/repos/myproject/trunk/src \
  --dst https://svn.example.com/repos/myproject/branches/release/src \
  --revs 12001 --message "merge r12001"

# 生成合并审阅单，在浏览器解决冲突后批准提交
svn-agent merge --src https://svn.example.com/repos/myproject/trunk/src \
  --dst https://svn.example.com/repos/myproject/branches/release/src \
  --revs 12001 --message "merge r12001" --review
```

### 7.4 审阅单管理 CLI
```bash
svn-agent review list
svn-agent review open                    # 打开审阅单列表页
svn-agent review open <review_id>        # 打开指定审阅单
svn-agent review show <review_id>        # 查看审阅单 JSON
svn-agent review dry-run <review_id>     # 服务端事务预演（0 写入）
svn-agent review commit <review_id>      # 提交已批准审阅单

# 跨会话单文件 HTML 审阅包工作流（无需在线 HTTP 服务）
svn-agent review create --kind ops --base-url %PY% --ops '[{"action":"put","path":"config.py","content":"X=1\n"}]' --message "refs #12345 ..." --no-open --html-out D:\review.html
svn-agent review show --file D:\review.html
svn-agent review dry-run --file D:\review.html
svn-agent review commit --file D:\review.html --approve-first
svn-agent review open --file D:\review.html   # 以 file:// 打开本地 HTML，无需服务
svn-agent review server status
svn-agent review server stop
```

---

## 8. 测试与验证

仓库自带隔离测试（使用 `svnadmin create` 临时本地仓库，测完自动清理，**不触碰任何远端仓库**）：

```bash
# 1. 本地仓库全生命周期测试（零 WC 提交、乐观锁、三方合并、稀疏 WC 合并）
py -3 -c "import sys; sys.path.insert(0, 'tests'); import e2e_local_repo as t; t.test_local_full_lifecycle()"

# 2. 审阅单全生命周期 + HTTP 安全测试（token、Host 头、Origin 拦截）
py -3 tests/e2e_review_ui.py
py -3 tests/e2e_compare_review.py

# 3. 真实浏览器无头点击回归 + 截图（需要本机安装 Edge 或 Chrome，Node.js 18+）
node tests/browser_ui_check.mjs

# 4. 单文件 HTML 审阅包跨会话 / Codex 重启提交闭环 + 防重复 + 防篡改测试
py -3 tests/e2e_review_bundle.py

# 5. file:// 离线 HTML 无服务渲染、哈希自校验、导出确认版 HTML 并由另一会话提交测试
node tests/offline_bundle_browser_check.mjs

# 6. MCP 协议握手测试（默认离线；设置 SVNAGENT_TEST_REMOTE_URL 后还会测试远端事务回滚）
py -3 tests/verify_remote_https_abort_and_mcp.py
```

如需对指定远端仓库做只读/事务回滚验证（**不会提交任何内容**）：
```bash
# Linux/macOS: export VAR=...；Windows PowerShell: $env:VAR = "..."
SVNAGENT_TEST_REMOTE_URL=https://svn.example.com/repos/myproject/trunk/src py -3 tests/verify_remote_https_abort_and_mcp.py
SVNAGENT_BENCH_URL=https://svn.example.com/repos/myproject/trunk/src py -3 tests/bench_live.py
```

---

## 9. License 与第三方声明

本项目代码采用 MIT License（见 `LICENSE`）。

`native/include/` 下包含 Apache Subversion 与 Apache Portable Runtime (APR) 的 C 头文件，用于与 `libsvn_tsvn.dll` ABI 匹配编译，遵循 **Apache License 2.0**（见 `NOTICE` 与 `native/include/` 内各文件头部版权声明）。运行时依赖的 `libsvn_tsvn.dll` / `libapr_tsvn.dll` / `libaprutil_tsvn.dll` 来自用户本机安装的 TortoiseSVN，本仓库不分发这些二进制文件。
