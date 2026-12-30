"""End-to-end tests for self-contained single-file HTML review bundles (cross-session / Codex restart safe).

Safety: uses ONLY local isolated `svnadmin create` repositories (file:// URLs). Never writes to remote servers.
"""
import json
import os
import re
import shutil
import subprocess
import tempfile

def __file_uri__(path):
    from pathlib import Path
    return Path(path).resolve().as_uri()


PROJ = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
EXE = os.path.join(PROJ, "target", "release", "svn-agent.exe" if os.name == "nt" else "svn-agent")


def cli(args, expect_ok=True, timeout=60):
    p = subprocess.run([EXE] + args, capture_output=True, timeout=timeout)
    out = p.stdout.decode("utf-8", "replace").strip()
    err = p.stderr.decode("utf-8", "replace").strip()
    parsed = None
    for line in (out + "\n" + err).splitlines():
        line = line.strip()
        if line.startswith("{") or line.startswith("["):
            try:
                parsed = json.loads(line)
                break
            except Exception:
                pass
    if expect_ok:
        is_err = isinstance(parsed, dict) and parsed.get("ok") is False
        assert p.returncode == 0 and parsed is not None and not is_err, (
            f"CLI failed: {args}\nrc={p.returncode}\nout={out}\nerr={err}"
        )
        return parsed
    assert p.returncode != 0, f"Expected CLI failure but succeeded: {args} -> {out or err}"
    return (out + "\n" + err)


def extract_payload(html_path):
    txt = open(html_path, "r", encoding="utf-8").read()
    m = re.search(r'<script[^>]*id="svn-agent-review-data"[^>]*>(.*?)</script>', txt, re.S)
    assert m, "bundle JSON script tag missing"
    return json.loads(m.group(1)), txt


