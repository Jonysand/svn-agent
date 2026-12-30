import json
import os
import shutil
import subprocess
import tempfile
import time

def __file_uri__(path):
    from pathlib import Path
    return Path(path).resolve().as_uri()


ISOLATED_SVN_CFG = os.path.join(tempfile.gettempdir(), f"svn-agent-test-cfg-{os.getpid()}")
os.makedirs(os.path.join(ISOLATED_SVN_CFG, "auth"), exist_ok=True)
PROJ = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
EXE = os.path.join(PROJ, "target", "release", "svn-agent.exe" if os.name == "nt" else "svn-agent")
import os
PY_URL = os.environ.get("SVNAGENT_TEST_REMOTE_URL", "")
OL_URL = os.environ.get("SVNAGENT_TEST_REMOTE_BRANCH_URL", "")


def run_tool(engine_args, tool, payload):
    cmd = [EXE, "--compact", "call", tool, json.dumps(payload, ensure_ascii=False)] + engine_args
    p = subprocess.run(cmd, capture_output=True, timeout=60)
    out = p.stdout.decode("utf-8", "replace").strip()
    err = p.stderr.decode("utf-8", "replace").strip()
    if not out:
        raise AssertionError(f"tool {tool} produced no stdout (rc={p.returncode}): {err}")
    v = json.loads(out)
    if p.returncode != 0:
        raise RuntimeError(f"tool {tool} failed: {v}")
    return v


def svn(*args):
    p = subprocess.run(["svn", "--config-dir", ISOLATED_SVN_CFG, "--non-interactive"] + list(args), capture_output=True, timeout=30)
    if p.returncode != 0:
        raise RuntimeError(f"svn {args} failed: {p.stderr.decode('utf-8', 'replace')}")
    return p.stdout.decode("utf-8", "replace")


def test_remote_readonly_and_safe_abort():
    if not PY_URL:
        print("SKIP remote test: set SVNAGENT_TEST_REMOTE_URL to run against a remote SVN repo")
        return
    print("=== 1. Remote subtree read / cat_many / edit dry-run / zero-WC commit transaction abort (0 commits) ===")
    c = run_tool([], "cat", {"url": PY_URL})
    # PY_URL may be a directory; list its entries and pick small text files
    listing = run_tool([], "ls", {"url": PY_URL})
    entries = listing.get("entries", [])
    file_names = [e["name"] for e in entries if e.get("kind") == "file"][:8]
    assert file_names, f"No files found directly under PY_URL={PY_URL}; set SVNAGENT_TEST_REMOTE_URL to a directory containing files"
    first_url = PY_URL.rstrip("/") + "/" + file_names[0]
    c = run_tool([], "cat", {"url": first_url})
    print(f"  cat {file_names[0]} OK: size={c['size']} committed_rev={c['committed_rev']} src={c['source']}")

    cm = run_tool([], "cat_many", {"urls": [PY_URL.rstrip("/") + "/" + n for n in file_names]})
    ok_cnt = sum(1 for r in cm["results"] if r.get("ok"))
    print(f"  cat_many {len(file_names)} files parallel OK: {ok_cnt} succeeded")

    # edit dry-run via full content replacement (works regardless of file syntax)
    ed = run_tool([], "edit", {
        "url": first_url,
        "content": c["content"] + "\n# svn-agent dry-run probe\n",
        "dry_run": True,
        "message": "test dry run",
    })
    assert ed["dry_run"] and not ed["committed"]
    print(f"  edit dry-run OK: base_rev_for_lock={ed['base_rev_for_lock']}")

    # zero-WC commit with transaction ABORT on remote (aborted via abort_edit, never creates revision)
    res = run_tool([], "commit", {
        "base_url": PY_URL,
        "ops": [{"action": "mkdir", "path": f"_svn_agent_probe_dir_{int(time.time())}"}],
        "message": "probe aborted transaction",
        "dry_run": True,
    })
    assert res["aborted"] and not res["committed"]
    c_after = run_tool([], "cat", {"url": first_url})
    assert c_after["content"] == c["content"]
    print("  remote transaction abort_edit verified: remote unchanged!")

    if OL_URL:
        logs = run_tool([], "log", {"url": PY_URL, "limit": 30, "with_paths": True})
        cand_revs = [e["rev"] for e in logs if any(p.get("kind") == 1 and p.get("action") == "M" for p in e.get("paths", []))][:3]
        print(f"  Testing zero-WC merge dry-run revs {cand_revs} -> target branch (NO commit, NO WC)")
        if cand_revs:
            m = run_tool([], "merge", {
                "src_url": PY_URL, "dst_url": OL_URL, "revs": cand_revs,
                "mode": "zero_wc", "dry_run": True, "commit": False, "resolve_policy": "postpone",
            })
            print(f"  zero_wc merge dry-run finished: applied={m['applied_revs']} conflicts={m['conflicts']}")


