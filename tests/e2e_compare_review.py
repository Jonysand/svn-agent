"""End-to-end tests for cross-branch compare, fixed remote diff/grep, and read-only branch_compare review gates.

Uses only local isolated `svnadmin create` repositories (file:// URLs). Zero network writes to external servers.
"""
import json
import os
import shutil
import subprocess
import tempfile

def __file_uri__(path):
    from pathlib import Path
    return Path(path).resolve().as_uri()


PROJ = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
EXE = os.path.join(PROJ, "target", "release", "svn-agent.exe" if os.name == "nt" else "svn-agent")


def run_tool(engine_args, tool, payload):
    cmd = [EXE, "--compact", "call", tool, json.dumps(payload, ensure_ascii=False)] + engine_args
    p = subprocess.run(cmd, capture_output=True, timeout=60)
    out = p.stdout.decode("utf-8", "replace").strip()
    err = p.stderr.decode("utf-8", "replace").strip()
    if not out:
        raise AssertionError(f"tool {tool} produced no stdout (rc={p.returncode}): {err}")
    v = json.loads(out)
    if p.returncode != 0 or (isinstance(v, dict) and v.get("ok") is False and "error" in v):
        raise RuntimeError(f"tool {tool} failed: {v}")
    return v


def run_expect_error(engine_args, tool, payload):
    cmd = [EXE, "--compact", "call", tool, json.dumps(payload, ensure_ascii=False)] + engine_args
    p = subprocess.run(cmd, capture_output=True, timeout=60)
    raw = (p.stdout.decode("utf-8", "replace") + "\n" + p.stderr.decode("utf-8", "replace")).strip()
    assert p.returncode != 0, f"expected tool {tool} to fail, but succeeded: {raw}"
    return raw


