#!/usr/bin/env python3
"""
E2E tests for svn-agent UTF-8 commit log guard, message_file input, post-commit log verification
and native fix_log / svn_fix_log repair — runs ONLY against isolated local `svnadmin create` repos.

Never touches remote repositories.
"""
import json
import os
import shutil
import subprocess
import sys
import tempfile
import xml.etree.ElementTree as ET

if hasattr(sys.stdout, "reconfigure"):
    sys.stdout.reconfigure(encoding="utf-8", errors="backslashreplace")
if hasattr(sys.stderr, "reconfigure"):
    sys.stderr.reconfigure(encoding="utf-8", errors="backslashreplace")

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
EXE = os.path.join(REPO_ROOT, "target", "release", "svn-agent.exe" if sys.platform == "win32" else "svn-agent")


def run_cli(data_dir, args, repo_root=None, expect_ok=True, cwd=None):
    cmd = [EXE, "--compact", "--data-dir", data_dir]
    if repo_root:
        cmd += ["--repo-root", repo_root]
    cmd += args
    p = subprocess.run(cmd, capture_output=True, timeout=60, cwd=cwd)
    err_txt = p.stderr.decode("utf-8", "replace").strip()
    if expect_ok:
        assert p.returncode == 0, (
            f"CLI failed ({p.returncode}): {' '.join(cmd)}\n"
            f"STDOUT={p.stdout.decode('utf-8', 'replace')}\nSTDERR={err_txt}"
        )
        return json.loads(p.stdout.decode("utf-8")) if p.stdout.strip() else None
    assert p.returncode != 0, f"Expected CLI failure but succeeded: {' '.join(cmd)}"
    return extract_error(err_txt)


def extract_error(err_txt):
    for line in reversed(err_txt.splitlines()):
        line = line.strip()
        if line.startswith("{"):
            try:
                obj = json.loads(line)
                return obj.get("error", err_txt)
            except Exception:
                pass
    return err_txt


def run_tool(data_dir, tool, args, repo_root):
    return run_cli(data_dir, ["call", tool, json.dumps(args, ensure_ascii=False)], repo_root=repo_root)


def run_tool_expect_err(data_dir, tool, args, repo_root):
    p = subprocess.run(
        [EXE, "--compact", "--data-dir", data_dir, "--repo-root", repo_root,
         "call", tool, json.dumps(args, ensure_ascii=False)],
        capture_output=True, timeout=60,
    )
    assert p.returncode != 0, f"Expected tool {tool} to fail, got: {p.stdout.decode('utf-8', 'replace')}"
    return extract_error(p.stderr.decode("utf-8", "replace").strip())


def svn_cli(args):
    p = subprocess.run(["svn"] + args, capture_output=True, timeout=60)
    assert p.returncode == 0, f"svn {args} failed: {p.stderr.decode('utf-8', 'replace')}"
    return p.stdout


def repo_log_xml(repo_url, rev):
    raw = svn_cli(["log", "--xml", "-r", str(rev), repo_url])
    root = ET.fromstring(raw.decode("utf-8"))
    entry = root.find("logentry")
    msg = entry.find("msg") if entry is not None else None
    return "" if (msg is None or msg.text is None) else msg.text.replace("\r\n", "\n").rstrip("\n")