def build_local_repo(work):
    repo_path = os.path.join(work, "repo")
    subprocess.run(["svnadmin", "create", repo_path], check=True, timeout=30)
    root_url = __file_uri__(repo_path)
    # Build initial tree via zero-WC commit_ops itself! This also tests mkdir + put + propset in one atomic commit!
    ops = [
        {"action": "mkdir", "path": "trunk"},
        {"action": "mkdir", "path": "branches"},
        {"action": "mkdir", "path": "branches/b1"},
        {"action": "put", "path": "trunk/a.py", "content": "def foo():\n    return 1\n\n\ndef bar():\n    return 10\n"},
        {"action": "put", "path": "branches/b1/a.py", "content": "def foo():\n    return 1\n\n\ndef bar():\n    return 10\n"},
        {"action": "put", "path": "trunk/sub/b.py", "content": "x = 1\ny = 2\n"},
        {"action": "put", "path": "branches/b1/sub/b.py", "content": "x = 1\ny = 2\n"},
        {"action": "propset", "path": "trunk", "name": "custom:prop", "value": "hello", "is_dir": True},
    ]
    r = run_tool(["--repo-root", root_url], "commit", {
        "base_url": root_url,
        "ops": ops,
        "message": "init trunk and b1 via zero-WC",
        "dry_run": False,
    })
    assert r["committed"] and r["revision"] == 1, f"init commit failed: {r}"
    print("  local repo r1 committed via pure zero-WC RA commit_ops (mkdir+put+propset atomic)!")

    # Branch b1 -> make edits on trunk for cherry-pick testing
    # Commit 2 on trunk: change bar() 10 -> 20 in a.py (non-conflicting with branch edit on foo())
    run_tool(["--repo-root", root_url], "edit", {
        "url": root_url + "/trunk/a.py",
        "old_text": "    return 10",
        "new_text": "    return 20",
        "commit_placeholder": True,
        "dry_run": False,
        "message": "change bar to 20",
    })
    r2 = run_tool(["--repo-root", root_url], "log", {"url": root_url + "/trunk/a.py", "limit": 1})
    rev_bar20 = r2[0]["rev"]

    # Commit 3 on branch b1: change foo() 1 -> 99 (disjoint line from bar change -> should merge cleanly 3-way!)
    run_tool(["--repo-root", root_url], "edit", {
        "url": root_url + "/branches/b1/a.py",
        "old_text": "    return 1\n",
        "new_text": "    return 99\n",
        "dry_run": False,
        "message": "b1 local change on foo",
    })

    # Commit 4 on trunk: also modify foo() to 42 (conflicting with b1's 99!) in a second file sub/b.py? Let's make conflict on a.py line foo!
    # Instead commit 4 on trunk changes foo() -> 42. When merging rev_bar20 (bar change) it's clean. Then merge commit4 (foo 42) conflicts with b1's foo=99!
    run_tool(["--repo-root", root_url], "edit", {
        "url": root_url + "/trunk/a.py",
        "old_text": "    return 1\n",
        "new_text": "    return 42\n",
        "dry_run": False,
        "message": "change foo to 42",
    })
    r4 = run_tool(["--repo-root", root_url], "log", {"url": root_url + "/trunk/a.py", "limit": 1})
    rev_foo42 = r4[0]["rev"]

    return root_url, rev_bar20, rev_foo42


