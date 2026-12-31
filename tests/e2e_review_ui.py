import json
import os
import shutil
import subprocess
import tempfile

def __file_uri__(path):
    from pathlib import Path
    return Path(path).resolve().as_uri()


ISOLATED_SVN_CFG = os.path.join(tempfile.gettempdir(), f"svn-agent-test-cfg-{os.getpid()}")
os.makedirs(os.path.join(ISOLATED_SVN_CFG, "auth"), exist_ok=True)
PROJ = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
EXE = os.path.join(PROJ, "target", "release", "svn-agent.exe" if os.name == "nt" else "svn-agent")


def run_cli(data_dir, args, expect_ok=True, repo_root=None):
    cmd = [EXE, "--compact", "--data-dir", data_dir] + list(args)
    if repo_root and "--repo-root" not in cmd:
        cmd[1:1] = ["--repo-root", repo_root]
    p = subprocess.run(cmd, capture_output=True, timeout=60)
    out = p.stdout.decode("utf-8", "replace").strip()
    err = p.stderr.decode("utf-8", "replace").strip()
    if not out and expect_ok:
        raise AssertionError(f"CLI {args} no stdout (rc={p.returncode}): {err}")
    try:
        v = json.loads(out) if out else json.loads(err)
    except Exception:
        v = {"raw": out, "err": err}
    if expect_ok and p.returncode != 0:
        raise AssertionError(f"CLI {args} failed: {v}")
    return p.returncode, v


