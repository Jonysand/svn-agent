"""End-to-end tests for zero-WC cross-branch merge review bundles (binary/missing-target safeguards).

Safety: uses ONLY local isolated `svnadmin create` repositories (file:// URLs). Never writes to remote servers.
"""
import base64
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


def cli(args, data_dir, expect_ok=True, timeout=60):
    p = subprocess.run(
        [EXE, "--compact", "--data-dir", data_dir] + args,
        capture_output=True,
        timeout=timeout,
    )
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
    assert p.returncode != 0 or (isinstance(parsed, dict) and parsed.get("ok") is False), (
        f"Expected failure but succeeded: {args} -> {out or err}"
    )
    return parsed if parsed is not None else (out + "\n" + err)


def cat_bytes(url, data_dir):
    # Read exact raw bytes straight from repository FS via svnlook (test-only helper, never uses CLI UTF-8 lossy output).
    from urllib.parse import urlparse, unquote
    parsed = urlparse(url)
    assert parsed.scheme == "file", "test only supports file:// URLs"
    local_fs_path = unquote(parsed.path)
    if os.name == "nt":
        local_fs_path = local_fs_path.lstrip("/")
    local_fs_path = os.path.normpath(local_fs_path)
    # Find repo root containing db/revprops (walk up)
    probe = local_fs_path
    repo_root = None
    while probe:
        if os.path.isdir(os.path.join(probe, "db", "revprops")):
            rel = os.path.relpath(local_fs_path, probe).replace("\\", "/")
            repo_root = probe
            break
        parent = os.path.dirname(probe.rstrip("\\/"))
        if parent == probe:
            break
        probe = parent
    else:
        raise AssertionError("repo root not found for " + url)
    if not repo_root or not os.path.isdir(os.path.join(repo_root, "db", "revprops")):
        raise AssertionError("repo root not found for " + url)
    out = subprocess.run(["svnlook", "cat", repo_root, rel], capture_output=True, timeout=60)
    assert out.returncode == 0, out.stderr.decode("utf-8", "replace")
    return out.stdout


