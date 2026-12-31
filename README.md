# svn-agent (SvnCliForAgent)

面向 **AI 编码 Agent** 的高性能 **零 Checkout（Zero-Working-Copy）** SVN 远程客户端、MCP 服务与 **提交前 Diff 审阅工作台**。

> **核心目标**：不 checkout 完整分支、不逐个 `export`，让 AI Agent 按需高速阅读任意分支代码；修改代码时**不 checkout 直接原子提交**（带并发乐观锁保护）；合并时**完全不 checkout（纯内存三方合并）**，或在工具自带的**极小稀疏工作副本**上调用官方 `svn merge` 引擎，绝不动你的用户工作副本；提交前可先生成**审阅单（Review Sheet）**在浏览器中审阅 diff、批注、改代码、解决冲突，确认后再提交。

纯 **Rust + C++17** 原生实现，运行时**不依赖 Python**、**不 fork `svn.exe` / `svnmucc.exe`**（支持 **Windows** 与 **macOS**，Apple Silicon 与 Intel 均可从源码构建）。

---

## 1. 技术方案与为什么快

传统 `svn cat` / `svn ls` 每次都要新起进程、重新解析配置、重新认证握手（单次通常 120~250ms）；而大型仓库全量 checkout 又会产生海量 `.svn` 元数据与文件。

`svn-agent` 的做法：

1. **直接链接本机原生 Subversion 库**：Windows 直接链接 TortoiseSVN 的 `libsvn_tsvn.dll`（SVN 1.16，通过 PE 导出表自动生成 `.lib` 导入库）；macOS 直接链接 Homebrew `subversion` 的 `libsvn_*-1.dylib` 与 `libapr*`（优先使用本机安装的同版本头文件保证 ABI 一致），内置 serf WebDAV 客户端与全部 RA / diff / mergeinfo API。
2. **进程内 RA Session 长连接池**：按仓库根缓存复用 HTTPS keep-alive 连接，`reparent()` 零网络切换路径；开启常驻守护进程或 MCP 常驻会话后，多数请求只需 **1 个 HTTP RTT（~10–20ms）**。如果传的是完整仓库内文件/目录 URL，**未配置 `repo_root` 时也能自动发现所属仓库根**。
3. **原生认证缓存复用**：调用官方 `svn_cmdline_create_auth_baton2`，自动使用 Subversion 用户配置目录（Windows `%APPDATA%\Subversion\auth`，macOS `~/.subversion/auth`）下已有的凭据缓存，无需在工具里保存密码。内部自签名证书支持 `trust_all_certs`（可在 shim 中调整）。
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

### 3.0 macOS（Homebrew Subversion）

#### 前置条件
- macOS（Apple Silicon arm64 或 Intel x86_64），已安装 Xcode Command Line Tools（`xcode-select --install`）
- Rust stable（`rustup` 或 Homebrew）
- Homebrew 的 `subversion`（会自动带上 `apr`、`apr-util` 及对应开发头文件和动态库）：
  ```bash
  brew install subversion
  ```
  说明：macOS 系统自带（或 Xcode 内）的 `svn` 是精简运行时，通常不含 C 头文件与开发用动态库，无法用于编译原生桥接；请使用 `brew install subversion`。默认支持 Intel `/usr/local` 与 Apple Silicon `/opt/homebrew` 前缀，非标准安装位置可通过环境变量 `SVNAGENT_SVN_PREFIX` / `SVNAGENT_SVN_INCLUDE_DIR` / `SVNAGENT_SVN_LIB_DIR` 指定。

#### 一键构建与安装
```bash
# 1. 编译 release 二进制（也可直接 cargo build --release）
python3 build.py

# 2. 安装到 ~/Library/Application Support/SvnCliForAgent/bin（目录名与 Windows 版保持一致）
#    可用 SVNAGENT_INSTALL_DIR 覆盖安装目录
python3 install.py --path
# 可选：同时注册到 Codex MCP
python3 install.py --path --codex-mcp
```

