import http.client
import json
import os
import shutil
import subprocess
import time
import tempfile

PROJ = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
EXE = os.path.join(PROJ, "target", "release", "svn-agent.exe")


def run_cli(data_dir, args, expect_ok=True):
    cmd = [EXE, "--compact", "--data-dir", data_dir] + list(args)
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


def http_req(port, method, path, token=None, body=None, host_override=None, origin=None):
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=15)
    headers = {}
    if token:
        headers["X-Review-Token"] = token
    if host_override:
        headers["Host"] = host_override
    if origin:
        headers["Origin"] = origin
    data = None
    if body is not None:
        data = json.dumps(body).encode("utf-8")
        headers["Content-Type"] = "application/json"
    conn.request(method, path, body=data, headers=headers)
    resp = conn.getresponse()
    raw = resp.read()
    conn.close()
    ct = resp.getheader("Content-Type", "")
    if "json" in ct:
        return resp.status, json.loads(raw.decode("utf-8"))
    return resp.status, raw.decode("utf-8", "replace")


def read_review_port(data_dir):
    info_path = os.path.join(data_dir, "review_server.json")
    for _ in range(50):
        if os.path.exists(info_path):
            with open(info_path, "r", encoding="utf-8") as f:
                info = json.load(f)
            try:
                st, b = http_req(info["port"], "GET", "/api/health", token=info["token"])
                if st == 200 and b.get("ok"):
                    return info["port"], info["token"]
            except Exception:
                pass
        time.sleep(0.1)
    raise AssertionError("review server did not start")


def http_commit_via_browser(data_dir, review_id, extra=None):
    port, token = read_review_port(data_dir)
    body = {"id": review_id, "approve": True, "by": "test-human"}
    if extra:
        body.update(extra)
    st, r = http_req(port, "POST", "/api/review/commit", token=token, body=body)
    assert st == 200, f"HTTP commit status {st}: {r}"
    return r