def test_offline_review_lifecycle():
    work = tempfile.mkdtemp(prefix="svnagent_offline_review_")
    data_dir = os.path.join(work, "data")
    os.makedirs(data_dir, exist_ok=True)
    with open(os.path.join(data_dir, "config.json"), "w", encoding="utf-8") as cf:
        json.dump({"message_placeholder": "ticket #0", "message_hint": "test ticket required"}, cf)
    try:
        print("=== [0] Local isolated SVN repository setup (NO HTTP review server) ===")
        repo_dir = os.path.join(work, "repo")
        subprocess.run(["svnadmin", "create", repo_dir], check=True, capture_output=True, timeout=30)
        root_url = __file_uri__(repo_dir)
        run_cli(data_dir, [
            "call", "commit",
            json.dumps({
                "base_url": root_url,
                "ops": [
                    {"action": "mkdir", "path": "trunk"},
                    {"action": "mkdir", "path": "branches"},
                    {"action": "mkdir", "path": "branches/b1"},
                    {"action": "put", "path": "trunk/a.py", "content": "def foo():\n    return 1\n\n\ndef bar():\n    return 10\n"},
                    {"action": "put", "path": "branches/b1/a.py", "content": "def foo():\n    return 1\n\n\ndef bar():\n    return 10\n"},
                ],
                "message": "init",
                "dry_run": False,
            }),
        ], repo_root=root_url)

        print("=== [1] Verify offline-only CLI & MCP surface ===")
        rc, _ = run_cli(data_dir, ["review", "server", "start"], expect_ok=False)
        assert rc != 0, "review server start must not exist"
        rc, _ = run_cli(data_dir, ["review", "server", "run"], expect_ok=False)
        assert rc != 0, "review server run must not exist"
        rc, st = run_cli(data_dir, ["review", "server", "status"])
        assert st.get("running") is False, st
        assert not os.path.exists(os.path.join(data_dir, "review_server.json"))

        # MCP surface checks: 31 tools (incl. svn_fix_log), no svn_review_server, no workbench param, instructions mention visualize + review_html_path.
        p = subprocess.run([EXE, "mcp", "--data-dir", data_dir, "--repo-root", root_url], input=(
            json.dumps({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}) + "\n" +
            json.dumps({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}) + "\n"
        ).encode("utf-8"), capture_output=True, timeout=20)
        lines = [json.loads(l) for l in p.stdout.decode("utf-8").splitlines() if l.strip().startswith("{")]
        tools_resp = [x for x in lines if x.get("id") == 2][0]
        tools = tools_resp["result"]["tools"]
        names = [t["name"] for t in tools]
        assert len(tools) == 31, f"expected 31 tools, got {len(tools)}: {names}"
        assert "svn_review_server" not in names, "svn_review_server must be removed"
        assert "svn_fix_log" in names, "svn_fix_log missing"
        expected_review_tools = ["svn_review_create", "svn_review_list", "svn_review_get", "svn_review_update", "svn_review_dry_run", "svn_review_open", "svn_review_commit", "svn_review_export", "svn_review_visualize"]
        for n in expected_review_tools:
            assert n in names, f"missing MCP tool {n}"
        for t in tools:
            props = t.get("inputSchema", {}).get("properties", {})
            assert "workbench" not in props, f"{t['name']} still exposes workbench param"
        init_msg = [x for x in lines if x.get("id") == 1][0]
        instructions = init_msg["result"].get("instructions", "")
        assert "review_html_path" in instructions and "approve_first=true" in instructions and "codex_visualize_ref" in instructions, instructions
        print("  MCP surface verified: 31 tools and review_html_path/visualize instructions OK")

        print("=== [2] review_create with open=true/default exports HTML and never starts a server ===")
        f_url = root_url + "/trunk/a.py"
        _, created = run_cli(data_dir, [
            "call", "review_create",
            json.dumps({"kind": "edit", "url": f_url, "old_text": "    return 1\n", "new_text": "    return 42\n", "message": "ticket #0 change foo", "open": False}),
        ], repo_root=root_url)
        rid = created["review_id"]
        assert created["state"] == "pending" and created["files_count"] == 1
        assert str(created["review_url"]).startswith("file:///") and created["review_url"].endswith(".html")
        assert os.path.isfile(created["review_html_path"])
        assert created["server_running"] is False
        assert not os.path.exists(os.path.join(data_dir, "review_server.json"))
        _, cat_res = run_cli(data_dir, ["cat", f_url], repo_root=root_url)
        assert "return 1" in cat_res["content"], "review creation must not modify remote"

        print("=== [3] Unapproved commit rejected; placeholder message rejected; stale edit rejected ===")
        rc, _ = run_cli(data_dir, ["review", "commit", rid, "--repo-root", root_url], expect_ok=False)
        assert rc != 0, "unapproved review must not be committed"
        rc, err_ph = run_cli(data_dir, ["review", "commit", rid, "--approve-first", "--repo-root", root_url], expect_ok=False)
        assert rc != 0 and ("ticket #0" in json.dumps(err_ph, ensure_ascii=False)), err_ph

        _, c2 = run_cli(data_dir, [
            "call", "review_create",
            json.dumps({"kind": "edit", "url": f_url, "old_text": "    return 1\n", "new_text": "    return 100\n", "message": "ticket #1001 concurrent test", "open": False}),
        ], repo_root=root_url)
        rid2 = c2["review_id"]
        run_cli(data_dir, [
            "call", "commit",
            json.dumps({"base_url": root_url, "ops": [{"action": "put", "path": "trunk/a.py", "content": "def foo():\n    return 777\n\n\ndef bar():\n    return 10\n"}], "message": "colleague change"}),
        ], repo_root=root_url)
        rc, stale_err = run_cli(data_dir, ["review", "commit", rid2, "--approve-first", "--message", "ticket #1001 concurrent test", "--repo-root", root_url], expect_ok=False)
        assert rc != 0, f"concurrent remote edit must fail optimistic lock: {stale_err}"
        _, cat_res = run_cli(data_dir, ["cat", f_url], repo_root=root_url)
        assert "return 777" in cat_res["content"], "colleague commit must NOT be overwritten"
        print("  unapproved / placeholder / optimistic-lock gates all OK without any HTTP server")

        print("=== [4] review_update rebuild & commit via review_file HTML ===")
        _, c3 = run_cli(data_dir, [
            "call", "review_create",
            json.dumps({"kind": "edit", "url": f_url, "old_text": "    return 777\n", "new_text": "    return 88\n", "message": "ticket #1001 update foo", "open": False}),
        ], repo_root=root_url)
        _, up = run_cli(data_dir, [
            "call", "review_update",
            json.dumps({"review_id": c3["review_id"], "file_id": "f1", "content": "def foo():\n    return 99\n\n\ndef bar():\n    return 10\n"}),
        ], repo_root=root_url)
        assert up["ok"] and os.path.isfile(up["review_html_path"])
        hp3 = up["review_html_path"]
        _, dr = run_cli(data_dir, ["review", "dry-run", "--file", hp3, "--message", "ticket #1001 update foo"], repo_root=root_url)
        assert dr["dry_run_ok"]
        _, cm = run_cli(data_dir, ["review", "commit", "--file", hp3, "--approve-first", "--message", "ticket #1001 update foo"], repo_root=root_url)
        assert cm["committed"] and cm["revision"]
        _, cat_now = run_cli(data_dir, ["cat", f_url], repo_root=root_url)
        assert "return 99" in cat_now["content"]
        # Re-open via review_open with review_file -> must return file:// URL and never start server.
        # Pass --no-open so tests never launch a desktop browser on the file about to be cleaned up
        # (macOS `open` is async: the temp dir would be removed before Safari reads the file).
        _, op = run_cli(data_dir, ["review", "open", "--file", hp3, "--no-open"], repo_root=root_url)
        assert str(op.get("file_url", "")).startswith("file:///") or op.get("self_contained_html"), op
        assert op.get("browser_opened") is False, op
        assert not os.path.exists(os.path.join(data_dir, "review_server.json"))
        print("  review_update + HTML dry-run + HTML commit + review_open OK (zero background server)")

        # Also verify open=true is respected when NOT suppressed (mocked via SVNAGENT_NO_OPEN must still return false)
        env_no_open = dict(os.environ, SVNAGENT_NO_OPEN="1")
        p_no = subprocess.run(
            [EXE, "--compact", "--data-dir", data_dir, "call", "review_open", json.dumps({"review_file": hp3, "open": True})],
            capture_output=True, timeout=30, env=env_no_open,
        )
        v_no = json.loads(p_no.stdout.decode("utf-8"))
        assert v_no.get("browser_opened") is False and v_no.get("file_url", "").startswith("file://"), v_no
        print("  SVNAGENT_NO_OPEN=1 suppresses browser launch OK")

        print("=== [5] review open with no args lists pending reviews on stdout (no HTTP list page) ===")
        _, lst = run_cli(data_dir, ["review", "open", "--no-open"] if False else ["review", "list", "--limit", "10"], repo_root=root_url)
        assert lst["ok"]
        _, ro_all = run_cli(data_dir, ["review", "open"], repo_root=root_url)
        assert ro_all.get("mode") == "html_bundle" and ro_all.get("server_running") is False
        print("  review open (no args) returns stdout list OK")

        print("ALL OFFLINE REVIEW LIFECYCLE TESTS PASSED!")
    finally:
        subprocess.run([EXE, "--data-dir", data_dir, "review", "server", "stop"], capture_output=True, timeout=10)
        shutil.rmtree(work, ignore_errors=True)