def main():
    print("=== E2E: Zero-WC merge review safeguards (binary/missing-target/HTML handoff) ===")
    work = tempfile.mkdtemp(prefix="svn_merge_zwc_")
    data_a = os.path.join(work, "session_A")
    data_b = os.path.join(work, "session_B_fresh")
    try:
        repo = os.path.join(work, "repo")
        subprocess.run(["svnadmin", "create", repo], check=True, timeout=30)
        root_url = __file_uri__(repo)
        src_url = root_url + "/trunk"
        dst_url = root_url + "/branches/online"

        # r1: base layout on trunk
        base_bin = bytes([0, 159, 146, 150]) + os.urandom(4096)
        base_ops = [
            {"action": "mkdir", "path": "trunk"},
            {"action": "mkdir", "path": "trunk/ci_only"},
            {"action": "put", "path": "trunk/a.py", "content": "def foo():\n    return 1\n\nVALUE = 10\n"},
            {"action": "put", "path": "trunk/c.py", "content": "def bar():\n    return 'base'\n"},
            {"action": "put", "path": "trunk/ci_only/job.py", "content": "JOB = 1\n"},
            {"action": "put", "path": "trunk/engine.bin", "content_base64": base64.b64encode(base_bin).decode("ascii")},
        ]
        cli(["call", "commit", json.dumps({"base_url": root_url, "ops": base_ops, "message": "init", "dry_run": False})], data_a)

        # r2: release copied from trunk
        cli(["call", "commit", json.dumps({
            "base_url": root_url, "message": "branch",
            "ops": [{"action": "mkdir", "path": "branches"}, {"action": "cp", "path": "branches/online", "src_path": "trunk", "src_rev": -1}],
            "dry_run": False,
        })], data_a)

        # r3 on trunk: clean edit on a.py + new file added.py
        cli(["call", "commit", json.dumps({
            "base_url": src_url, "message": "trunk clean", "dry_run": False,
            "ops": [
                {"action": "put", "path": "a.py", "content": "def foo():\n    return 1\n\nVALUE = 20\nNEW_CONST = True\n"},
                {"action": "put", "path": "added.py", "content": "NEW_FILE = 'hello'\n"},
            ],
        })], data_a)

        # r4 on trunk: conflicting edit on c.py + binary edit + edit to ci_only/job.py (which we will delete on online)
        new_bin = bytes([0, 17, 34, 51]) + os.urandom(8192)
        cli(["call", "commit", json.dumps({
            "base_url": src_url, "message": "trunk conflicts & binary", "dry_run": False,
            "ops": [
                {"action": "put", "path": "c.py", "content": "def bar():\n    return 'trunk_version'\n"},
                {"action": "put", "path": "engine.bin", "content_base64": base64.b64encode(new_bin).decode("ascii")},
                {"action": "put", "path": "ci_only/job.py", "content": "JOB = 2\n"},
            ],
        })], data_a)

        # r5 on release: local edit on c.py (conflicts with r4), local different engine.bin, delete ci_only
        online_bin = bytes([0, 77, 88, 99]) + os.urandom(5120)
        cli(["call", "commit", json.dumps({
            "base_url": dst_url, "message": "online diverge", "dry_run": False,
            "ops": [
                {"action": "put", "path": "c.py", "content": "def bar():\n    return 'online_version'\n"},
                {"action": "put", "path": "engine.bin", "content_base64": base64.b64encode(online_bin).decode("ascii")},
                {"action": "rm", "path": "ci_only/job.py"},
            ],
        })], data_a)
        r_clean = 3
        r_conflict = 4

        html_path = os.path.join(work, "merge_review.html")
        create_args = {
            "kind": "merge", "src_url": src_url, "dst_url": dst_url,
            "revs": [r_clean, r_conflict], "mode": "zero_wc",
            "record_mergeinfo": False, "open": False, "review": True,
            "message": "test merge", "html_out": html_path,
        }
        res = cli(["call", "review_create", json.dumps(create_args)], data_a)
        assert res["committed"] if "committed" in res else True
        assert res["has_conflicts"] is True, "expected conflict flag"
        mb = res.get("merge_backend") or {}
        assert "changed_files" not in mb, "merge_backend in extra must be slim (no large payloads)"
        assert os.path.isfile(html_path), "standalone HTML not exported"

        rid = res["review_id"]
        meta = json.loads(open(os.path.join(data_a, "reviews", rid, "review.json"), "r", encoding="utf-8").read())
        by_path = {f["path"]: f for f in meta["files"]}

        # Clean text merge should be included & conflict-free
        assert by_path["a.py"]["included"] is True and by_path["a.py"]["conflicted"] is False
        assert by_path["added.py"]["change"] == "added" and by_path["added.py"]["base_rev"] == -1

        # Text conflict must be flagged conflicted=True (hard blocker)
        assert by_path["c.py"]["conflicted"] is True and by_path["c.py"]["included"] is True

        # Binary conflict must NEVER have text conflict markers and must default to included=False, with source bytes embedded
        assert by_path["engine.bin"]["binary"] is True
        assert by_path["engine.bin"]["conflicted"] is False
        assert by_path["engine.bin"]["included"] is False
        html_text = open(html_path, "r", encoding="utf-8").read()
        assert base64.b64encode(new_bin).decode("ascii") not in html_text, "binary bytes must NOT be embedded in HTML"
        assert os.path.getsize(html_path) < 200 * 1024, "HTML bundle should be small (metadata markers only for binaries)"
        assert by_path["engine.bin"].get("source_url"), "binary marker must carry source_url"
        assert by_path["engine.bin"].get("source_rev", -1) > 0, "binary marker must carry exact source_rev"

        # Missing-target (source modified ci_only/job.py which is deleted on online) must default to included=False
        assert by_path["ci_only/job.py"]["included"] is False
        assert by_path["ci_only/job.py"]["conflicted"] is False

        # Commit must be blocked while text conflict markers remain (unapproved + conflicted)
        commit_blocked = cli([
            "review", "commit", "--file", html_path, "--approve-first",
        ], data_b, expect_ok=False)
        assert commit_blocked, "commit should be blocked"
        # Confirm remote a.py was NOT committed when blocked by conflict
        assert cat_bytes(dst_url + "/a.py", data_b) == b"def foo():\n    return 1\n\nVALUE = 10\n"

        # Resolve text conflict via review_update in session B (fresh store, pass review_id via imported file? update needs local id;
        # so resolve by committing explicit included_files subset with markers excluded -> proves opt-in semantics)
        sub = cli([
            "review", "commit", "--file", html_path, "--approve-first",
            "--files", "a.py,added.py",
        ], data_b)
        assert sub.get("committed") is True and sub.get("revision"), f"partial commit failed: {sub}"
        assert cat_bytes(dst_url + "/a.py", data_b) == b"def foo():\n    return 1\n\nVALUE = 20\nNEW_CONST = True\n"
        assert cat_bytes(dst_url + "/added.py", data_b) == b"NEW_FILE = 'hello'\n"
        # Binary & missing target remain untouched
        assert cat_bytes(dst_url + "/engine.bin", data_b) == online_bin
        try:
            cat_bytes(dst_url + "/ci_only/job.py", data_b)
            raise AssertionError("missing-target conflict file must NOT be created by default")
        except AssertionError as e:
            if "must NOT" in str(e):
                raise

        # Now opt into binary source bytes explicitly via included_files on same HTML in another session
        sub_bin = cli([
            "review", "commit", "--file", html_path, "--approve-first",
            "--files", "engine.bin",
        ], os.path.join(work, "session_C"), timeout=90)
        assert sub_bin.get("committed") is True, f"binary opt-in commit failed: {sub_bin}"
        got_bin = cat_bytes(dst_url + "/engine.bin", data_b)
        assert got_bin == new_bin, f"binary bytes mismatch: got {len(got_bin)} expected {len(new_bin)}"

        # Verify binary_file_overrides on a never-committed binary file (separate review so base_rev is fresh)
        override_html = os.path.join(work, "override_test.html")
        t_rev = int(sub_bin.get("revision") or 7)
        # Create trunk engine2.bin in a fresh revision, then merge-review only that file with include filter
        src_r2 = t_rev + 10
        cli(["call", "commit", json.dumps({
            "base_url": src_url, "message": "add engine2 binary", "dry_run": False,
            "ops": [{"action": "put", "path": "engine2.bin", "content_base64": base64.b64encode(b"\x00ENGINE2\x00" * 50).decode("ascii")}],
        })], data_a)
        # Find exact rev of engine2.bin via log
        lg2 = cli(["log", src_url + "/engine2.bin", "--limit", "1"], data_a)
        r_e2 = lg2[0]["rev"]
        res_ov = cli([
            "call", "review_create",
            json.dumps({
                "kind": "merge", "src_url": src_url, "dst_url": dst_url,
                "revs": [r_e2], "mode": "zero_wc", "record_mergeinfo": False,
                "open": False, "message": "test binary override", "html_out": override_html,
            }),
        ], data_a)
        custom_bin = b"CUSTOM_LOCAL_BINARY\x00\\xff" + os.urandom(4096)
        custom_p = os.path.join(work, "my_custom_engine.exe")
        open(custom_p, "wb").write(custom_bin)
        sub_local = cli([
            "call", "review_commit",
            json.dumps({
                "review_file": override_html, "approve_first": True,
                "included_files": ["engine2.bin"],
                "binary_file_overrides": {"engine2.bin": custom_p},
            }),
        ], data_b)
        assert sub_local.get("committed") is True, f"override commit failed: {sub_local}"
        assert cat_bytes(dst_url + "/engine2.bin", data_b) == custom_bin, "local binary override bytes must be committed exactly"

        html_txt = open(html_path, "r", encoding="utf-8").read()
        tampered = html_txt.replace(f'"new_size":{len(new_bin)}', f'"new_size":{len(new_bin) + 999}', 1)
        bad_p = os.path.join(work, "tampered_bin.html")
        open(bad_p, "w", encoding="utf-8").write(tampered)
        bad_res = cli(["review", "show", "--file", bad_p, "--brief"], data_b, expect_ok=False)
        assert bad_res, "tampered binary size must fail integrity check"

        print("ALL ZERO-WC MERGE SAFEGUARD TESTS PASSED!")
    finally:
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    main()