#### 接入 MCP 客户端（macOS）
```bash
# Codex CLI（若已通过 install.py --path 加入 PATH，也可直接写 svn-agent）
codex mcp add svn-agent -- "$HOME/Library/Application Support/SvnCliForAgent/bin/svn-agent" mcp
```
或在 `~/.codex/config.toml`：
```toml
[mcp_servers.svn-agent]
command = '/Users/<YourUser>/Library/Application Support/SvnCliForAgent/bin/svn-agent'
args = ["mcp"]
```
Claude Code / Cursor / 标准 MCP JSON：
```bash
claude mcp add svn-agent -- "$HOME/Library/Application Support/SvnCliForAgent/bin/svn-agent" mcp
```
```json
{
  "mcpServers": {
    "svn-agent": {
      "type": "stdio",
      "command": "/Users/<YourUser>/Library/Application Support/SvnCliForAgent/bin/svn-agent",
      "args": ["mcp"]
    }
  }
}
```
也可以直接把仓库内编译产物 `target/release/svn-agent` 配给任意 MCP 客户端（无需安装步骤）。`scripts/launcher.sh` 是面向 Unix/macOS 的 stdio 自更新启动器（预编译包上传 Release 后可用 `SVNAGENT_PKG_SHA256` 启用 SHA-256 强校验）；macOS 本地直接从源码构建最省事可靠，首次审阅打开浏览器走系统 `open`。

#### macOS 数据与配置目录
- 默认数据目录：`~/Library/Application Support/SvnCliForAgent`（与 Windows `%LOCALAPPDATA%\SvnCliForAgent` 等价；可用全局 `--data-dir` 或环境变量 `SVNAGENT_DATA_DIR` 覆盖）
- 配置文件：`<data_dir>/config.json`（例如 `~/Library/Application Support/SvnCliForAgent/config.json`）
- 本地工作副本搜索：`wc_search_roots` 中填 macOS 路径（如 `"/Users/<你>/work"`）；环境变量 `SVNAGENT_WC_ROOTS` 在 macOS/Linux 下同时支持 `:`、`,` 分隔。
- 诊断命令：`otool -L target/release/svn-agent` 可确认所有 `libsvn_*-1.0.dylib` / `libapr` 均指向 Homebrew 绝对路径（已内置 rpath，不依赖 `DYLD_LIBRARY_PATH`）。

#### macOS 认证与常用环境变量
macOS 下 `svn-agent` 直接调用 libsvn 读取 `~/.subversion/auth` 与 macOS 钥匙串凭据（不会把钥匙串密码写成明文文件）。常用环境变量：
- `SVNAGENT_SVN_USERNAME` / `SVNAGENT_SVN_PASSWORD`：显式指定账号密码（此时自动禁止把凭据写入磁盘或钥匙串缓存）。
- `SVNAGENT_SVN_NON_INTERACTIVE`：默认 `1`（非交互模式，钥匙串不弹窗）；若钥匙串条目 ACL 尚未信任当前编译产物（例如每次 `cargo build` 后 ad-hoc 签名 CDHash 改变），可临时设为 `0` 发起一次认证并在系统弹窗点 **“始终允许”**，之后恢复默认即可静默读取。
- `SVNAGENT_SVN_CONFIG_DIR`：指定 libsvn 配置目录（默认 `~/.subversion`），测试/多环境隔离时使用。
- `SVNAGENT_SVN_NO_AUTH_CACHE=1`：禁止写入任何认证缓存（例如测试环境）。
- `SVNAGENT_NO_OPEN=1`：禁止自动打开桌面浏览器（测试或远程/无头环境使用）。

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

重启对应客户端后，Agent 即可直接调用 `svn_cat`、`svn_compare`、`svn_review_create` 等 31 个工具。

---

## 4. 配置说明（可选，完全通用）

大部分场景**不需要配置文件**：传完整 SVN URL 即可工作。

如需配置默认仓库根、默认工作 URL、自动搜索本地工作副本的根目录、或提交说明（commit message）的格式校验（例如部分仓库要求提交说明带工单号前缀），可创建配置文件：

- 默认路径：`%LOCALAPPDATA%\SvnCliForAgent\config.json`（即 `<data_dir>/config.json`，`<data_dir>` 可通过全局 `--data-dir` 或环境变量 `SVNAGENT_DATA_DIR` 修改）
- macOS 默认路径：`~/Library/Application Support/SvnCliForAgent/config.json`（同样支持 `--data-dir` / `SVNAGENT_DATA_DIR` 覆盖）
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
- `message_regex` / `message_placeholder` / `message_hint`：可选的提交说明格式校验。例如仓库提交钩子要求 `refs #单号` 格式，可设置 `"message_placeholder": "refs #000000"`, `"message_regex": "refs\\s*#\\d+"`。默认留空表示**只做非空校验**（此外始终启用 UTF-8 乱码护栏保护），适配任意 SVN 仓库。
- `wc_search_roots`：本地工作副本元数据只读索引的搜索根目录列表（也可用环境变量 `SVNAGENT_WC_ROOTS` 分号分隔指定）。未配置时自动浅层扫描用户目录下的 `work` / `code` / `projects` 等常见目录。