def main():
    assert os.path.isfile(EXE), f"Binary not found: {EXE}. Run `py -3 build.py` first."
    tmp = tempfile.mkdtemp(prefix="svnagent_logguard_")
    try:
        repo_dir = os.path.join(tmp, "repo")
        subprocess.run(["svnadmin", "create", repo_dir], check=True, capture_output=True)
        hooks_dir = os.path.join(repo_dir, "hooks")
        if sys.platform == "win32":
            hook_path = os.path.join(hooks_dir, "pre-revprop-change.bat")
            with open(hook_path, "w", encoding="ascii", newline="\r\n") as f:
                f.write("@echo off\r\nexit /b 0\r\n")
        else:
            hook_path = os.path.join(hooks_dir, "pre-revprop-change")
            with open(hook_path, "w", encoding="utf-8", newline="\n") as f:
                f.write("#!/bin/sh\nexit 0\n")
            os.chmod(hook_path, 0o755)

        repo_url = "file:///" + repo_dir.replace("\\", "/")
        data_dir = os.path.join(tmp, "data")
        os.makedirs(data_dir, exist_ok=True)
        with open(os.path.join(data_dir, "config.json"), "w", encoding="utf-8") as f:
            json.dump({"default_url": repo_url, "message_regex": r"refs\s*#\d+"}, f)

        cn_log = "refs #10001 中文提交说明：修复资源下载与合并问题（含标点，引号\"测试\"）"

        print("=== [1] Native zero-WC commit with Chinese message writes exact UTF-8 svn:log ===")
        r = run_tool(data_dir, "commit", {
            "base_url": repo_url,
            "ops": [{"action": "put", "path": "trunk/a.py", "content": "print('a1')\n"}],
            "message": cn_log,
            "dry_run": False,
        }, repo_url)
        assert r["committed"] and r["revision"] == 1, r
        assert r["log_verification"]["all_match_expected"] is True, r.get("log_verification")
        assert repo_log_xml(repo_url, 1) == cn_log, f"log mismatch: {repo_log_xml(repo_url, 1)!r}"
        print("  r1 log exact UTF-8 verified via svn log --xml and native revprop verification!")

        print("=== [2] Mojibake / BOM messages are rejected on ALL entry points ===")
        bad_messages = [
            "refs #10001 " + "\ufffd\ufffd\ufffd",  # U+FFFD replacement clusters
            "\ufeffrefs #10001 BOM头测试",  # BOM at start
            "refs #10001 " + "中文文件".encode("utf-8").decode("latin1"),  # UTF-8 read as Latin-1
            "refs #10001 " + "更新版本日志".encode("utf-8").decode("gbk", "strict"),  # lossless UTF-8 read as GBK
        ]
        for idx, bm in enumerate(bad_messages):
            for is_dry in (True, False):
                msg = run_tool_expect_err(data_dir, "commit", {
                    "base_url": repo_url,
                    "ops": [{"action": "put", "path": f"trunk/bad{idx}.py", "content": "x=1\n"}],
                    "message": bm,
                    "dry_run": is_dry,
                }, repo_url)
                assert "乱码护栏" in msg, f"case {idx} dry_run={is_dry}: {msg}"

        st = run_cli(data_dir, ["ls", repo_url + "/trunk"], repo_root=repo_url)
        assert [e["name"] for e in st["entries"]] == ["a.py"], st
        print(f"  {len(bad_messages)} mojibake/BOM patterns blocked on dry-run AND real commit; HEAD still r1.")

        rc_err = run_tool_expect_err(data_dir, "review_create", {
            "kind": "ops", "base_url": repo_url,
            "ops": [{"action": "put", "path": "trunk/a.py", "content": "print('a2')\n"}],
            "message": "refs #10001 " + "中文提交".encode("utf-8").decode("latin1"),
            "open": False,
        }, repo_url)
        assert "乱码护栏" in rc_err, rc_err

        cr = run_tool(data_dir, "review_create", {
            "kind": "edit", "url": repo_url + "/trunk/a.py", "content": "print('a2')\n",
            "message": cn_log, "open": False,
        }, repo_url)
        rid = cr["review_id"]
        hpath = cr["review_html_path"]
        err_ph = run_cli(
            data_dir,
            ["review", "commit", rid, "--approve-first", "--allow-placeholder-message",
             "--message", "中文提交".encode("utf-8").decode("latin1")],
            repo_root=repo_url, expect_ok=False,
        )
        assert "乱码护栏" in err_ph, err_ph
        print("  review_create & review_commit (even allow_placeholder_message=true) reject mojibake!")

        print("=== [3] message_file / --message-file: UTF-8 no-BOM accepted; BOM / GBK / UTF-16 / .ps1 rejected ===")
        mf_dir = os.path.join(tmp, "msgs")
        os.makedirs(mf_dir, exist_ok=True)
        utf8_mf = os.path.join(mf_dir, "msg_utf8.txt")
        msg_file_text = "refs #10002 来自UTF-8无BOM文件的提交说明\n第二行详细说明：重试与回退"
        with open(utf8_mf, "wb") as f:
            f.write(msg_file_text.encode("utf-8"))

        ops_json = json.dumps([{"action": "put", "path": "trunk/mf.py", "content": "mf=1\n"}], ensure_ascii=False)
        rc_mf = run_cli(data_dir, ["commit", "--base-url", repo_url, "--ops", ops_json, "--message-file", utf8_mf],
                        repo_root=repo_url)
        assert rc_mf["committed"] and rc_mf["revision"] == 2, rc_mf
        assert rc_mf["log_verification"]["all_match_expected"] is True
        assert repo_log_xml(repo_url, 2) == msg_file_text.replace("\r\n", "\n")
        print("  `svn-agent commit --message-file` committed exact Chinese UTF-8 (r2)")

        rel_mf = os.path.join("msgs", "msg_rel.txt")
        msg_rel_text = "refs #10003 相对路径 message_file 测试"
        with open(os.path.join(mf_dir, "msg_rel.txt"), "wb") as f:
            f.write(msg_rel_text.encode("utf-8"))
        r_rel = run_cli(data_dir, ["commit", "--base-url", repo_url, "--ops",
                                   json.dumps([{"action": "put", "path": "trunk/rel.py", "content": "r=1\n"}]),
                                   "--message-file", rel_mf], repo_root=repo_url, cwd=tmp)
        assert r_rel["committed"] and repo_log_xml(repo_url, r_rel["revision"]) == msg_rel_text

        r_rc_mf = run_cli(data_dir, ["review", "commit", "--file", hpath, "--approve-first", "--message-file", utf8_mf],
                          repo_root=repo_url)
        rev_rc = r_rc_mf.get("revision") or r_rc_mf.get("commit_result", {}).get("revision")
        assert rev_rc and repo_log_xml(repo_url, rev_rc) == msg_file_text.replace("\r\n", "\n"), r_rc_mf
        print("  `review commit --file ... --message-file` committed exact Chinese UTF-8 log")

        bom_f = os.path.join(mf_dir, "bom.txt")
        with open(bom_f, "wb") as f:
            f.write(b"\xef\xbb\xbf" + msg_file_text.encode("utf-8"))
        utf16_f = os.path.join(mf_dir, "utf16.txt")
        with open(utf16_f, "wb") as f:
            f.write(b"\xff\xfe" + msg_file_text.encode("utf-16-le"))
        gbk_f = os.path.join(mf_dir, "gbk.txt")
        with open(gbk_f, "wb") as f:
            f.write(msg_file_text.encode("gbk"))
        ps1_f = os.path.join(mf_dir, "gen_log.ps1")
        with open(ps1_f, "wb") as f:
            f.write(msg_file_text.encode("utf-8"))

        for label, fpath, expect_kw in [
            ("UTF-8 BOM", bom_f, "BOM"),
            ("UTF-16 BOM", utf16_f, "UTF-16"),
            ("GBK file", gbk_f, "GBK"),
            (".ps1 file", ps1_f, ".ps1"),
        ]:
            for cmd_args in [
                ["commit", "--base-url", repo_url, "--ops", ops_json, "--message-file", fpath],
                ["review", "dry-run", "--file", hpath, "--message-file", fpath],
            ]:
                err = run_cli(data_dir, cmd_args, repo_root=repo_url, expect_ok=False)
                assert expect_kw in err and ("UTF-8" in err or "Python" in err), f"{label} ({cmd_args[0]}): {err}"
            err_tool = run_tool_expect_err(data_dir, "commit", {
                "base_url": repo_url,
                "ops": [{"action": "put", "path": "trunk/nope.py", "content": "n=1\n"}],
                "message_file": fpath,
                "message": "refs #99999 正常但被坏文件覆盖时应拦截",
            }, repo_url)
            assert expect_kw in err_tool, f"tool {label}: {err_tool}"
        print("  BOM / UTF-16 / GBK / .ps1 files all rejected with clear Python instructions!")

        print("=== [4] fix-log / svn_fix_log repairs garbled existing revprop logs natively ===")
        garbled_log = "修复物理和碰撞资源加载乱码".encode("utf-8").decode("latin1")
        r_bad_rev = run_cli(
            data_dir,
            ["commit", "--base-url", repo_url, "--ops",
             json.dumps([{"action": "put", "path": "trunk/fix_target.py", "content": "t=1\n"}]),
             "--message", "refs #10009 待变乱码的临时提交"],
            repo_root=repo_url,
        )["revision"]
        latin1_file = os.path.join(mf_dir, "latin1.txt")
        with open(latin1_file, "wb") as f:
            f.write(garbled_log.encode("utf-8"))
        svn_cli(["propset", "svn:log", "--revprop", "-r", str(r_bad_rev), "-F", latin1_file, "--encoding", "UTF-8", repo_url])
        stored_bad_1 = repo_log_xml(repo_url, r_bad_rev)
        print(f"  Injected garbled log via ANSI -F (no --encoding): {stored_bad_1!r}")
        assert stored_bad_1 == garbled_log, stored_bad_1

        fixed = run_cli(data_dir, ["fix-log", "--url", repo_url, "-r", str(r_bad_rev), "--dry-run"], repo_root=repo_url)
        assert fixed["dry_run"] and fixed["changed"] is False, fixed
        assert repo_log_xml(repo_url, r_bad_rev) == stored_bad_1

        fixed_real = run_cli(data_dir, ["fix-log", "--url", repo_url, "-r", str(r_bad_rev)], repo_root=repo_url)
        assert fixed_real["changed"] and fixed_real["verified"] is True, fixed_real
        assert repo_log_xml(repo_url, r_bad_rev) == "修复物理和碰撞资源加载乱码", repo_log_xml(repo_url, r_bad_rev)

        lossless_src = "更新版本日志说明"
        lossless_gbkmix = lossless_src.encode("utf-8").decode("gbk", "strict")
        g_utf8_file2 = os.path.join(mf_dir, "lossless_gbkmix.txt")
        with open(g_utf8_file2, "wb") as f:
            f.write(lossless_gbkmix.encode("utf-8"))
        r_ll_rev = run_cli(
            data_dir,
            ["commit", "--base-url", repo_url, "--ops",
             json.dumps([{"action": "put", "path": "trunk/fix_ll.py", "content": "t=3\n"}]),
             "--message", "refs #10011 lossless test"],
            repo_root=repo_url,
        )["revision"]
        svn_cli(["propset", "svn:log", "--revprop", "-r", str(r_ll_rev), "-F", g_utf8_file2, "--encoding", "UTF-8", repo_url])
        fix_ll = run_tool(data_dir, "svn_fix_log", {"url": repo_url, "rev": r_ll_rev}, repo_url)
        assert fix_ll["changed"] and fix_ll["verified"] is True, fix_ll
        assert repo_log_xml(repo_url, r_ll_rev) == lossless_src, repo_log_xml(repo_url, r_ll_rev)
        print(f"  Lossless GBK mojibake {lossless_gbkmix!r} auto-restored to {lossless_src!r} via svn_fix_log!")

        r_exp_rev = run_cli(
            data_dir,
            ["commit", "--base-url", repo_url, "--ops",
             json.dumps([{"action": "put", "path": "trunk/fix_exp.py", "content": "t=4\n"}]),
             "--message", "refs #10012 explicit fix"],
            repo_root=repo_url,
        )["revision"]
        svn_cli(["propset", "svn:log", "--revprop", "-r", str(r_exp_rev), "-F", latin1_file, "--encoding", "UTF-8", repo_url])
        exp_fix = run_cli(data_dir, ["fix-log", "--url", repo_url, "-r", str(r_exp_rev), "--message-file", utf8_mf], repo_root=repo_url)
        assert exp_fix["verified"] and repo_log_xml(repo_url, r_exp_rev) == msg_file_text.replace("\r\n", "\n")

        fffd_log = "refs #10012 这是\ufffd\ufffd乱码"
        fffd_file = os.path.join(mf_dir, "fffd.txt")
        with open(fffd_file, "wb") as f:
            f.write(fffd_log.encode("utf-8"))
        svn_cli(["propset", "svn:log", "--revprop", "-r", str(r_exp_rev), "-F", fffd_file, "--encoding", "UTF-8", repo_url])
        no_auto = run_tool(data_dir, "svn_fix_log", {"url": repo_url, "rev": r_exp_rev}, repo_url)
        assert no_auto["changed"] is False and "显式传入" in no_auto["message"], no_auto
        bad_new_fix = run_tool_expect_err(data_dir, "svn_fix_log", {
            "url": repo_url, "rev": r_exp_rev, "message": "refs #10012 \ufffd\ufffd坏log",
        }, repo_url)
        assert "乱码护栏" in bad_new_fix, bad_new_fix
        assert repo_log_xml(repo_url, r_exp_rev) == fffd_log, "bad fix must not touch remote log"
        print("  Non-reversible U+FFFD handled safely (refuses blind overwrite; explicit clean message works).")

        print("=== [5] MCP tools/list exposes svn_fix_log (31 tools) and instructions mention log guard ===")
        p = subprocess.run([EXE, "mcp", "--data-dir", data_dir, "--repo-root", repo_url], input=(
            json.dumps({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}) + "\n" +
            json.dumps({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}) + "\n"
        ).encode("utf-8"), capture_output=True, timeout=20)
        lines = [json.loads(l) for l in p.stdout.decode("utf-8").splitlines() if l.strip().startswith("{")]
        tools = [x for x in lines if x.get("id") == 2][0]["result"]["tools"]
        names = [t["name"] for t in tools]
        assert len(tools) == 31 and "svn_fix_log" in names, (len(tools), names)
        instr = [x for x in lines if x.get("id") == 1][0]["result"]["instructions"]
        assert "svn commit -m" in instr and "UTF-8" in instr and "--encoding UTF-8" in instr
        print("  MCP 31 tools + log encoding instructions verified!")

        print("=== [6] Real `svn` CLI -F mis-encoding recovery via svn-agent fix-log ===")
        wc_dir = os.path.join(tmp, "wc")
        svn_cli(["checkout", repo_url + "/trunk", wc_dir])
        ext_log = "refs #10088 外部svn提交的中文说明：合并与资源打包"
        ext_utf8_f = os.path.join(mf_dir, "external_utf8_no_bom.txt")
        with open(ext_utf8_f, "wb") as f:
            f.write(ext_log.encode("utf-8"))

        # Case A: Correct `svn commit -F <utf8_no_bom> --encoding UTF-8` produces exact UTF-8 log
        f_ok = os.path.join(wc_dir, "ext_ok.py")
        with open(f_ok, "w", encoding="utf-8") as f:
            f.write("ok = 1\n")
        svn_cli(["add", f_ok])
        svn_cli(["commit", f_ok, "-F", ext_utf8_f, "--encoding", "UTF-8"])
        head_ok = run_cli(data_dir, ["ls", repo_url + "/trunk"], repo_root=repo_url)["entries"][0]
        info_ok = run_cli(data_dir, ["info", repo_url + "/trunk/ext_ok.py"], repo_root=repo_url)["stat"]
        rev_ok = info_ok["created_rev"]
        assert repo_log_xml(repo_url, rev_ok) == ext_log, repo_log_xml(repo_url, rev_ok)
        print(f"  Correct CLI `svn commit -F ... --encoding UTF-8` verified clean UTF-8 at r{rev_ok} (encoding flag IS essential!)")

        # Case B: Missing `--encoding UTF-8` -> classic `ä¸­æ–‡` mojibake in repo -> fixed by `svn-agent fix-log`
        f_bad = os.path.join(wc_dir, "ext_bad.py")
        with open(f_bad, "w", encoding="utf-8") as f:
            f.write("bad = 1\n")
        svn_cli(["add", f_bad])
        svn_cli(["commit", f_bad, "-F", ext_utf8_f])  # intentionally omit --encoding UTF-8
        info_bad = run_cli(data_dir, ["info", repo_url + "/trunk/ext_bad.py"], repo_root=repo_url)["stat"]
        rev_bad = info_bad["created_rev"]
        bad_in_repo = repo_log_xml(repo_url, rev_bad)
        assert bad_in_repo != ext_log and bad_in_repo != ext_log.encode("utf-8").decode("gbk", "replace"), (
            "Environment did not mojibake on -F without --encoding; verifying what got stored",
            bad_in_repo,
        )
        print(f"  Reproduced mojibake from missing --encoding: {bad_in_repo!r}")
        auto_ext = run_cli(data_dir, ["fix-log", "--url", repo_url, "-r", str(rev_bad), "--dry-run"], repo_root=repo_url)
        assert auto_ext.get("proposed_log") == ext_log, ("expected auto restoration of missing --encoding mojibake", auto_ext)
        assert repo_log_xml(repo_url, rev_bad) == bad_in_repo  # dry-run must not write
        fix_ext = run_cli(data_dir, ["fix-log", "--url", repo_url, "-r", str(rev_bad), "--message-file", ext_utf8_f], repo_root=repo_url)
        assert fix_ext["verified"] and repo_log_xml(repo_url, rev_bad) == ext_log, fix_ext
        print(f"  Auto-restore dry-run + explicit --message-file repair both verified on r{rev_bad}!")

        print("=== [7] wc_local (local working copy) commit path handles Chinese UTF-8 + readback verify ===")
        f_local = os.path.join(wc_dir, "wc_local_cn.py")
        with open(f_local, "w", encoding="utf-8") as f:
            f.write("msg = '中文内容'\n")
        svn_cli(["add", f_local])
        wc_msg = "refs #10099 本地WC提交中文日志测试"
        # wc_local review + commit with --message-file
        wcr = run_tool(data_dir, "review_create", {
            "kind": "wc_local", "wc_path": wc_dir, "include_files": ["wc_local_cn.py"],
            "message": "refs #10099 占位", "open": False,
        }, repo_url)
        wch = wcr["review_html_path"]
        mwf = os.path.join(mf_dir, "wc_local_msg.txt")
        with open(mwf, "wb") as f:
            f.write(wc_msg.encode("utf-8"))
        wcm = run_cli(data_dir, ["review", "commit", "--file", wch, "--approve-first", "--message-file", mwf],
                      repo_root=repo_url)
        commit_info = wcm.get("commit_info") or wcm.get("commit_result") or wcm
        print(f"  wc_local commit result keys: {list(wcm.keys())[:12]}")
        head_info = run_cli(data_dir, ["info", repo_url + "/trunk/wc_local_cn.py"], repo_root=repo_url)["stat"]
        wc_rev = head_info["created_rev"]
        assert repo_log_xml(repo_url, wc_rev) == wc_msg, (wc_rev, repo_log_xml(repo_url, wc_rev), wc_msg)
        # Rejected mojibake on wc_local
        with open(f_local, "w", encoding="utf-8") as f:
            f.write("msg = '中文内容2'\n")
        err_wc_bad = run_cli(data_dir, ["review", "create", "--kind", "wc_local", "--wc-path", wc_dir,
                                        "--include-files", "wc_local_cn.py",
                                        "--message", "中文日志".encode("utf-8").decode("latin1"), "--no-open"],
                             repo_root=repo_url, expect_ok=False)
        assert "乱码护栏" in err_wc_bad, err_wc_bad
        print(f"  wc_local Chinese UTF-8 commit verified clean at r{wc_rev}, mojibake blocked on review creation!")

        print("\nALL LOG GUARD E2E TESTS PASSED!")
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    main()