def test_review_lifecycle():
    work = tempfile.mkdtemp(prefix="svnagent_review_test_")
    data_dir = os.path.join(work, "data")
    os.makedirs(data_dir, exist_ok=True)
    with open(os.path.join(data_dir, "config.json"), "w", encoding="utf-8") as cf:
        json.dump({"message_placeholder": "ticket #0", "message_hint": "test ticket required"}, cf)
    try:
        print("=== [0] Local isolated SVN repository setup ===")
        repo_dir = os.path.join(work, "repo")
        subprocess.run(["svnadmin", "create", repo_dir], check=True, capture_output=True, timeout=30)
        root_url = "file:///" + repo_dir.replace("\\", "/")
        rc, r = run_cli(data_dir, [
            "--repo-root", root_url, "call", "commit",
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
            }, ensure_ascii=False),
        ])
        assert r["committed"] and r["revision"] == 1

        print("=== [1] svn_edit with review=true produces review artifact without committing ===")
        f_url = root_url + "/trunk/a.py"
        _, created = run_cli(data_dir, [
            "--repo-root", root_url, "call", "edit",
            json.dumps({"url": f_url, "old_text": "    return 1\n", "new_text": "    return 42\n", "message": "ticket #0 change foo", "review": True, "open": False}),
        ])
        assert created["state"] == "pending" and created["files_count"] == 1
        rid = created["review_id"]
        assert str(created.get("review_url", "")).startswith("file:///") and created["review_url"].endswith(".html"), created
        assert os.path.isfile(created["review_html_path"]), created
        assert not os.path.exists(os.path.join(data_dir, "review_server.json")), "open=False must not spawn HTTP review server"
        print(f"  created review {rid}: {created['review_url']}")

        _, cat_res = run_cli(data_dir, ["--repo-root", root_url, "cat", f_url])
        assert "return 1" in cat_res["content"], "review creation must NOT modify remote file!"

        rc, srv = run_cli(data_dir, ["review", "server", "start"])
        port, token = read_review_port(data_dir)
        print(f"  review HTTP server listening on port {port}")

        print("=== [2] HTTP security checks (token, Host header, Origin) ===")
        st, _ = http_req(port, "GET", "/api/reviews")
        assert st == 401, f"expected 401 without token, got {st}"
        st, _ = http_req(port, "GET", "/api/reviews", token="wrong-token")
        assert st == 401
        st, _ = http_req(port, "GET", "/api/reviews", token=token, host_override="evil.example.com")
        assert st == 403, f"expected 403 for bad Host, got {st}"
        st, _ = http_req(port, "POST", "/api/review/patch", token=token, body={"id": rid, "message": "x"}, origin="http://evil.example.com")
        assert st == 403, f"expected 403 for cross-origin POST, got {st}"
        st, html = http_req(port, "GET", f"/r/{rid}?k={token}", token=token)
        assert st == 200 and "SVN" in html
        assert 'id="svn-agent-review-data"' in html, "default /r/<id> must embed the simplified review bundle data"
        st, wb_html = http_req(port, "GET", f"/r/{rid}?k={token}&workbench=1", token=token)
        assert st == 200 and 'id="svn-agent-review-data"' not in wb_html, "workbench=1 must serve the interactive workbench UI"
        print("  security checks OK")

        print("=== [3] Agent cannot commit unapproved review; placeholder message rejected ===")
        rc, agent_commit = run_cli(data_dir, [
            "--repo-root", root_url, "review", "commit", rid,
        ], expect_ok=False)
        assert rc != 0, "unapproved review must not be committed by agent"
        print(f"  agent unapproved commit correctly rejected")

        res = http_commit_via_browser(data_dir, rid)
        assert not res["ok"] and "ticket #0" in res["error"], f"placeholder message should be blocked: {res}"
        print(f"  placeholder ticket #0 blocked: {res['error'][:70]}")

        print("=== [4] Browser approval, then content tamper invalidates approval ===")
        st, r = http_req(port, "POST", "/api/review/patch", token=token, body={"id": rid, "message": "ticket #1001 update foo to 42", "action": "approve", "by": "tester"})
        assert st == 200 and r["ok"] and r["review"]["state"] == "approved"
        run_cli(data_dir, [
            "--repo-root", root_url, "review", "dry-run", rid, "--message", "ticket #1001 changed after approval",
        ])
        rc, commit_tamper = run_cli(data_dir, ["--repo-root", root_url, "review", "commit", rid], expect_ok=False)
        assert rc != 0 and "批准" in commit_tamper.get("error", ""), f"tamper after approval should fail fingerprint check: {commit_tamper}"
        print("  post-approval modification detected & blocked by content fingerprint!")

        res = http_commit_via_browser(data_dir, rid, {"message": "ticket #1001 update foo to 42", "approve": True})
        assert res["ok"] and res["result"]["committed"], f"commit failed: {res}"
        rev_committed = res["result"]["revision"]
        _, cat_res = run_cli(data_dir, ["--repo-root", root_url, "cat", f_url])
        assert "return 42" in cat_res["content"]
        print(f"  browser approve+commit succeeded -> r{rev_committed}, remote a.py has return 42!")

        print("=== [5] Optimistic lock: concurrent remote edit between review and commit is protected ===")
        _, c2 = run_cli(data_dir, [
            "--repo-root", root_url, "call", "review_create",
            json.dumps({"kind": "edit", "url": f_url, "old_text": "    return 42\n", "new_text": "    return 100\n", "message": "ticket #1001 concurrent test", "open": False}),
        ])
        rid2 = c2["review_id"]
        run_cli(data_dir, [
            "--repo-root", root_url, "call", "commit",
            json.dumps({"base_url": root_url, "ops": [{"action": "put", "path": "trunk/a.py", "content": "def foo():\n    return 777\n\n\ndef bar():\n    return 10\n", "base_rev": -1}], "message": "colleague change"}),
        ])
        res = http_commit_via_browser(data_dir, rid2, {"message": "ticket #1001 concurrent test"})
        assert not res["ok"], f"concurrent modification must fail optimistic lock: {res}"
        _, cat_res = run_cli(data_dir, ["--repo-root", root_url, "cat", f_url])
        assert "return 777" in cat_res["content"], "colleague's commit must NOT be overwritten!"
        assert res["review"]["state"] == "approved"
        print(f"  optimistic lock protected colleague's commit! Error: {res['error'][:110]}")

        print("=== [6] Merge review (with conflict) -> resolve conflict -> dry-run -> commit ===")
        run_cli(data_dir, [
            "--repo-root", root_url, "call", "commit",
            json.dumps({"base_url": root_url, "ops": [{"action": "put", "path": "trunk/a.py", "content": "def foo():\n    return 777\n\n\ndef bar():\n    return 42\n"}], "message": "trunk bar=42"}),
        ])
        run_cli(data_dir, [
            "--repo-root", root_url, "call", "commit",
            json.dumps({"base_url": root_url, "ops": [{"action": "put", "path": "branches/b1/a.py", "content": "def foo():\n    return 777\n\n\ndef bar():\n    return 99\n"}], "message": "branch bar=99"}),
        ])
        _, log_t = run_cli(data_dir, ["--repo-root", root_url, "log", root_url + "/trunk/a.py", "-l", "1"])
        trunk_rev = log_t[0]["rev"]
        _, mr = run_cli(data_dir, [
            "--repo-root", root_url, "call", "merge",
            json.dumps({"src_url": root_url + "/trunk", "dst_url": root_url + "/branches/b1", "revs": [trunk_rev], "message": f"ticket #1001 merge r{trunk_rev}", "review": True, "open": False}),
        ])
        rid_m = mr["review_id"]
        assert mr["has_conflicts"], f"expected merge conflict in review: {mr}"
        print(f"  merge review {rid_m} created with has_conflicts=True")

        res = http_commit_via_browser(data_dir, rid_m, {"message": f"ticket #1001 merge r{trunk_rev}"})
        assert not res["ok"] and "冲突" in res["error"], f"conflict must block commit: {res}"

        resolved_text = "def foo():\n    return 777\n\n\ndef bar():\n    return 55\n"
        _, up = run_cli(data_dir, [
            "--repo-root", root_url, "call", "review_update",
            json.dumps({"review_id": rid_m, "resolved_overrides": {"a.py": resolved_text}}),
        ])
        assert up["ok"]
        _, dr = run_cli(data_dir, ["--repo-root", root_url, "review", "dry-run", rid_m, "--message", f"ticket #1001 merge r{trunk_rev}"])
        assert dr["dry_run_ok"], f"server dry-run preflight failed: {dr}"
        res = http_commit_via_browser(data_dir, rid_m, {"message": f"ticket #1001 merge r{trunk_rev}"})
        assert res["ok"] and res["result"]["committed"], f"merge review commit failed: {res}"
        _, cat_b1 = run_cli(data_dir, ["--repo-root", root_url, "cat", root_url + "/branches/b1/a.py"])
        assert "return 55" in cat_b1["content"] and "return 777" in cat_b1["content"]
        _, props_b1 = run_cli(data_dir, ["--repo-root", root_url, "proplist", root_url + "/branches/b1"])
        assert "/trunk:" in props_b1.get("svn:mergeinfo", "")
        print(f"  conflict resolved in review -> committed cleanly, mergeinfo: {props_b1['svn:mergeinfo']!r}")

        print("=== [7] Multi-op review: selective file inclusion (uncheck one file) ===")
        _, c_ops = run_cli(data_dir, [
            "--repo-root", root_url, "call", "review_create",
            json.dumps({
                "kind": "ops", "base_url": root_url, "message": "ticket #1001 selective commit", "open": False,
                "ops": [
                    {"action": "put", "path": "trunk/new_a.py", "content": "NEW = 1\n"},
                    {"action": "put", "path": "trunk/new_b.py", "content": "NEW = 2\n"},
                    {"action": "propset", "path": "trunk", "name": "review:flag", "value": "yes", "is_dir": True},
                ],
            }),
        ])
        rid_ops = c_ops["review_id"]
        st, full = http_req(port, "GET", f"/api/review?id={rid_ops}&text=1", token=token)
        assert st == 200
        files = full["review"]["files_view"]
        keep_ids = [f["id"] for f in files if "new_a.py" not in f["path"]]
        res = http_commit_via_browser(data_dir, rid_ops, {"message": "ticket #1001 selective commit", "included_files": keep_ids})
        assert res["ok"] and res["result"]["committed"], f"selective commit failed: {res}"
        # cat of non-existent remote file via cat errors or returns error; verify via info exists=False:
        _, a_info = run_cli(data_dir, ["--repo-root", root_url, "info", root_url + "/trunk/new_a.py"])
        assert a_info.get("stat", {}).get("exists") is False, f"new_a.py exists remotely despite being unchecked: {a_info}"
        _, b_cont = run_cli(data_dir, ["--repo-root", root_url, "cat", root_url + "/trunk/new_b.py"])
        assert "NEW = 2" in b_cont["content"]
        _, props_t = run_cli(data_dir, ["--repo-root", root_url, "proplist", root_url + "/trunk"])
        assert props_t.get("review:flag") == "yes"
        print("  selective inclusion worked!")

        print("=== [8] MCP tools/list includes 8 svn_review_* tools ===")
        p = subprocess.run([EXE, "mcp", "--data-dir", data_dir, "--repo-root", root_url], input=(
            json.dumps({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}) + "\n" +
            json.dumps({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}) + "\n"
        ).encode("utf-8"), capture_output=True, timeout=20)
        lines = [json.loads(l) for l in p.stdout.decode("utf-8").splitlines() if l.strip().startswith("{")]
        tools_resp = [x for x in lines if x.get("id") == 2][0]
        names = [t["name"] for t in tools_resp["result"]["tools"]]
        expected = ["svn_review_create", "svn_review_list", "svn_review_get", "svn_review_update", "svn_review_dry_run", "svn_review_open", "svn_review_commit", "svn_review_server"]
        for n in expected:
            assert n in names, f"missing MCP tool {n}"
        print(f"  MCP tools/list OK: {len(names)} tools total (all 8 svn_review_* tools present)")
        init_msg = [x for x in lines if x.get("id") == 1][0]
        instructions = init_msg["result"].get("instructions", "")
        assert "review_html_path" in instructions and "approve_first=true" in instructions, instructions
        rc_tool = [t for t in tools_resp["result"]["tools"] if t["name"] == "svn_review_create"][0]
        assert "review_html_path" in rc_tool["description"] and "do NOT give them an http://" in rc_tool["description"]
        print("  MCP initialize.instructions and tool descriptions carry simplified review_html_path contract OK")

        print("ALL REVIEW LIFECYCLE TESTS PASSED!")
    finally:
        subprocess.run([EXE, "--data-dir", data_dir, "review", "server", "stop"], capture_output=True, timeout=10)
        time.sleep(0.3)
        shutil.rmtree(work, ignore_errors=True)