def test_sparse_and_local_wc_reviews():
    work = tempfile.mkdtemp(prefix="svn_review_sparse_offline_")
    data_dir = os.path.join(work, "data")
    os.makedirs(data_dir, exist_ok=True)
    try:
        rd = os.path.join(work, "repo")
        subprocess.run(["svnadmin", "create", rd], check=True, capture_output=True)
        ru = __file_uri__(rd)
        run_cli(data_dir, ["call", "commit", json.dumps({
            "base_url": ru, "message": "init",
            "ops": [
                {"action": "mkdir", "path": "trunk"},
                {"action": "mkdir", "path": "branches"},
                {"action": "mkdir", "path": "branches/b1"},
                {"action": "put", "path": "trunk/m.py", "content": "def f():\n    return 1\n"},
                {"action": "put", "path": "branches/b1/m.py", "content": "def f():\n    return 1\n"},
                {"action": "put", "path": "branches/b1/local.py", "content": "v = 1\n"},
            ],
        })], repo_root=ru)

        print("=== sparse_wc merge review -> export HTML -> resolve -> commit ===")
        run_cli(data_dir, ["call", "commit", json.dumps({
            "base_url": ru, "message": "trunk m update",
            "ops": [{"action": "put", "path": "trunk/m.py", "content": "def f():\n    return 42\n"}],
        })], repo_root=ru)
        rev = run_cli(data_dir, ["log", ru + "/trunk/m.py", "-l", "1"], repo_root=ru)[1][0]["rev"]
        _, sm = run_cli(data_dir, ["call", "review_create", json.dumps({
            "kind": "merge", "mode": "sparse_wc", "src_url": ru + "/trunk", "dst_url": ru + "/branches/b1",
            "revs": [rev], "message": f"ticket #1001 sparse merge r{rev}", "open": False,
        })], repo_root=ru)
        rid = sm["review_id"]
        # Placeholder message should reject at commit time; supply real message override via HTML path.
        hp = sm["review_html_path"]
        assert os.path.isfile(hp)
        _, cm = run_cli(data_dir, ["review", "commit", "--file", hp, "--approve-first", "--message", f"ticket #1001 sparse merge r{rev}"], repo_root=ru)
        assert cm.get("committed") or cm.get("committed") is not False, cm
        mcontent = run_cli(data_dir, ["cat", ru + "/branches/b1/m.py"], repo_root=ru)[1]["content"]
        assert "return 42" in mcontent
        lcontent = run_cli(data_dir, ["cat", ru + "/branches/b1/local.py"], repo_root=ru)[1]["content"]
        assert "v = 1" in lcontent
        print("  sparse_wc HTML review committed OK, non-sparse branch file untouched!")

        print("=== wc_local review + review_update edit -> HTML commit writes back to local file ===")
        wc_path = os.path.join(work, "wc_local_dir")
        subprocess.run(["svn", "--config-dir", ISOLATED_SVN_CFG, "co", "-q", ru + "/branches/b1", wc_path], check=True, timeout=30)
        lp = os.path.join(wc_path, "m.py")
        with open(lp, "w", encoding="utf-8") as f:
            f.write("def f():\n    return 99  # local edit\n")
        _, wl = run_cli(data_dir, ["call", "review_create", json.dumps({
            "kind": "wc_local", "wc_path": wc_path, "title": "local wc review", "message": "ticket #1001 local wc edit", "open": False,
        })], repo_root=ru)
        assert wl["files_count"] == 1, wl
        new_local = "def f():\n    return 123  # refined via review_update\n"
        _, up = run_cli(data_dir, ["call", "review_update", json.dumps({
            "review_id": wl["review_id"], "file_id": "f1", "content": new_local,
        })], repo_root=ru)
        assert up["ok"]
        hp_w = up["review_html_path"]
        _, cmw = run_cli(data_dir, ["review", "commit", "--file", hp_w, "--approve-first", "--message", "ticket #1001 local wc edit"], repo_root=ru)
        assert cmw.get("committed"), cmw
        remote_now = run_cli(data_dir, ["cat", ru + "/branches/b1/m.py"], repo_root=ru)[1]["content"]
        assert "return 123" in remote_now, remote_now
        with open(lp, "r", encoding="utf-8") as f:
            assert "return 123" in f.read()
        print("  wc_local review committed & written back to local file OK (zero HTTP server)!")
        assert not os.path.exists(os.path.join(data_dir, "review_server.json"))
    finally:
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    test_offline_review_lifecycle()
    test_sparse_and_local_wc_reviews()
