#!/usr/bin/env python3
"""End-to-end test for cross-device (phone HTML viewer -> desktop Agent) review handoff.
Uses an isolated local `svnadmin create` repository only.
"""
import json
import os
import re
import subprocess
import tempfile

def __file_uri__(path):
    from pathlib import Path
    return Path(path).resolve().as_uri()


PROJ = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
EXE = os.path.join(PROJ, "target", "release", "svn-agent.exe" if os.name == "nt" else "svn-agent")


def run_cli(args, data_dir, repo_root, check=True):
    cmd = [EXE, "--compact", "--data-dir", data_dir, "--repo-root", repo_root] + args
    p = subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=60)
    if check and p.returncode != 0:
        raise AssertionError(f"CLI failed ({p.returncode}): {' '.join(cmd[:12])}\nstdout={p.stdout}\nstderr={p.stderr}")
    out = (p.stdout or "").strip()
    try:
        val = json.loads(out) if out else {}
    except json.JSONDecodeError:
        val = {"raw": out}
    return p.returncode, val


def main():
    with tempfile.TemporaryDirectory(prefix="svn-mobile-handoff-") as work:
        data_dir = os.path.join(work, "data")
        repo_dir = os.path.join(work, "repo")
        subprocess.run(["svnadmin", "create", repo_dir], check=True)
        root_url = __file_uri__(repo_dir)

        def call(tool, payload, check=True):
            return run_cli(["call", tool, json.dumps(payload, ensure_ascii=False)], data_dir, root_url, check=check)

        call("commit", {
            "base_url": root_url,
            "message": "init",
            "ops": [
                {"action": "mkdir", "path": "trunk"},
                {"action": "put", "path": "trunk/a.py", "content": "x = 1\n"},
                {"action": "put", "path": "trunk/b.py", "content": "y = 1\n"},
                {"action": "put", "path": "trunk/c.py", "content": "z = 1\n"},
            ],
        })
        created = call("review_create", {
            "kind": "ops",
            "base_url": root_url + "/trunk",
            "title": "Cross-device mobile handoff test",
            "message": "Update subset via mobile review_id handoff",
            "ops": [
                {"action": "put", "path": "a.py", "content": "x = 2\n"},
                {"action": "put", "path": "b.py", "content": "y = 2\n"},
                {"action": "put", "path": "c.py", "content": "z = 2\n"},
            ],
            "open": False,
        })[1]
        rid = created["review_id"]
        html_path = created["review_html_path"]
        assert os.path.isfile(html_path), html_path

        with open(html_path, "r", encoding="utf-8") as f:
            html_text = f.read()
        m = re.search(r'<script[^>]*id="svn-agent-review-data"[^>]*>(.*?)</script>', html_text, re.S)
        assert m, "embedded payload script not found"
        payload = json.loads(m.group(1))
        sha = payload["content_sha256"]
        assert sha and sha == payload["review"]["content_sha256"]

        for tool, extra in [
            ("review_get", {"with_diff": True}),
            ("review_dry_run", {}),
            ("review_commit", {"approve_first": True}),
        ]:
            rc, res = call(tool, {"review_id": rid, "expected_content_sha256": "0" * 64, **extra}, check=False)
            ok_flag = isinstance(res, dict) and (res.get("ok") is False or "error" in res)
            assert rc != 0 or ok_flag, (tool, rc, res)

        assert call("cat", {"url": root_url + "/trunk/b.py"})[1]["content"] == "y = 1\n"
        _, dry = run_cli(["review", "dry-run", rid, "--expect-sha256", sha, "--files", "f1,f3"], data_dir, root_url)
        assert dry.get("dry_run_ok") is True, dry
        assert call("cat", {"url": root_url + "/trunk/a.py"})[1]["content"] == "x = 1\n"

        _, committed = run_cli([
            "review", "commit", rid, "--expect-sha256", sha, "--approve-first",
            "--files", "f1,f3", "--message", "Update subset via mobile review_id handoff",
        ], data_dir, root_url)
        assert committed.get("committed") is True, committed
        assert call("cat", {"url": root_url + "/trunk/a.py"})[1]["content"] == "x = 2\n"
        assert call("cat", {"url": root_url + "/trunk/c.py"})[1]["content"] == "z = 2\n"
        assert call("cat", {"url": root_url + "/trunk/b.py"})[1]["content"] == "y = 1\n"
        print("PASS: cross-device review_id + expected_content_sha256 handoff E2E passed")


if __name__ == "__main__":
    main()