def test_sparse_and_local_wc_reviews():
    work = tempfile.mkdtemp(prefix="svn_review_extra_")
    data_dir = os.path.join(work, "data")
    os.makedirs(data_dir, exist_ok=True)
    try:
        rd = os.path.join(work, "repo")
        subprocess.run(["svnadmin", "create", rd], check=True, capture_output=True)
        ru = "file:///" + rd.replace("\\", "/")
        run_cli(data_dir, ["--repo-root", ru, "call", "commit", json.dumps({
            "base_url": ru, "message": "init",
            "ops": [
                {"action": "mkdir", "path": "trunk"},
                {"action": "mkdir", "path": "branches"},
                {"action": "mkdir", "path": "branches/b1"},
                {"action": "put", "path": "trunk/m.py", "content": "def f():\n    return 1\n"},
                {"action": "put", "path": "branches/b1/m.py", "content": "def f():\n    return 1\n"},
                {"action": "put", "path": "branches/b1/local.py", "content": "v = 1\n"},
            ],
        })])
        print("=== sparse_wc merge review creation + commit ===")
        run_cli(data_dir, ["--repo-root", ru, "call", "commit", json.dumps({
            "base_url": ru, "message": "trunk m update",
            "ops": [{"action": "put", "path": "trunk/m.py", "content": "def f():\n    return 42\n"}],
        })])
        rev = run_cli(data_dir, ["--repo-root", ru, "log", ru + "/trunk/m.py", "-l", "1"])[1][0]["rev"]
        sm = run_cli(data_dir, ["--repo-root", ru, "call", "review_create", json.dumps({
            "kind": "merge", "mode": "sparse_wc", "src_url": ru + "/trunk", "dst_url": ru + "/branches/b1",
            "revs": [rev], "message": f"ticket #1001 sparse merge r{rev}", "open": False,
        })])[1]
        rid = sm["review_id"]
        run_cli(data_dir, ["review", "server", "start"])
        res = http_commit_via_browser(data_dir, rid, {"message": f"ticket #1001 sparse merge r{rev}"})
        assert res["ok"] and res["result"]["committed"], f"sparse review commit failed: {res}"
        mcontent = run_cli(data_dir, ["--repo-root", ru, "cat", ru + "/branches/b1/m.py"])[1]["content"]
        assert "return 42" in mcontent
        lcontent = run_cli(data_dir, ["--repo-root", ru, "cat", ru + "/branches/b1/local.py"])[1]["content"]
        assert "v = 1" in lcontent
        print("  sparse_wc review committed OK, non-sparse branch file untouched!")

        print("=== wc_local review + in-review edit -> write back & commit ===")
        wc_path = os.path.join(work, "wc_local_dir")
        subprocess.run(["svn", "co", "-q", ru + "/branches/b1", wc_path], check=True, timeout=30)
        lp = os.path.join(wc_path, "m.py")
        with open(lp, "w", encoding="utf-8") as f:
            f.write("def f():\n    return 99  # local edit\n")
        wl = run_cli(data_dir, ["--repo-root", ru, "call", "review_create", json.dumps({
            "kind": "wc_local", "wc_path": wc_path, "title": "local wc review", "message": "ticket #1001 local wc edit", "open": False,
        })])[1]
        rid_w = wl["review_id"]
        assert wl["files_count"] == 1, wl
        port, token = read_review_port(data_dir)
        new_local = "def f():\n    return 123  # refined in review UI\n"
        st, up = http_req(port, "POST", "/api/review/patch", token=token, body={"id": rid_w, "file_edits": [{"id": "f1", "content": new_local}]})
        assert st == 200 and up["ok"]
        res = http_commit_via_browser(data_dir, rid_w, {"message": "ticket #1001 local wc edit"})
        assert res["ok"] and res["result"]["committed"], f"wc_local commit failed: {res}"
        remote_now = run_cli(data_dir, ["--repo-root", ru, "cat", ru + "/branches/b1/m.py"])[1]["content"]
        assert "return 123" in remote_now, remote_now
        with open(lp, "r", encoding="utf-8") as f:
            assert "return 123" in f.read()
        print("  wc_local review committed & written back to local file OK!")

        print("=== stale standalone review server graceful retirement keeps port & token ===")
        old_info_path = os.path.join(data_dir, "review_server.json")
        with open(old_info_path, "r", encoding="utf-8") as f:
            old_info = json.load(f)
        old_info["build_id"] = "stale_old_build_0000"
        with open(old_info_path, "w", encoding="utf-8") as f:
            json.dump(old_info, f)
        rc, started = run_cli(data_dir, ["review", "server", "start"])
        assert started["running"] and started["port"] == old_info["port"], (old_info, started)
        with open(old_info_path, "r", encoding="utf-8") as f:
            new_info = json.load(f)
        assert new_info["token"] == old_info["token"], f"token must survive upgrade: {old_info['token']} vs {new_info['token']}"
        assert new_info["build_id"] != "stale_old_build_0000"
        st, health = http_req(new_info["port"], "GET", "/api/health", token=new_info["token"])
        assert st == 200 and health["ok"] and health["build_id"] == new_info["build_id"]
        st, served_html = http_req(new_info["port"], "GET", f"/r/{rid_w}?k={old_info['token']}", token=old_info["token"])
        assert st == 200 and 'id="svn-agent-review-data"' in served_html
        print("  stale server gracefully replaced on same port with persistent token; old link renders simplified bundle OK!")
    finally:
        subprocess.run([EXE, "--data-dir", data_dir, "review", "server", "stop"], capture_output=True, timeout=10)
        time.sleep(0.3)
        shutil.rmtree(work, ignore_errors=True)

if __name__ == "__main__":
    test_review_lifecycle()
    test_sparse_and_local_wc_reviews()