---

## 5. MCP 工具清单（31 个）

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
| `svn_commit` | 多操作批量提交（`put`/`rm`/`mkdir`/`cp`/`propset`/`propdel`），**自动适配服务端目录权限（authz）**：同一授权子树内合并为单次原子提交；跨权限隔离子树时自动按可读子树根分组分别原子提交（`split_by_authz: true`），无需手工拆单；传 `review: true` 只生成审阅单 |
| `svn_merge` | 分支合并（`mode='zero_wc'` 纯内存三方合并，零 checkout；`mode='sparse_wc'` 官方 merge 引擎隔离稀疏 WC）；传 `review: true` 只生成审阅单并自动导出跨会话可用的单文件 HTML。**二进制文件绝不内嵌进 HTML**：审阅页只展示二进制大小变化与精确源版本标记（如 `45.5 MB, r2610535`），合并预演阶段也不下载二进制 body（通过元数据指纹判断冲突）。确认一并提交后，Agent 提交时会按精确源版本拉取字节并校验大小/MD5 后写入；也可用 `binary_file_overrides` 指定本地二进制文件覆盖。对“源修改但目标缺失”不静默新建，以「待选择」卡片默认不勾选展示 |
| `svn_sparse_wc_resolve` | 将稀疏 WC 中的冲突文件标记为已解决 |
| `svn_sparse_wc_commit` | 提交稀疏 WC 中的合并结果 |
| `svn_sparse_wc_status` | 查看稀疏 WC 的 `status` |
| `svn_sparse_wc_reset` | 清理/重置工具自有的稀疏 WC（有硬路径保护，绝不碰用户 WC） |
| `svn_fix_log` | **修复乱码/错误的 SVN 提交日志（`svn:log` 版本属性）**：原生 libsvn UTF-8 revprop 写入，零临时文件、不经命令行代码页；支持传 `message` / `message_file`（UTF-8 无 BOM），或不传说明由 `auto` 自动逆向还原可逆乱码；写后自动回读原始字节确认一致 |

#### 提交日志（`svn:log`）UTF-8 乱码护栏（`src/log_guard.rs`）
在 Windows 代码页 936（GBK）环境下，直接执行 `svn commit -m "中文"`（或 PowerShell 直接 `-m` 传中文）会因控制台/ANSI 编码二次转换产生 `svn:log` 乱码。svn-agent 提供四层保护：

1. **全入口乱码拦截**：所有提交与审阅入口（零 WC `commit_ops` / `merge` / `edit`、稀疏 WC 与本地 WC 提交、`review_create` / `review_update` / `review_dry_run` / `review_commit`）在写入前统一校验提交说明。若检测到乱码特征（UTF-8 BOM、NUL、`U+FFFD` 替换符簇、C1 控制符，或**可逆验证为** `UTF-8→GBK`、`UTF-8→Latin-1/CP1252` 错码的字符串），立即拒绝写入——`dry_run` 和 `allow_placeholder_message=true` 也**不能**绕过乱码护栏。正常中文说明经过严格可逆验证过滤，不会误伤。
2. **原生 UTF-8 直写，不经任何控制台代码页**：svn-agent 的所有提交直接把 Rust UTF-8 字符串通过 libsvn 原生 `revprop_table`（`svn_ra_get_commit_editor3` / `svn_client_commit6`）写入，天然不受 CP936 影响。
3. **支持 `message_file`（`--message-file`）读取 UTF-8 无 BOM 文件**：MCP 工具 `message_file` 参数和 CLI `--message-file`（`edit` / `commit` / `merge` / `fix-log` / `review create` / `review dry-run` / `review commit`）支持从文件读取提交说明。文件在进程内严格按 **UTF-8 无 BOM** 解码；带 UTF-8 BOM、UTF-16 BOM、GBK/ANSI 编码、含 NUL 或 `.ps1` 后缀的文件一律拒绝并给出正确写法提示。正确生成文件的方式（**禁止用 `.ps1` 脚本、`Out-File`、`>` 生成**）：
   ```bash
   # 用 Python 一次性写出 UTF-8 无 BOM 文件（不要写 .ps1 脚本来生成）
   python -c "open(r'D:\tmp\svn_log.txt','wb').write('refs #12345 中文提交说明'.encode('utf-8'))"
   # 交给 svn-agent（原生 UTF-8 直传 libsvn，无需 -F/--encoding 命令行转码）
   svn-agent commit --base-url <URL> --ops @ops.json --message-file D:\tmp\svn_log.txt
   ```
   - 若 Agent 必须直接调用外部 `svn` CLI，则**严禁 `svn commit -m "中文"`**，必须用上面的 Python 方式写 UTF-8 无 BOM 临时文件后执行：
     `svn commit <files> -F <p> --encoding UTF-8`（务必带 `--encoding UTF-8`，漏写会把 UTF-8 文件按系统 ANSI 误读为 `ä¸­æ–‡`）。
   - 用外部 `svn` 修复乱码 log：`svn propset svn:log --revprop -r <REV> -F <file> --encoding UTF-8 <URL>`；或直接用 `svn-agent fix-log` 零临时文件完成。