def test_compare_diff_and_readonly_review():
    print("=== e2e_compare_review: local isolated repo cross-branch compare & review gates ===")
    work = tempfile.mkdtemp(prefix="svn_compare_e2e_")
    try:
        repo_path = os.path.join(work, "repo")
        subprocess.run(["svnadmin", "create", repo_path], check=True, timeout=30)
        root_url = __file_uri__(repo_path)
        engine_args = ["--repo-root", root_url, "--data-dir", os.path.join(work, "data")]

        ops = [
            {"action": "mkdir", "path": "branches"},
            {"action": "mkdir", "path": "branches/b_online"},
            {"action": "mkdir", "path": "branches/b_retro"},
            {"action": "mkdir", "path": "branches/b_online/pkg"},
            {"action": "mkdir", "path": "branches/b_retro/pkg"},
            {"action": "put", "path": "branches/b_online/pkg/mod.py", "content": "def run():\n    return 1\n"},
            {"action": "put", "path": "branches/b_retro/pkg/mod.py", "content": "def run():\n    return 1\n"},
            {"action": "put", "path": "branches/b_online/pkg/same_but_rev.py", "content": "VALUE = 42\n"},
            {"action": "put", "path": "branches/b_retro/pkg/same_but_rev.py", "content": "VALUE = 42\n"},
            {"action": "put", "path": "branches/b_online/pkg/extra.py", "content": "ONLY_ONLINE = True\n"},
        ]
        r = run_tool(engine_args, "commit", {"base_url": root_url, "ops": ops, "message": "init two branches", "dry_run": False})
        assert r["committed"] and r["revision"] == 1
        run_tool(engine_args, "commit", {
            "base_url": f"{root_url}/branches/b_retro/pkg",
            "ops": [{"action": "put", "path": "only_retro_init.py", "content": "# init\n"}],
            "message": "branch-only init marker",
            "dry_run": False,
        })

        for branch in ("b_retro", "b_online"):
            run_tool(engine_args, "edit", {
                "url": f"{root_url}/branches/{branch}/pkg/same_but_rev.py",
                "old_text": "VALUE = 42",
                "new_text": "VALUE = 43",
                "dry_run": False,
                "message": f"same cherry-pick on {branch}",
            })

        run_tool(engine_args, "edit", {
            "url": f"{root_url}/branches/b_retro/pkg/mod.py",
            "old_text": "return 1",
            "new_text": "return 2",
            "dry_run": False,
            "message": "real change on b_retro",
        })
        run_tool(engine_args, "commit", {
            "base_url": f"{root_url}/branches/b_retro/pkg",
            "ops": [{"action": "put", "path": "new_handler.py", "content": "NEW_HANDLER = 'retro'\n"}],
            "message": "add file only on b_retro",
            "dry_run": False,
        })

        u1 = f"{root_url}/branches/b_online/pkg"
        u2 = f"{root_url}/branches/b_retro/pkg"

        d = run_tool(engine_args, "diff", {"url1": u1, "url2": u2, "depth": 3})
        assert "Index: " in d["diff"], d
        assert "mod.py" in d["diff"] and "new_handler.py" in d["diff"], d["diff"]
        assert "return 2" in d["diff"], d["diff"]
        print("  directory diff across branches OK (no E160017, accurate Index sections)")

        c = run_tool(engine_args, "compare", {"url1": u1, "url2": u2, "depth": "infinity"})
        assert c["mode_used"] == "summarize_then_parallel_fulltext", c["mode_used"]
        paths_changed = [f["path"] for f in c["files"] if f.get("has_text_changes") or f["change"] != "modified"]
        expected_changed = ["extra.py", "mod.py", "new_handler.py", "only_retro_init.py"]
        assert sorted(paths_changed) == sorted(expected_changed), f"unexpected changed paths: {paths_changed}, full={c}"
        assert "same_but_rev.py" not in paths_changed, "identical content with different changed_rev must not appear as text diff"
        print(f"  compare auto OK: mode={c['mode_used']}, real changed files={sorted(paths_changed)}, elapsed={c['timing_ms']}ms")

        cs = run_tool(engine_args, "compare", {"url1": u1, "url2": u2, "mode": "server"})
        server_paths = sorted(f["path"] for f in cs["files"])
        assert server_paths == sorted(expected_changed), f"server compare mismatch: {server_paths}"
        print("  compare server mode matches auto mode exactly")

        fp = run_tool(engine_args, "find_paths", {"url": root_url, "pattern": "^pkg$", "max_depth": 3})
        found_urls = [m["url"] for m in fp["matches"] if m["kind"] == "dir"]
        assert u1 in found_urls and u2 in found_urls, f"find_paths missed pkg dirs: {fp}"

        g = run_tool(engine_args, "grep", {
            "url": u1, "pattern": "ONLY_ONLINE", "ext": ".py", "path_pattern": "extra.py", "max_depth_dirs": 0
        })
        assert g["hit_count"] == 1 and g["files_scanned"] >= 1 and g["errors_count"] == 0, g
        print("  grep with path_pattern OK (0 errors, narrowed candidates)")

        rv = run_tool(engine_args, "review_create", {
            "kind": "branch_compare", "url1": u1, "url2": u2, "open": False
        })
        rid = rv["review_id"]
        assert rv["files_count"] == len(expected_changed), f"expected {len(expected_changed)} changed files in review, got {rv}"
        full = run_tool(engine_args, "review_get", {"review_id": rid})
        assert full.get("readonly") is True or full.get("kind") == "branch_compare"
        assert len(full["files"]) == len(expected_changed)
        assert any(f.get("hunks") for f in full["files"]), "review files must contain parsed diff hunks for UI"

        err1 = run_expect_error(engine_args, "review_update", {"review_id": rid, "action": "approve"})
        assert "只读" in err1, err1

        before_u2 = run_tool(engine_args, "cat", {"url": f"{u2}/mod.py"})["content"]
        err2 = run_expect_error(engine_args, "review_commit", {"review_id": rid, "approve_first": True})
        assert "只读" in err2, err2
        after_u2 = run_tool(engine_args, "cat", {"url": f"{u2}/mod.py"})["content"]
        assert before_u2 == after_u2, "remote content changed during readonly review test!"

        run_tool(engine_args, "review_update", {
            "review_id": rid, "review_note": "keep online version for mod.py",
            "comments": [{"file_id": full["files"][0]["id"], "line": 2, "side": "new", "text": "check this line"}],
        })
        full2 = run_tool(engine_args, "review_get", {"review_id": rid})
        assert full2["review_note"] == "keep online version for mod.py"
        assert any(f.get("comments") for f in full2["files"]), "comments on readonly review must be saved"
        print("  read-only branch_compare review gates verified (approve/commit rejected; comments/notes work; remote unchanged)")
        print("ALL E2E COMPARE & REVIEW TESTS PASSED!")
    finally:
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    test_compare_diff_and_readonly_review()
