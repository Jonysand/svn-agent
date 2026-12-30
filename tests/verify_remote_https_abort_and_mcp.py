import json
import os
import shutil
import subprocess
import tempfile
import time

def __file_uri__(path):
    from pathlib import Path
    return Path(path).resolve().as_uri()


PROJ = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
EXE = os.path.join(PROJ, "target", "release", "svn-agent.exe" if os.name == "nt" else "svn-agent")
REMOTE_URL = os.environ.get("SVNAGENT_TEST_REMOTE_URL", "")


def cli(*args):
    p = subprocess.run([EXE] + list(args), capture_output=True, timeout=60)
    return p.returncode, p.stdout.decode("utf-8", "replace"), p.stderr.decode("utf-8", "replace")


def global_head():
    c = json.loads(cli("--compact", "cat", REMOTE_URL)[1])
    return c["rev"]


def test_remote_full_write_txn_then_abort():
    if not REMOTE_URL:
        print("SKIP remote HTTPS transaction test: set SVNAGENT_TEST_REMOTE_URL to a directory in a writable SVN repo")
        return
    print("=== A. Remote full write transaction (PUT + MKCOL + PROPPATCH) -> forced abort_edit ===")
    fake_dir = f"_svn_agent_probe_never_created_{int(time.time())}"
    ops = [
        {"action": "mkdir", "path": fake_dir},
        {"action": "put", "path": f"{fake_dir}/probe.py", "content": "# probe file inside transaction only\nx = 1\n"},
        {"action": "propset", "path": fake_dir, "name": "probe:prop", "value": "1", "is_dir": True},
    ]
    payload = json.dumps({"base_url": REMOTE_URL, "ops": ops, "message": "probe - ABORTED", "dry_run": True})
    h_before = global_head()
    rc, out, err = cli("--compact", "call", "commit", payload)
    h_after = global_head()
    assert rc == 0, f"remote full transaction dry-run failed: {err}"
    res = json.loads(out)
    assert res["dry_run"] and res["aborted"] and not res["committed"], res
    # Verify fake dir not present on remote
    rc_info, out_info, _ = cli("--compact", "info", REMOTE_URL + "/" + fake_dir)
    info = json.loads(out_info)
    assert not info.get("stat", {}).get("exists"), f"probe directory must not exist after abort: {info}"
    assert h_before == h_after, f"repository HEAD changed unexpectedly ({h_before} -> {h_after})"
    print(f"  PASS: full transaction accepted by server and aborted cleanly. HEAD unchanged ({h_before}), probe dir absent.")


def test_remote_merge_dry_run():
    src = os.environ.get("SVNAGENT_TEST_MERGE_SRC", "")
    dst = os.environ.get("SVNAGENT_TEST_MERGE_DST", "")
    rev_s = os.environ.get("SVNAGENT_TEST_MERGE_REV", "")
    if not (src and dst and rev_s):
        print("SKIP remote merge preview: set SVNAGENT_TEST_MERGE_SRC / SVNAGENT_TEST_MERGE_DST / SVNAGENT_TEST_MERGE_REV")
        return
    print("=== B. Zero-WC merge dry-run on remote branches ===")
    rev = int(rev_s)
    t0 = time.perf_counter()
    payload = json.dumps({"src_url": src, "dst_url": dst, "revs": [rev], "dry_run": True, "commit": False})
    rc, out, err = cli("--compact", "call", "merge", payload)
    dt = (time.perf_counter() - t0) * 1000
    assert rc == 0, err
    m = json.loads(out)
    assert m["dry_run"] and not m["committed"], m
    print(f"  zero_wc merge preview of r{rev} in {dt:.0f} ms: applied={m['applied_revs']} conflicts={m['conflicts']}")


def test_mcp_stdio():
    print("=== C. MCP stdio server handshake & tools/call test ===")
    tmp_repo = None
    cat_url = REMOTE_URL
    cat_args = ["mcp"]
    if not cat_url:
        tmp_repo = tempfile.mkdtemp(prefix="svn_mcp_stdio_repo_")
        repo_path = os.path.join(tmp_repo, "repo")
        subprocess.run(["svnadmin", "create", repo_path], check=True, capture_output=True, timeout=20)
        cat_url = __file_uri__(repo_path) + "/trunk/README"
        data_dir = os.path.join(tmp_repo, "data")
        cli("--repo-root", __file_uri__(repo_path), "--data-dir", data_dir, "--compact", "call", "commit",
            json.dumps({"base_url": __file_uri__(repo_path), "ops": [{"action": "mkdir", "path": "trunk"}, {"action": "put", "path": "trunk/README", "content": "local MCP stdio test\nline2\nline3\n"}], "message": "init"}))
        cat_args = ["mcp", "--repo-root", __file_uri__(repo_path), "--data-dir", data_dir]
    msg1 = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2024-11-05"}}) + "\n"
    msg2 = json.dumps({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}) + "\n"
    try:
        p = subprocess.run([EXE] + cat_args, input=(msg1 + msg2).encode("utf-8"), capture_output=True, timeout=30)
        lines = [json.loads(l) for l in p.stdout.decode("utf-8").splitlines() if l.strip().startswith("{")]
        by_id = {o["id"]: o for o in lines if isinstance(o, dict) and "id" in o}
        assert 1 in by_id and "result" in by_id[1], f"initialize failed: {p.stdout[:400]}"
        tools = by_id[2]["result"]["tools"]
        names = [t["name"] for t in tools]
        assert "svn_cat" in names and "svn_review_create" in names
        print(f"  initialize OK; tools/list OK: {len(tools)} tools")

        msg3 = json.dumps({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "svn_cat", "arguments": {"url": cat_url, "line_count": 5}}}) + "\n"
        p2 = subprocess.run([EXE] + cat_args, input=msg3.encode("utf-8"), capture_output=True, timeout=30)
        o3 = [json.loads(l) for l in p2.stdout.decode("utf-8").splitlines() if l.strip().startswith("{")][0]
        assert o3["result"]["isError"] is False, o3
        print("  tools/call svn_cat OK")
    finally:
        if tmp_repo:
            subprocess.run([EXE, "--data-dir", os.path.join(tmp_repo, "data"), "review", "server", "stop"], capture_output=True, timeout=10)
            shutil.rmtree(tmp_repo, ignore_errors=True)


if __name__ == "__main__":
    test_remote_full_write_txn_then_abort()
    test_remote_merge_dry_run()
    test_mcp_stdio()