4. **提交后原生回读校验与自动修复**：非 `dry_run` 提交完成后（返回结果包含 `log_verification` 字段），svn-agent 在同一进程内通过原生 libsvn 接口回读新 revision 的 `svn:log` 原始字节并与预期文本比对；若被服务端旧钩子或中间层改写，自动用 UTF-8 原字节原子修复并二次确认。返回成功即代表提交本身已成功（绝不因日志校验异常诱导重试导致重复提交）。

**修复已有乱码 log（`fix-log` / `svn_fix_log`）**：
```bash
# 自动还原可逆乱码（如漏写 --encoding 或 UTF-8 被按 Latin-1/CP1252、GBK 解读产生的可逆错码），支持 --dry-run 预览
svn-agent fix-log --url <仓库内任意可读URL> -r <REV> --dry-run
svn-agent fix-log --url <仓库内任意可读URL> -r <REV>

# 显式指定正确的中文提交说明（传 --message 或 UTF-8 无 BOM 的 --message-file，进程内原生 UTF-8 写入）
svn-agent fix-log --url <URL> -r <REV> --message-file D:\tmp\svn_log.txt
svn-agent fix-log --url <URL> -r <REV> --message "refs #12345 正确的中文说明"
```
- 若乱码含有已丢失字节（如大量 `U+FFFD` 或 `?`）无法唯一无损还原，`fix-log` **绝不瞎猜覆盖**，会返回提示让 Agent 显式传入正确的 `message` 或 `message_file`。

#### 零工作副本提交的 EOL（`svn:eol-style`）自动保护
通过 `svn_edit` / `svn_commit` / 零 WC 合并（`mode='zero_wc'`）/ 零 WC 审阅单（`ops` 等）直接写入 SVN 时，绕过了本地工作副本层，因此工具会在提交前自动执行与官方 `svn commit` 一致的 EOL 归一化（直接调用 libsvn `svn_subst` 原生函数）：
- 目标文件设置了 `svn:eol-style=native` 或 `LF`：写入内容中的 `CRLF` 会自动转换为 LF 后入库（`native` 的仓库 normal form 在 macOS / Windows 上均为 LF），避免把 CRLF 写进仓库导致使用 `--store-pristine no`（SVN 1.15+）的打包机 `svn update` 出现 `E155017 Checksum mismatch`。
- 目标文件设置了 `svn:eol-style=CRLF` / `CR`：按对应换行风格写入（与当前链接的 libsvn 行为完全一致）。
- 同一事务内同时执行 `propset`/`propdel svn:eol-style` 时，以**本事务设置的属性值为准**（新建文件同时 `put` + `propset svn:eol-style=native` 也可正确转换）。
- **没有 `svn:eol-style` 属性的文件不做任何转换**，保持原始字节。
- 带 `svn:eol-style=native` 的文件若包含 **CRLF 和 LF 混合换行**，会像官方 `svn commit` 一样报错（`Inconsistent line ending style`，`dry_run` 预演同样报错且零写入），请先统一换行后再提交。
- 返回结果中的 `eol_normalized_files` 字段表示本次因 EOL 归一化而改写内容字节的文件数。`wc_local` 本地工作副本提交（走官方 `svn_client_commit`）本就由 SVN 自己处理 EOL，不受影响。

### 5.3 提交前审阅（Review Sheet）