def test_local_full_lifecycle():
    print("=== 2. Local isolated repo full lifecycle (zero-WC commit, optimistic lock, zero-WC merge, sparse_wc merge) ===")
    work = tempfile.mkdtemp(prefix="svn_agent_e2e_")
    try:
        root_url, rev_bar20, rev_foo42 = build_local_repo(work)
        engine_args = ["--repo-root", root_url, "--data-dir", os.path.join(work, "data")]

        # 2.1 Verify local edit results
        c1 = run_tool(engine_args, "cat", {"url": root_url + "/branches/b1/a.py"})
        assert "return 99" in c1["content"], c1["content"]
        pp = run_tool(engine_args, "proplist", {"url": root_url + "/trunk"})
        assert pp.get("custom:prop") == "hello", pp
        print("  proplist & edit on local repo verified OK")

        # 2.2 Optimistic lock conflict test:
        # Read a.py at current rev, simulate another person committing to a.py, then try edit with stale expected_rev!
        stale_rev = run_tool(engine_args, "cat", {"url": root_url + "/trunk/a.py"})["committed_rev"]
        run_tool(engine_args, "edit", {
            "url": root_url + "/trunk/a.py",
            "old_text": "    return 20",
            "new_text": "    return 21",
            "dry_run": False,
            "message": "other person commit",
        })
        rejected = False
        try:
            run_tool(engine_args, "edit", {
                "url": root_url + "/trunk/a.py",
                "old_text": "    return 21",
                "new_text": "    return 999",
                "expected_rev": stale_rev,
                "dry_run": False,
                "message": "stale base overwrite attempt - MUST FAIL",
            })
        except Exception as e:
            rejected = "Out-of-date" in str(e)
            print(f"  stale-base edit rejected as expected: {str(e)[:120]}")
        assert rejected, "Optimistic lock FAILED to reject stale edit!"
        content_now = run_tool(engine_args, "cat", {"url": root_url + "/trunk/a.py"})["content"]
        assert "999" not in content_now and "return 21" in content_now
        print("  Optimistic lock preserved concurrent edit (no silent overwrite)!")

        # 2.3 Zero-WC merge clean cherry-pick: rev_bar20 from trunk to branches/b1
        m1 = run_tool(engine_args, "merge", {
            "src_url": root_url + "/trunk",
            "dst_url": root_url + "/branches/b1",
            "revs": [rev_bar20],
            "mode": "zero_wc",
            "dry_run": False,
            "commit": True,
            "resolve_policy": "postpone",
            "record_mergeinfo": True,
            "message": f"merge r{rev_bar20} from trunk (zero-WC)",
        })
        assert m1["committed"] and not m1["has_conflicts"], f"merge1 failed: {m1}"
        b1_a = run_tool(engine_args, "cat", {"url": root_url + "/branches/b1/a.py"})["content"]
        assert "return 99" in b1_a and "return 20" in b1_a, f"3-way merge wrong content:\n{b1_a}"
        print(f"  zero-WC merge r{rev_bar20} committed cleanly, preserved branch local change (foo=99) and applied trunk change (bar=20)!")

        # Check mergeinfo recorded
        pp_b1 = run_tool(engine_args, "proplist", {"url": root_url + "/branches/b1"})
        print(f"  branch b1 svn:mergeinfo = {pp_b1.get('svn:mergeinfo')}")
        assert str(rev_bar20) in str(pp_b1.get("svn:mergeinfo", "")), f"mergeinfo not recorded properly: {pp_b1}"

        # Re-merge same rev -> should be filtered as already merged (idempotency)
        m_repeat = run_tool(engine_args, "merge", {
            "src_url": root_url + "/trunk",
            "dst_url": root_url + "/branches/b1",
            "revs": [rev_bar20],
            "mode": "zero_wc",
            "dry_run": False,
            "commit": True,
            "message": "repeat merge",
        })
        assert not m_repeat["committed"] and m_repeat["eligible_revs"] == [], f"repeat merge not filtered: {m_repeat}"
        print("  mergeinfo idempotency verified (re-merging same rev is a no-op)!")

        # 2.4 Zero-WC merge with conflict: rev_foo42 (foo->42) vs branch b1 (foo->99)
        m_conf = run_tool(engine_args, "merge", {
            "src_url": root_url + "/trunk",
            "dst_url": root_url + "/branches/b1",
            "revs": [rev_foo42],
            "mode": "zero_wc",
            "dry_run": False,
            "commit": True,  # Should NOT commit because policy=postpone and there is a conflict!
            "resolve_policy": "postpone",
            "record_mergeinfo": True,
            "message": f"merge r{rev_foo42} from trunk",
        })
        assert m_conf["has_conflicts"] and not m_conf["committed"], f"conflict was not properly caught/aborted: {m_conf}"
        b1_after_conf = run_tool(engine_args, "cat", {"url": root_url + "/branches/b1/a.py"})["content"]
        assert b1_after_conf == b1_a, "branch b1 content was modified despite aborted merge commit!"
        print(f"  Conflict detected & commit safely NOT executed; branch untouched. Conflict markers sample:")
        print("   ", m_conf["conflict_details"][0]["content_with_markers"].replace("\n", " | ")[:200])

        # Resolve conflict via resolved_overrides and commit
        resolved_text = b1_a.replace("return 99", "return 100")  # semantic resolution: developer chose 100!
        m_res = run_tool(engine_args, "merge", {
            "src_url": root_url + "/trunk",
            "dst_url": root_url + "/branches/b1",
            "revs": [rev_foo42],
            "mode": "zero_wc",
            "dry_run": False,
            "commit": True,
            "resolve_policy": "postpone",
            "record_mergeinfo": True,
            "resolved_overrides": {"a.py": resolved_text},
            "message": f"merge r{rev_foo42} with conflict resolved",
        })
        assert m_res["committed"] and not m_res["has_conflicts"], f"resolved merge failed: {m_res}"
        b1_final = run_tool(engine_args, "cat", {"url": root_url + "/branches/b1/a.py"})["content"]
        assert "return 100" in b1_final, f"resolved content wrong: {b1_final}"
        print("  Conflict resolved via resolved_overrides -> committed cleanly!")

        # 2.5 Native sparse WC merge test (official svn_client_merge_peg5 engine):
        # Add a new commit on trunk modifying sub/b.py, merge via sparse_wc mode with keep_wc=True to inspect WC
        run_tool(engine_args, "edit", {
            "url": root_url + "/trunk/sub/b.py",
            "old_text": "x = 1",
            "new_text": "x = 100",
            "dry_run": False,
            "message": "update b.py",
        })
        r_b = run_tool(engine_args, "log", {"url": root_url + "/trunk/sub/b.py", "limit": 1})[0]["rev"]
        m_wc = run_tool(engine_args, "merge", {
            "src_url": root_url + "/trunk",
            "dst_url": root_url + "/branches/b1",
            "revs": [r_b],
            "mode": "sparse_wc",
            "commit": True,
            "dry_run": False,
            "keep_wc": False,
            "message": f"sparse_wc merge r{r_b}",
        })
        print(f"  sparse_wc merge result: ok={m_wc['ok']} committed={m_wc['committed']} conflicts={m_wc['conflicts']} expanded_files={m_wc['expanded_file_count']} err={m_wc['error']}")
        b1_bpy = run_tool(engine_args, "cat", {"url": root_url + "/branches/b1/sub/b.py"})["content"]
        assert "x = 100" in b1_bpy, f"sparse_wc merge did not apply change to sub/b.py! content={b1_bpy}, result={m_wc}"
        print("  sparse_wc native merge committed and verified via remote cat!")

        print("ALL LOCAL LIFECYCLE TESTS PASSED!")
    finally:
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    test_remote_readonly_and_safe_abort()
    test_local_full_lifecycle()