def main():
    print("=== E2E: Self-contained HTML review bundle (cross-session & restart safety) ===")
    work = tempfile.mkdtemp(prefix="svn_bundle_e2e_")
    data_dir1 = os.path.join(work, "data_session_A")
    data_dir2 = os.path.join(work, "data_session_B_fresh")  # Fresh session with its own brand-new data_dir
    try:
        repo = os.path.join(work, "repo")
        subprocess.run(["svnadmin", "create", repo], check=True, timeout=30)
        root_url = __file_uri__(repo)

        # 1. Seed repository
        base_ops = [
            {"action": "mkdir", "path": "trunk"},
            {"action": "mkdir", "path": "branches"},
            {"action": "put", "path": "trunk/a.py", "content": "def foo():\n    return 1\n\nVALUE = 10\n"},
            {"action": "put", "path": "trunk/b.py", "content": "def bar():\n    return 'x'\n"},
            {"action": "put", "path": "trunk/c.py", "content": "KEEP_UNCHANGED = True\n"},
        ]
        cli(["--compact", "--repo-root", root_url, "--data-dir", data_dir1, "call", "commit",
             json.dumps({"base_url": root_url, "ops": base_ops, "message": "init r1", "dry_run": False})])

        # 2. Session A creates a review with open=false (no HTTP server started at all)
        create_res = cli([
            "--compact", "--repo-root", root_url, "--data-dir", data_dir1,
            "review", "create", "--kind", "ops", "--base-url", root_url + "/trunk",
            "--title", "跨会话提交示例", "--message", "refs #12345 update batch & foo logic",
            "--ops", json.dumps([
                {"action": "put", "path": "a.py", "content": "def foo():\n    return 42\n\nVALUE = 10\n"},
                {"action": "put", "path": "b.py", "content": "def bar():\n    return 'updated'\n"},
                {"action": "put", "path": "c.py", "content": "SHOULD_NOT_BE_COMMITTED = True\n"},
                {"action": "put", "path": "new_file.py", "content": "NEWLY_ADDED = 1\n"},
            ], ensure_ascii=False),
            "--no-open",
        ])
        html_path = create_res.get("review_html_path")
        assert html_path and os.path.isfile(html_path), f"review_html_path missing: {create_res}"
        assert create_res.get("server_running") is False, f"--no-open must NOT start HTTP server: {create_res}"
        assert not os.path.exists(os.path.join(data_dir1, "review_server.json")), "review_server.json must not exist after --no-open"
        rurl = str(create_res.get("review_url") or "")
        assert rurl.startswith("file:///") and rurl.endswith(".html"), f"review_url must be a file:// URL to .html, got {rurl}"
        # Passing the file:// URL directly as review_file must work too
        via_url = cli(["--compact", "--data-dir", data_dir2, "review", "show", "--file", rurl, "--brief"])
        assert via_url.get("id") == create_res["review_id"], via_url
        from urllib.parse import unquote, urlparse
        parsed_u = urlparse(rurl)
        decoded_path = unquote(parsed_u.path)
        if os.name == "nt" and re.match(r"^/[A-Za-z]:", decoded_path):
            decoded_path = decoded_path[1:]
        assert os.path.isfile(decoded_path) and os.path.samefile(decoded_path, html_path), f"review_url path {decoded_path} != html_path {html_path}"
        assert "review_html_path" in create_res.get("next_step", ""), "next_step must tell agents to hand off review_html_path"
        payload, html_txt = extract_payload(html_path)
        assert payload["schema"] == "svn-agent/review-bundle/v1"
        assert payload["readonly"] is False
        assert len(payload["review"]["files"]) == 4
        assert "</script>" not in json.dumps(payload, ensure_ascii=False)  # JSON escaping safe (literal check on html script block below)
        m_blk = re.search(r'<script[^>]*id="svn-agent-review-data"[^>]*>(.*?)</script>', html_txt, re.S)
        assert "</script>" not in m_blk.group(1)
        print("  [1] Review creation auto-exported self-contained HTML (open=false, no HTTP server needed):", html_path)

        # 3. Read HTML bundle from Session B (completely separate data_dir)
        b_args = ["--compact", "--repo-root", root_url, "--data-dir", data_dir2]
        got = cli(b_args + ["review", "show", "--file", html_path])
        assert len(got.get("files", [])) == 4 and any(".diff" not in k or "diff" in f for f in got["files"] for k in [f.get("diff", "")] ), got
        assert any("return 42" in (f.get("diff") or "") for f in got["files"]), "diff not embedded/parsed properly"
        print("  [2] Fresh session read bundle via svn_review_get(review_file=...) and saw exact diffs")

        # 4. Commit without approval must be rejected by gate
        err_txt = cli(b_args + ["review", "commit", "--file", html_path], expect_ok=False)
        assert "批准" in err_txt or "approve" in err_txt.lower(), err_txt
        print("  [3] Unapproved HTML commit correctly blocked by safety gate")

        # 5. Dry-run via HTML (0 writes) then partial commit (exclude c.py, exclude new_file.py to also test included_files)
        dr = cli(b_args + ["review", "dry-run", "--file", html_path, "--message", "refs #12345 partial approved set"])
        assert dr.get("dry_run_ok") is True, dr
        check_c = cli(b_args + ["cat", root_url + "/trunk/c.py"])
        assert "SHOULD_NOT_BE_COMMITTED" not in check_c["content"], "dry-run must not write to repo!"
        print("  [4] HTML dry-run passed with 0 writes")

        commit1 = cli(b_args + [
            "review", "commit", "--file", html_path, "--approve-first",
            "--message", "refs #12345 partial approved set",
            "--files", "f1,f2",
        ])
        assert commit1.get("committed") is True, commit1
        rev_after_first = int(commit1["revision"])
        assert commit1.get("receipt_saved_at") and os.path.isfile(commit1["receipt_saved_at"])
        a_content = cli(b_args + ["cat", root_url + "/trunk/a.py"])["content"]
        c_content = cli(b_args + ["cat", root_url + "/trunk/c.py"])["content"]
        assert "return 42" in a_content
        assert "SHOULD_NOT_BE_COMMITTED" not in c_content
        print(f"  [5] Cross-session partial commit via HTML succeeded -> SVN r{rev_after_first} (a.py committed, c.py untouched)")

        # 6. Duplicate commit protection: same effective params must NOT create another revision
        commit2 = cli(b_args + [
            "review", "commit", "--file", html_path, "--approve-first",
            "--message", "refs #12345 partial approved set",
            "--files", "f1,f2",
        ])
        assert commit2.get("already_committed") is True or commit2.get("duplicate_blocked") is True, commit2
        assert int(commit2["revision"]) == rev_after_first, commit2
        head_log = cli(b_args + ["log", root_url + "/trunk", "-l", "3"])
        assert int(head_log[0]["rev"]) == rev_after_first, "HEAD advanced despite duplicate guard!"
        print("  [6] Duplicate-commit receipt blocked a second SVN revision")

        # 7. Commit remaining files (original message from HTML, different subset -> different commit_sha256)
        commit3 = cli(b_args + [
            "review", "commit", "--file", html_path, "--approve-first", "--files", "f4",
        ])
        # Original message in HTML was 'refs #12345 update batch & foo logic' -> valid
        assert commit3.get("committed") is True, commit3
        assert cli(b_args + ["cat", root_url + "/trunk/new_file.py"])["content"].strip() == "NEWLY_ADDED = 1"
        print(f"  [7] Remaining subset from same HTML committed as r{commit3['revision']} with original message")

        # 8. Tamper detection: modify embedded JSON -> rejected
        tamper_html = os.path.join(work, "tampered.html")
        bad_txt = html_txt.replace("return 42", "return 999", 1)
        if bad_txt == html_txt:
            # diff lines store "return 42" with '+' prefix or 'new_b64'; mutate base_url safely
            bad_txt = html_txt.replace('"title":"跨会话提交示例"', '"title":"hacked title"', 1)
        open(tamper_html, "w", encoding="utf-8").write(bad_txt)
        err_tamper = cli(b_args + ["review", "show", "--file", tamper_html], expect_ok=False)
        assert "完整性" in err_tamper or "哈希" in err_tamper or "损坏" in err_tamper, err_tamper
        print("  [8] Tampered HTML rejected by SHA-256 / blob integrity check")

        # 9. Read-only branch_compare bundle refuses commit
        rc_bundle = cli([
            "--compact", "--repo-root", root_url, "--data-dir", data_dir1,
            "compare", root_url + "/trunk", root_url + "/branches", "--review", "--no-open",
        ])
        ro_html = rc_bundle.get("review_html_path") or rc_bundle.get("result", {}).get("review_html_path")
        # If compare returns nested result fields, re-export from review_id
        if not ro_html:
            rid = rc_bundle.get("review_id") or rc_bundle.get("result", {}).get("review_id")
            exp = cli(["--compact", "--repo-root", root_url, "--data-dir", data_dir1, "review", "export", rid])
            ro_html = exp["review_html_path"]
        assert ro_html and os.path.isfile(ro_html), rc_bundle
        ro_err = cli(b_args + ["review", "commit", "--file", ro_html, "--approve-first"], expect_ok=False)
        assert "只读" in ro_err or "readonly" in ro_err.lower(), ro_err
        print("  [9] Read-only HTML bundle hard-rejected for commit")

        # 10. Optimistic lock across sessions: colleague modifies remote file after HTML was generated -> must NOT overwrite!
        stale_rv = cli([
            "--compact", "--repo-root", root_url, "--data-dir", data_dir1,
            "review", "create", "--kind", "edit", "--url", root_url + "/trunk/b.py",
            "--old", "updated", "--new", "stale_agent_change",
            "--message", "refs #12345 stale edit test", "--no-open",
        ])
        stale_html = stale_rv["review_html_path"]
        # Colleague commits a newer change to b.py remotely AFTER the HTML was exported
        cli([
            "--compact", "--repo-root", root_url, "--data-dir", data_dir1,
            "edit", root_url + "/trunk/b.py", "--old", "updated", "--new", "colleague_concurrent_change", "--commit",
            "--message", "refs #12345 colleague concurrent edit",
        ])
        stale_err = cli(b_args + ["review", "commit", "--file", stale_html, "--approve-first"], expect_ok=False)
        assert "Out of date" in stale_err or "冲突" in stale_err or "预演" in stale_err, stale_err
        b_now = cli(b_args + ["cat", root_url + "/trunk/b.py"])["content"]
        assert "colleague_concurrent_change" in b_now, "HTML commit overwrote colleague's concurrent edit!"
        print("  [10] Stale HTML base_rev optimistic lock prevented overwriting colleague's concurrent edit")

        # 11. Commit works WITHOUT passing --repo-root (URL in HTML is absolute; repos_root discovered from session)
        nr_rv = cli([
            "--compact", "--repo-root", root_url, "--data-dir", data_dir1,
            "review", "create", "--kind", "edit", "--url", root_url + "/trunk/a.py",
            "--old", "VALUE = 10", "--new", "VALUE = 11",
            "--message", "refs #12345 no-repo-root commit", "--no-open",
        ])
        nr_html = nr_rv["review_html_path"]
        nr_res = cli(["--compact", "--data-dir", data_dir2, "review", "commit", "--file", nr_html, "--approve-first"])
        assert nr_res.get("committed") is True, nr_res
        assert "VALUE = 11" in cli(["--compact", "--data-dir", data_dir2, "cat", root_url + "/trunk/a.py"])["content"]
        print(f"  [11] Cross-session commit succeeded without --repo-root (resolved r{nr_res['revision']})")

        print("ALL HTML BUNDLE CLI/MCP-BACKEND E2E TESTS PASSED!")
    finally:
        # Ensure any review server spawned for this isolated data_dir is stopped cleanly
        for dd in (data_dir1, data_dir2):
            subprocess.run([EXE, "--data-dir", dd, "review", "server", "stop"], capture_output=True, timeout=10)
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    main()