详见 [第 6 节](#6-提交前代码审阅review-sheet)。

#### 权限受限仓库的跨分支提交（服务端 authz 父目录不可读）
很多仓库只授予账号 `/branches/branch_a`、`<trunk_name>` 等子树的读写权限，而**不授予** `/branches` 目录本身或仓库根 `/` 的读权限（访问父目录报 `E175013`/`E170001`）。
- **工具层自动处理**：`svn_commit` 和 `svn_review_commit`（含零 WC merge 直接提交）会自动探测每个目标文件所在的可读目录祖先链：
  - **同一可读子树内**的所有改动仍合并为**一个原子 revision**（即使中间目录名属于不可读分支下的深层子树，只要事务根直接开在该可读子树上，`open_root` 不会访问其父目录）。
  - **跨权限隔离子树**（例如两个不同分支，且 `/branches` 不可读）自动拆分为**每个授权子树一笔原子提交**，共用同一提交说明并返回 `revisions` 列表与 `split_by_authz: true`。
  - **预检（`dry_run`）对所有子组分别预演并全部回滚**，任何一组不通过都不会写入任何 revision。
  - **部分提交安全恢复**：正式提交若前序子组已入库、后续子组因权限/冲突失败，审阅单会**自动把已提交的文件排除**（`included=false`）并回写 HTML，重试同一审阅单只会提交剩余未提交部分，绝不重复提交。
- **Agent 推荐做法**：跨多分支/多目录需求**只建一张 `kind='ops'` 审阅单**（`ops[].path` 传完整 SVN URL，或相对 `base_url` 的路径），在一份 HTML 里统一审阅全部 diff，用户确认后一次 `svn_review_commit` 即可。不需要为了绕权限而手工拆成多个 `wc_local` 审阅单。如果确实要用 `wc_local` 审阅本地工作副本，传 `include_files` 指定精确文件列表，避免把工作副本里无关的脏文件带进审阅单。
---

## 6. 提交前代码审阅（Review Sheet）

### 6.1 是什么（产出跨会话可用的单文件 HTML 审阅包 + Codex 内嵌 Visualize 审阅）
改完代码后先生成一份审阅单，工具会**自动导出一份完全自包含的单文件 HTML 审阅包（`review_html_path`）**。把它作为本地文件链接发给用户，双击或用浏览器打开（`file://`）即可审阅 diff；用户确认后把 HTML 路径告诉任意会话的 Agent 即可提交。

#### 在 Codex 中：直接内嵌渲染 diff（调用 Codex `visualize`）
在 Codex（CLI / 桌面 App）会话里调用 MCP 审阅工具（或带 Codex 环境变量运行 CLI）时，工具除了返回完整的 `review_html_path`，还会自动返回 `codex_visualize_ref`：
- **对话内直接看 diff，不用切窗口**：`codex_visualize_ref` 是标准的 Codex Visualize 引用（指向当前线程专属目录下的小于 1MB 的 HTML fragment），Agent 在最终回复中原样输出它，Codex 就会直接在对话流里渲染可交互 diff 卡片（支持并排/行内切换、字符级高亮、超宽行横向滚动、字号调节、上一处/下一处变更块跳转、文件切换、深浅色主题自适应），且**默认不再弹外部浏览器窗口**。并排视图采用纯 `div` flex 布局（行号列固定在滚动区外、不随横向滚动移动；左右代码区统一内容宽度并联动横滑），即使遇到超长单行或宿主全局样式也不会出现代码与行号重叠错位。
- **一键发回提交确认**：卡片底部「**确认提交给 Agent**」会把带 `expected_content_sha256` 的提交指令发回当前会话（只有用户点击才会触发）；也可以点「复制提交指令」粘贴到任意会话提交。提交时 `review_file` 渠道也会强校验 `expected_content_sha256`，确保提交的正是用户审阅过的版本。
- **已有 HTML 随时内嵌展示**：对已有的审阅 HTML 调 `svn_review_visualize`（传 `review_file` 或 `review_id`），或 CLI `svn-agent review visualize --file <HTML路径>`，即可生成 `codex_visualize_ref` 在 Codex 内嵌展示。
- **不在 Codex 里（如 DeepSeek Harness、普通终端）**：自动回退为纯本地 `review_html_path`（`file://` 链接）交付，行为完全不变。

`.html` 审阅包把**全部 diff、原始文件精确字节（base64）、`base_url`/`dst_url`、每个文件的乐观锁 `base_rev`、提交说明、SHA-256 完整性哈希**全部打包进一个 HTML 文件里。审阅展示、预演、提交全在客户端本地进程内直接完成，**无需任何常驻 HTTP 服务或后台守护进程**。

#### 跨会话 / Codex 重启后提交
1. **打开 HTML 文件看 diff**：`file://` 直接打开，**0 网络请求**。页面只有一条紧凑信息栏（目标 URL、「复制提交指令给 Agent」「复制文件路径」「打开其他 HTML」按钮）和纯代码 diff 视图。
2. **确认后把 HTML 路径交给 Agent**，说一句话：
   > 「提交这个审阅 HTML 文件：`D:\...\svn-review-commit-rv-xxx.html`」

#### 手机端审阅 → 电脑端提交（跨设备接力）
- 把生成的 `.html` 发到手机（微信文件传输助手 / 邮件 / 网盘等），用手机浏览器打开即可离线审阅（自动切换为**行内 Diff + 自动换行**，底部悬浮「↑ 上一处 / 下一处 ↓」跳转条，侧滑关闭文件抽屉）。
- 审阅确认后点击顶部「**复制指令给 Agent**」：在手机上会自动复制 **`review_id` + `content_sha256`**（而不是手机沙箱路径）+ 文件清单 + 提交说明。
- 把这段指令粘贴回电脑上的任意 Codex 会话发送即可：Agent 会按 `review_id` 在本机定位原审阅单，校验 `expected_content_sha256` 与手机上审阅的内容完全一致后执行提交（提交说明、`included_files` 均支持透传）。指令里也附带了可直接执行的 CLI（`--expect-sha256` 参数）。

Agent 调用 `svn_review_commit`（传 `review_file`），或直接运行 CLI：
```bash
# 查看 HTML 里有什么变更（从原始字节重算 diff）
svn-agent review show --file "D:\path\to\svn-review-commit-xxx.html"

# 服务端事务预演（0 写入，提前检查权限/冲突/提交说明钩子）
svn-agent review dry-run --file "D:\path\to\svn-review-commit-xxx.html"

# 正式提交（自动校验 SHA-256、乐观锁、防重复提交回执，预演通过后原子提交）
svn-agent review commit --file "D:\path\to\svn-review-commit-xxx.html" --approve-first

# 只提交其中一部分文件（例如 f1 和 f3），或临时换提交说明（无需改 HTML）
svn-agent review commit --file "D:\path\to\svn-review-commit-xxx.html" --approve-first --files "f1,f3" --message "refs #12345 ..."

# 或用 UTF-8 无 BOM 的提交说明文件（推荐中文提交说明使用）
svn-agent review commit --file "D:\path\to\svn-review-commit-xxx.html" --approve-first --message-file D:\tmp\svn_log.txt
```

**HTML 审阅包的安全与可靠性保证**：
- **跨会话持久可用**：不依赖后台进程或端口；跨会话、跨天、Codex 重启后仍然可提交，甚至换到另一台装了 `svn-agent` 和凭据的电脑也能提交（零 WC 提交）。
- **防篡改三重校验**：校验包级 `content_sha256` + 每个文件原始字节 SHA-1 哈希 + **强制检查展示的行与 `new_b64` 原始字节重新计算的 diff 完全一致**；给 Agent 的 diff 永远从原始字节实时重算。HTML 打开时也会自动在浏览器内自校验 SHA-256，不一致立即红条警告。
- **防重复提交账本（Receipt）**：提交成功后写入 `<data_dir>/review_receipts/<commit_sha256>.json` 和 HTML 同目录的 `<文件名>.receipt.json`，并把回执写回 HTML；同一份内容再次提交直接返回「此前已提交」，不会写出第二个 revision。
- **提交门禁**：需 `approve_first=true`（用户对话明确授权）；冲突文件、空提交说明、不符合 `message_regex` / `message_placeholder` 或含乱码/BOM 特征的说明一律拒绝。
- **只读对比包不可提交**：跨分支只读对比（`branch_compare`）标记 `readonly=true`，后端硬门禁永久拒绝提交。

![并排 Diff 审阅界面](docs/review_split_diff.png)

![字体与字号实时设置面板](docs/review_font_settings.png)

![并排左右独立横向滑块与联动滚动](docs/review_horizontal_scroll.png)

![跨分支只读对比审阅（branch_compare）](docs/review_branch_compare.png)

审阅单索引与 blob 存放在 `%LOCALAPPDATA%\SvnCliForAgent\reviews\<review_id>\`（供 `review_update` 原地修改使用；审阅与提交只需 `.html` 文件本身）。

### 6.1.1 跨分支差异只读对比（branch_compare）
只想看两个分支/目录/文件的逻辑差异（而不是准备一次提交）时，使用 `svn_compare` 加 `review: true`（CLI `svn-agent compare <url1> <url2> --review`）：
- 生成 `branch_compare` 只读 HTML 审阅包（返回 `review_html_path` 与 `file://` 的 `review_url`），并排展示差异与字符级高亮；
- **不会向 SVN 提交任何内容**，后端硬门禁拦截写操作；
- 顶部展示基准 A → 目标 B URL，并提供「复制差异说明给 Agent」按钮，一键把对比 HTML 路径粘贴回对话让 Agent 分析。

### 6.2 界面能力
- **Diff 视图**：并排对比 / 行内 Diff 切换、行内改动字符级高亮、属性变更单独展示、自动换行、深浅色主题、二进制大小与来源版本标记展示（不内嵌二进制字节）。
- **超宽代码横向滑块（左右双栏独立 + 联动）**：并排视图左（A）、右（B）两栏各自拥有独立的横向滑块，开启工具栏「联动横滑」（默认开启，可取消）时拖动一侧滑块另一侧按比例同步；支持鼠标拖动滑块、`Shift + 滚轮`、悬停代码按 `←` / `→`（`Shift` 加速）、点文件头「⇄ 可横滑」翻一屏。
- **字体与字号自定义**：默认字号 **14px**（支持 `11–24px` 步进、滑块、数字输入与常用尺寸预设）；默认字体 **Windows 为微软雅黑（Microsoft YaHei）**、**macOS 为 SF Mono**；内置 Consolas / Cascadia / JetBrains Mono / Fira Code / Menlo 等预设，并支持输入任意本机字体名实时预览，配置持久化在 `localStorage`。
- **「上一处 diff / 下一处 diff」快速跳转**：工具栏常驻按钮与位置计数，按连续变更块分组跨 hunk、跨文件跳转并循环；每个文件头也有「N 处 diff」直达按钮；快捷键 `n` / `p`（或 `Alt+↓` / `Alt+↑`、`Ctrl+]` / `Ctrl+[`）。
- **面板显隐与过滤**：左侧文件列表可隐藏/展开（窄屏自动抽屉化）、支持文件名搜索与「全部 / 冲突」过滤、全部折叠/展开、右侧详情面板按需开关、字符级高亮与键盘快捷键（`j`/`k` 切文件、`s` 切视图、`t` 字体面板、`/` 聚焦搜索、`Esc` 关闭弹层）。
- **移动端阅览优化**：支持 `viewport-fit=cover` 刘海/底部安全区与 `100dvh` 动态视口高度；触屏手机首次打开默认**行内 Diff + 自动换行**、抽屉收起首屏直接看 diff；行号列紧凑（32px）且 sticky 不重叠；底部常驻悬浮「上一处 / 计数 / 下一处」胶囊条，手动滚动时计数与当前变更框自动跟随；文件抽屉支持侧滑关闭、点文件自动收起；字体设置面板为底部抽屉样式；搜索框/自定义字体输入框字号 ≥16px（防止 iOS Safari 聚焦自动放大）；横屏自动切换紧凑顶栏；手机上复制指令自动改为 `review_id` + `expected_content_sha256` 跨设备接力模式。

![移动端竖屏审阅效果](docs/review_mobile.png)

### 6.3 安全机制
1. **授权确认门禁**：Agent 调 `svn_review_commit` 需传 `approve_first=true`（代表用户已在对话中明确要求提交）。
2. **提交说明与冲突门禁**：若配置了 `message_placeholder` / `message_regex`，占位或不符格式的提交说明会被拦截（可显式 `allow_placeholder_message` 覆盖）；未解决冲突一律拦截。
3. **乐观锁 + 事务预演双保险**：正式提交前先跑事务 dry-run 回滚（0 写入）；文件 `base_rev` 乐观锁确保不覆盖并发修改，失败时事务整体回滚不留半截写入。
4. **只读对比审阅硬门禁**：`branch_compare` 审阅包专用于展示差异，后端 `commit` / `approve` 一律拒绝写操作。
5. **零后台服务**：审阅与提交流程不产生常驻 HTTP 端口或独立后台守护服务，天然没有 Web 端口暴露面。

### 6.4 审阅相关 MCP 工具

| 工具名 | 作用 |
|---|---|
| `svn_review_create` | 通用创建审阅单：**自动生成 `review_html_path` 单文件自包含 HTML**；`kind` 支持 `edit`、`ops`、`merge`（`mode` 可选 `zero_wc`/`sparse_wc`）、`wc_local`、`branch_compare`（只读）；可用 `html_out` 指定 HTML 保存路径 |
| `svn_review_list` | 列出待审/已批准/已提交/已驳回审阅单 |
| `svn_review_get` | 读取审阅状态与 diff；支持传 `review_id` **或** `review_file`（HTML 审阅包路径） |
| `svn_review_update` | 按意见修改（`file_id`+`content` 或 `resolved_overrides`），或传 `rebuild` 原地刷新 diff |
| `svn_review_dry_run` | 执行服务端事务 dry-run 预演（0 写入）；支持 `review_id` 或 `review_file` |
| `svn_review_open` | 以 `file://` 在浏览器打开审阅 HTML（`review_file` 或 `review_id`）；不带参数时返回待审审阅列表 |
| `svn_review_commit` | 提交已审阅内容：支持 `review_id` **或 `review_file`（HTML 审阅包路径）**；支持 `message`/`included_files` 覆盖、防重复提交回执、`force_recommit` |
| `svn_review_export` | 从 `review_id` 或 `review_file` 导出 / 重新导出一份自包含 `.html` 审阅包到指定 `out` 路径 |
| `svn_review_visualize` | 为 `review_file` 或 `review_id` 生成 Codex Visualize 内嵌 diff 片段，返回 `codex_visualize_ref`（在最终回复原样单独一行输出即可内嵌展示） |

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

# 生成合并审阅 HTML，把 review_html_path 发给用户审阅
svn-agent merge --src https://svn.example.com/repos/myproject/trunk/src \
  --dst https://svn.example.com/repos/myproject/branches/release/src \
  --revs 12001 --message "merge r12001" --review
```

### 7.4 审阅单管理 CLI
```bash
svn-agent review list
svn-agent review open                    # 输出待审审阅列表（含 review_html_path）
svn-agent review open <review_id>        # 用浏览器打开指定审阅的 HTML
svn-agent review show <review_id>        # 查看审阅单 JSON
svn-agent review dry-run <review_id>     # 服务端事务预演（0 写入）
svn-agent review commit <review_id> --approve-first  # 提交指定审阅单

# 单文件 HTML 审阅包工作流
svn-agent review create --kind ops --base-url %PY% --ops '[{"action":"put","path":"config.py","content":"X=1\n"}]' --message "refs #12345 ..." --no-open --html-out D:\review.html
svn-agent review show --file D:\review.html
svn-agent review dry-run --file D:\review.html
svn-agent review commit --file D:\review.html --approve-first
svn-agent review open --file D:\review.html   # 以 file:// 打开本地 HTML
```

---

## 8. 测试与验证

仓库自带隔离测试（使用 `svnadmin create` 临时本地仓库，测完自动清理，**不触碰任何远端仓库**）：

```bash
# 1. 本地仓库全生命周期测试（零 WC 提交、乐观锁、三方合并、稀疏 WC 合并）
py -3 -c "import sys; sys.path.insert(0, 'tests'); import e2e_local_repo as t; t.test_local_full_lifecycle()"

# 2. 离线 HTML 审阅全生命周期测试（无后台服务、乐观锁、预演、提交）
py -3 tests/e2e_review_ui.py
py -3 tests/e2e_compare_review.py

# 2.1 提交说明 UTF-8 乱码护栏 / --message-file / fix-log 原生修复测试
py -3 tests/e2e_log_guard.py

# 3. 真实浏览器无头点击回归 + 截图（需要本机安装 Edge 或 Chrome，Node.js 18+）
node tests/browser_ui_check.mjs

# 3.1 移动端视口/触控 E2E（iPhone 390x844、横屏 844x390、Android 360x740，含手势抽屉、底部跳转条、跨设备指令）
node tests/mobile_ui_check.mjs
py -3 tests/e2e_mobile_handoff.py
py -3 tests/e2e_authz_commit.py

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

`native/include/` 下包含 Apache Subversion 与 Apache Portable Runtime (APR) 的 C 头文件（Windows 版），用于与 `libsvn_tsvn.dll` ABI 匹配编译，遵循 **Apache License 2.0**（见 `NOTICE` 与 `native/include/` 内各文件头部版权声明）。运行时依赖的 Subversion 库来自用户本机安装：Windows 使用 TortoiseSVN 的 `libsvn_tsvn.dll` / `libapr_tsvn.dll` / `libaprutil_tsvn.dll`；macOS 使用 Homebrew Subversion 的 `libsvn_*-1.dylib` 与本机对应头文件。本仓库不分发这些二进制文件。
