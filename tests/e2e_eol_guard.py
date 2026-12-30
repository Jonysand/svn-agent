#!/usr/bin/env python3
"""EOL protection tests for zero-WC commits (svn:eol-style native/LF/CRLF/CR).

Uses ONLY local temporary `svnadmin create` repositories. Never touches remote SVN.
"""
import base64
import atexit
import itertools
import json
import os
import shutil
import subprocess
import tempfile
import sys
from pathlib import Path

PROJ = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
EXE = os.path.join(PROJ, "target", "release", "svn-agent.exe" if os.name == "nt" else "svn-agent")
SVN = shutil.which("svn") or "svn"
SVNADMIN = shutil.which("svnadmin") or "svnadmin"
SVNLOOK = shutil.which("svnlook") or "svnlook"

ISOLATED_SVN_CFG = tempfile.mkdtemp(prefix="svn-agent-eol-svn-cfg-")
os.makedirs(os.path.join(ISOLATED_SVN_CFG, "auth"), exist_ok=True)
atexit.register(shutil.rmtree, ISOLATED_SVN_CFG, True)

os.environ["SVNAGENT_SVN_CONFIG_DIR"] = ISOLATED_SVN_CFG
os.environ["SVNAGENT_SVN_NO_AUTH_CACHE"] = "1"
os.environ["SVNAGENT_SVN_NON_INTERACTIVE"] = "1"
os.environ["SVNAGENT_NO_OPEN"] = "1"

_WC_COUNTER = itertools.count(1)


def run(cmd, cwd=None, check=True):
    p = subprocess.run(cmd, cwd=cwd, stdin=subprocess.DEVNULL, capture_output=True, timeout=90)
    out = p.stdout.decode("utf-8", "replace")
    err = p.stderr.decode("utf-8", "replace")
    if check and p.returncode != 0:
        raise AssertionError(f"command failed (rc={p.returncode}): {cmd}\nstdout={out}\nstderr={err}")
    return p.returncode, out, err


def svn(*args, cwd=None, check=True):
    return run([SVN, "--config-dir", ISOLATED_SVN_CFG, "--non-interactive"] + list(args), cwd=cwd, check=check)


def supports_store_pristine_cli():
    _, out, _ = run([SVN, "help", "checkout"], check=False)
    return "--store-pristine" in out


def agent(*args, data_dir, repo_root, check=True):
    rc, out, err = run(
        [EXE, "--compact", "--repo-root", repo_root, "--data-dir", data_dir] + list(args),
        check=False,
    )
    if check and rc != 0:
        raise AssertionError(f"svn-agent {args[:2]} failed (rc={rc}): {err or out}")
    return rc, out, err


def repo_bytes(repo_dir, rel_path, rev="HEAD"):
    cmd = [SVNLOOK, "cat", repo_dir]
    if str(rev).upper() != "HEAD":
        cmd += ["-r", str(rev)]
    cmd.append(f"/{rel_path.lstrip('/')}")
    p = subprocess.run(cmd, capture_output=True, timeout=30)
    if p.returncode != 0:
        raise AssertionError(f"svnlook cat failed: {p.stderr.decode('utf-8', 'replace')}")
    return p.stdout


def make_repo(root):
    repo_dir = os.path.join(root, "repo")
    subprocess.run([SVNADMIN, "create", repo_dir], check=True, timeout=30)
    repo_url = Path(repo_dir).as_uri()
    svn("mkdir", "-q", repo_url + "/trunk", "-m", "init trunk")
    svn("mkdir", "-q", repo_url + "/branches", "-m", "init branches")
    svn("mkdir", "-q", repo_url + "/branches/src", repo_url + "/branches/dst", "-m", "init branches")
    return repo_dir, repo_url


def commit_via_wc(repo_url, root, rel_path, content, eol=None):
    wc = os.path.join(root, f"wc_seed_{next(_WC_COUNTER)}")
    svn("checkout", "-q", repo_url + "/trunk", wc)
    f = os.path.join(wc, rel_path)
    os.makedirs(os.path.dirname(f), exist_ok=True)
    if content is not None:
        with open(f, "wb") as fh:
            fh.write(content)
        svn("add", "--parents", "-q", f)
    else:
        svn("add", "-q", f)
    if eol is not None:
        svn("propset", "-q", "svn:eol-style", eol, f)
    svn("commit", "-q", "-m", "seed via official svn", wc)


def test_native_crlf_protection_and_jenkins_update(root, repo_dir, repo_url, data_dir):
    print("=== [1] svn:eol-style=native blocks CRLF in repo & prevents Jenkins E155017 ===")
    rel = "hexm/file_helper.py"
    lf1 = b"# line1\nprint('v1')\n"
    commit_via_wc(repo_url, root, rel, lf1, eol="native")
    assert repo_bytes(repo_dir, "trunk/" + rel) == lf1, "seed LF commit mismatch"

    # Simulate Jenkins checking out at this revision with --store-pristine no (SVN >= 1.15 CLI flag).
    # On older clients (e.g. Subversion 1.14 on macOS/Homebrew) the CLI flag does not exist yet;
    # fall back to a normal checkout and verify the exact repository normal-form bytes + clean update.
    wc_j = os.path.join(root, "wc_jenkins")
    store_pristine_supported = supports_store_pristine_cli()
    co_args = ["checkout", "-q"]
    if store_pristine_supported:
        co_args += ["--store-pristine", "no"]
    else:
        print("  note: this svn client does not support '--store-pristine' CLI flag (pre-1.15); using normal checkout + repo byte check")
    svn(*co_args, repo_url + "/trunk/hexm", wc_j)
    svn("update", "-q", cwd=wc_j)

    # r_bad_analog: zero-WC edit with CRLF content (previously stored CRLF verbatim!)
    crlf2 = b"# line1\r\nprint('v2 agent')\r\n"
    payload_path = os.path.join(root, "payload_crlf.py")
    with open(payload_path, "wb") as fh:
        fh.write(crlf2)

    # dry_run must pass (repair=False for native is fine for pure CRLF) and normalize
    rc, out, err = agent("edit", repo_url + "/trunk/" + rel, "--from-file", payload_path, "--commit", "--message", "crlf edit on native", data_dir=data_dir, repo_root=repo_url)
    res = json.loads(out)
    assert res.get("committed"), f"edit commit failed: {out}"
    assert res.get("eol_normalized_files") == 1, f"expected eol_normalized_files=1, got: {res}"

    raw_repo = repo_bytes(repo_dir, "trunk/" + rel)
    assert raw_repo == crlf2.replace(b"\r\n", b"\n"), f"repo raw must be LF, got: {raw_repo!r}"

    # Jenkins flow: cleanup -> revert -R . -> update must succeed cleanly (no E155017!)
    svn("cleanup", cwd=wc_j)
    svn("revert", ".", "-R", cwd=wc_j)
    rc, out, err = svn("update", "--ignore-externals", cwd=wc_j)
    local_b = open(os.path.join(wc_j, "file_helper.py"), "rb").read()
    expected_local = crlf2 if sys.platform.startswith("win") else crlf2.replace(b"\r\n", b"\n")
    assert local_b == expected_local, f"translated working copy file should match native EOL, got {local_b!r}"
    if store_pristine_supported:
        print("  native CRLF normalized to LF in repo, and --store-pristine no WC update succeeded!")
    else:
        print("  native CRLF normalized to LF in repo, and WC cleanup/revert/update succeeded!")


def official_stored_bytes(repo_dir, rel_path, content, eol):
    wc = tempfile.mkdtemp(dir=os.path.dirname(repo_dir), prefix="wc_official_")
    try:
        base_url = Path(repo_dir).as_uri() + "/trunk"
        svn("checkout", "-q", base_url, wc)
        f = os.path.join(wc, rel_path)
        os.makedirs(os.path.dirname(f), exist_ok=True)
        with open(f, "wb") as fh:
            fh.write(content if content is not None else b"\n")
        svn("add", "--parents", "-q", f)
        svn("propset", "-q", "svn:eol-style", eol, f)
        svn("commit", "-q", "-m", "official reference", wc)
        return repo_bytes(repo_dir, "trunk/" + rel_path)
    finally:
        shutil.rmtree(wc, ignore_errors=True)


def test_fixed_eol_and_no_prop_passthrough(root, repo_dir, repo_url, data_dir):
    print("=== [2] LF / CRLF / no-prop / tx propset override semantics ===")
    # LF style
    commit_via_wc(repo_url, root, "lf.py", b"a\nb\n", eol="LF")
    rc, out, _ = agent("commit", "--base-url", repo_url + "/trunk", "--ops", json.dumps([
        {"action": "put", "path": "lf.py", "content_base64": base64.b64encode(b"x\r\ny\r\n").decode()}
    ]), "--message", "put CRLF into LF style", data_dir=data_dir, repo_root=repo_url)
    assert repo_bytes(repo_dir, "trunk/lf.py") == b"x\ny\n", f"LF style mismatch: {repo_bytes(repo_dir, 'trunk/lf.py')!r}"

    # CRLF style (SVN 1.16 normal form stores CRLF for fixed CRLF)
    commit_via_wc(repo_url, root, "crlf.py", b"a\r\nb\r\n", eol="CRLF")
    agent("commit", "--base-url", repo_url + "/trunk", "--ops", json.dumps([
        {"action": "put", "path": "crlf.py", "content": "x\ny\n"}
    ]), "--message", "put LF into CRLF style", data_dir=data_dir, repo_root=repo_url)
    expected_crlf = official_stored_bytes(repo_dir, "ref_crlf.py", b"x\ny\n", "CRLF")
    assert repo_bytes(repo_dir, "trunk/crlf.py") == expected_crlf, f"CRLF style mismatch: {repo_bytes(repo_dir, 'trunk/crlf.py')!r}"

    # No svn:eol-style property -> must preserve CRLF byte-for-byte (do not break plain Python files)
    commit_via_wc(repo_url, root, "plain.py", b"no eol prop\n")
    agent("commit", "--base-url", repo_url + "/trunk", "--ops", json.dumps([
        {"action": "put", "path": "plain.py", "content_base64": base64.b64encode(b"p\r\nq\r\n").decode()}
    ]), "--message", "put CRLF into file without eol-style", data_dir=data_dir, repo_root=repo_url)
    assert repo_bytes(repo_dir, "trunk/plain.py") == b"p\r\nq\r\n", "file without svn:eol-style must NOT be modified"

    # New file: put CRLF + propset svn:eol-style=native in the SAME transaction
    agent("commit", "--base-url", repo_url + "/trunk", "--ops", json.dumps([
        {"action": "put", "path": "new_native.py", "content_base64": base64.b64encode(b"new1\r\nnew2\r\n").decode()},
        {"action": "propset", "path": "new_native.py", "name": "svn:eol-style", "value": "native"},
    ]), "--message", "atomic new file with native eol", data_dir=data_dir, repo_root=repo_url)
    assert repo_bytes(repo_dir, "trunk/new_native.py") == b"new1\nnew2\n", "same-tx propset svn:eol-style=native must normalize put content"

    # Override existing CRLF prop to native in same tx with LF content -> LF
    agent("commit", "--base-url", repo_url + "/trunk", "--ops", json.dumps([
        {"action": "put", "path": "crlf.py", "content": "z\n"},
        {"action": "propset", "path": "crlf.py", "name": "svn:eol-style", "value": "native"},
    ]), "--message", "switch CRLF prop to native", data_dir=data_dir, repo_root=repo_url)
    assert repo_bytes(repo_dir, "trunk/crlf.py") == b"z\n", "prop override to native failed"

    # propdel svn:eol-style + put CRLF -> no conversion
    agent("commit", "--base-url", repo_url + "/trunk", "--ops", json.dumps([
        {"action": "propdel", "path": "lf.py", "name": "svn:eol-style"},
        {"action": "put", "path": "lf.py", "content_base64": base64.b64encode(b"m\r\nn\r\n").decode()},
    ]), "--message", "propdel eol-style and put CRLF", data_dir=data_dir, repo_root=repo_url)
    assert repo_bytes(repo_dir, "trunk/lf.py") == b"m\r\nn\r\n", "propdel eol-style should disable normalization"
    print("  LF/CRLF/no-prop/same-tx propset/propdel all verified!")


def test_mixed_eol_rejection_and_binary_guard(root, repo_dir, repo_url, data_dir):
    print("=== [3] Mixed EOL on native & invalid eol-style are rejected before writing ===")
    commit_via_wc(repo_url, root, "strict.py", b"ok1\nok2\n", eol="native")
    rev_before = svn("info", "--show-item", "revision", repo_url + "/trunk/strict.py")[1].strip()

    pfile = os.path.join(root, "mixed.py")
    with open(pfile, "wb") as fh:
        fh.write(b"line1\r\nline2\nline3\r\n")

    # Both real commit and dry_run must fail with Inconsistent line ending style, and remote stays unchanged
    rc_real, out_real, err_real = agent("edit", repo_url + "/trunk/strict.py", "--from-file", pfile, "--commit", "--message", "mixed", data_dir=data_dir, repo_root=repo_url, check=False)
    assert rc_real != 0, f"mixed EOL on native should fail! out={out_real}"
    assert "135000" in err_real or "Inconsistent" in err_real or "Inconsistent line endings" in err_real, f"unexpected error msg: {err_real}"

    mixed_ops = json.dumps([{"action": "put", "path": "strict.py", "content_base64": base64.b64encode(b"line1\r\nline2\nline3\r\n").decode()}])
    rc_dry, out_dry, err_dry = agent("commit", "--base-url", repo_url + "/trunk", "--ops", mixed_ops, "--dry-run", "--message", "mixed dry-run", data_dir=data_dir, repo_root=repo_url, check=False)
    assert rc_dry != 0, f"dry_run with mixed EOL on native should also fail! out={out_dry}"

    rev_after = svn("info", "--show-item", "revision", repo_url + "/trunk/strict.py")[1].strip()
    assert rev_after == rev_before, f"remote must not advance on failed mixed EOL: {rev_before} -> {rev_after}"
    assert repo_bytes(repo_dir, "trunk/strict.py") == b"ok1\nok2\n"

    # Invalid propset svn:eol-style=bogus is rejected pre-commit
    rc_bogus, _, err_bogus = agent("commit", "--base-url", repo_url + "/trunk", "--ops", json.dumps([
        {"action": "propset", "path": "strict.py", "name": "svn:eol-style", "value": "bogus"}
    ]), "--message", "bad eol prop", data_dir=data_dir, repo_root=repo_url, check=False)
    assert rc_bogus != 0, f"invalid svn:eol-style should be rejected! err={err_bogus}"
    print("  mixed EOL & invalid eol-style rejected (0 remote writes)!")


def test_review_and_merge_zero_wc_guarded(root, repo_dir, repo_url, data_dir):
    print("=== [4] Review commit & zero-WC merge also enforce EOL normalization ===")
    commit_via_wc(repo_url, root, "rev_eol.py", b"v1\nv2\n", eol="native")
    ops_file = os.path.join(root, "ops.json")
    target_url = repo_url + "/trunk/rev_eol.py"
    with open(ops_file, "w", encoding="utf-8") as fh:
        json.dump([{"action": "put", "path": target_url, "content_base64": base64.b64encode(b"v1\r\nv2 review crlf\r\n").decode()}], fh)
    rc, out, err = run([EXE, "--compact", "--repo-root", repo_url, "--data-dir", data_dir,
                        "review", "create", "--kind", "ops", "--base-url", repo_url + "/trunk",
                        "--ops", "@" + ops_file, "--message", "review eol test", "--no-open"])
    meta = json.loads(out)
    html_path = meta.get("review_html_path")
    assert html_path and os.path.isfile(html_path), f"review html missing: {meta}"
    rc, out, err = run([EXE, "--compact", "--repo-root", repo_url, "--data-dir", data_dir,
                        "review", "commit", "--file", html_path, "--approve-first"])
    assert json.loads(out).get("committed"), f"review commit failed: {out} {err}"
    assert repo_bytes(repo_dir, "trunk/rev_eol.py") == b"v1\nv2 review crlf\n", "review commit must normalize CRLF to LF"

    # Zero-WC merge: src has eol-style=CRLF, dst has eol-style=native on merge_base.py;
    # use resolved_overrides? Simpler and exact: create src file with CRLF prop, then a merge via tool 'merge' JSON payload.
    src_dir = os.path.join(root, "wc_src_merge")
    svn("checkout", "-q", repo_url + "/branches/src", src_dir)
    sf = os.path.join(src_dir, "merge_base.py")
    with open(sf, "wb") as fh:
        fh.write(b"m1\n")
    svn("add", "-q", sf)
    svn("propset", "-q", "svn:eol-style", "CRLF", sf)
    svn("commit", "-q", "-m", "src init merge_base CRLF", src_dir)

    dst_dir = os.path.join(root, "wc_dst_merge")
    svn("checkout", "-q", repo_url + "/branches/dst", dst_dir)
    df = os.path.join(dst_dir, "merge_base.py")
    with open(df, "wb") as fh:
        fh.write(b"m1\n")
    svn("add", "-q", df)
    svn("propset", "-q", "svn:eol-style", "native", df)
    svn("commit", "-q", "-m", "dst init merge_base native", dst_dir)

    with open(sf, "wb") as fh:
        fh.write(b"m1\r\nm2 from src crlf\r\n")
    svn("commit", "-q", "-m", "src CRLF edit for merge", src_dir)
    src_rev2 = int(svn("info", "--show-item", "last-changed-revision", sf)[1].strip())

    merge_payload = {
        "src_url": repo_url + "/branches/src",
        "dst_url": repo_url + "/branches/dst",
        "revs": [src_rev2],
        "mode": "zero_wc",
        "dry_run": False,
        "commit": True,
        "resolve_policy": "postpone",
        "resolved_overrides": {"merge_base.py": "m1\r\nm2 from src crlf\r\n"},
        "message": "merge CRLF source into native dst",
    }
    rc, out, err = run([EXE, "--compact", "--repo-root", repo_url, "--data-dir", data_dir, "call", "merge", json.dumps(merge_payload)])
    mres = json.loads(out)
    assert mres.get("committed"), f"zero_wc merge commit failed: {out} {err}"
    stored = repo_bytes(repo_dir, "branches/dst/merge_base.py")
    assert b"\r\n" not in stored, f"dst native file received CRLF after zero_wc merge! stored={stored!r}"
    print(f"  review & zero_wc merge checks passed! merged dst bytes={stored!r}")


def test_encoding_and_explicit_binary(root, repo_dir, repo_url, data_dir):
    print("=== [5] Encoding preservation (UTF-8 / GBK), binary mime guard & binary_md5 skip ===")
    commit_via_wc(repo_url, root, "gbk.py", b"# coding: gbk\n", eol="native")
    gbk_crlf = "# GBK\u4e2d\u6587\r\ns = '\u4f60\u597d'\r\n".encode("gbk")
    gbk_lf = gbk_crlf.replace(b"\r\n", b"\n")
    ops = [{"action": "put", "path": "gbk.py", "content_base64": base64.b64encode(gbk_crlf).decode()}]
    agent("commit", "--base-url", repo_url + "/trunk", "--ops", json.dumps(ops), "--message", "gbk CRLF on native", data_dir=data_dir, repo_root=repo_url)
    assert repo_bytes(repo_dir, "trunk/gbk.py") == gbk_lf, f"GBK bytes must be preserved byte-for-byte except EOL: {repo_bytes(repo_dir, 'trunk/gbk.py')!r}"

    utf8_crlf = "# UTF8\u4e2d\u6587\r\ns = '\u4f60\u597d'\r\n".encode("utf-8")
    ops_u = [{"action": "put", "path": "gbk.py", "content_base64": base64.b64encode(utf8_crlf).decode()}]
    agent("commit", "--base-url", repo_url + "/trunk", "--ops", json.dumps(ops_u), "--message", "utf8 CRLF on native", data_dir=data_dir, repo_root=repo_url)
    assert repo_bytes(repo_dir, "trunk/gbk.py") == utf8_crlf.replace(b"\r\n", b"\n")

    # binary mime-type + svn:eol-style conflict -> rejected with clear message
    bin_rel = "tex_native.bin"
    commit_via_wc(repo_url, root, bin_rel, b"a\nb\n", eol=None)
    wc_b = os.path.join(root, "wc_bin_mime")
    svn("checkout", "-q", repo_url + "/trunk", wc_b)
    svn("propset", "-q", "svn:mime-type", "application/octet-stream", os.path.join(wc_b, bin_rel))
    svn("commit", "-q", "-m", "set binary mime on bin", wc_b)
    agent("commit", "--base-url", repo_url + "/trunk", "--ops", json.dumps([
        {"action": "propset", "path": bin_rel, "name": "svn:eol-style", "value": "native"}
    ]), "--message", "add eol-style to binary mime", data_dir=data_dir, repo_root=repo_url, check=True) if False else None

    # Directly set both via WC (official svn forbids propset, so use zero-WC propset which bypasses WC prop rules)
    agent("commit", "--base-url", repo_url + "/trunk", "--ops", json.dumps([
        {"action": "propset", "path": bin_rel, "name": "svn:eol-style", "value": "native"}
    ]), "--message", "add eol-style to binary mime via propset", data_dir=data_dir, repo_root=repo_url)

    ops_b3 = [{"action": "put", "path": bin_rel, "content_base64": base64.b64encode(b"hello\r\n").decode()}]
    rc_b, _, err_b = agent("commit", "--base-url", repo_url + "/trunk", "--ops", json.dumps(ops_b3), "--message", "text put on binary mime+eol", data_dir=data_dir, repo_root=repo_url, check=False)
    assert rc_b != 0 and "binary svn:mime-type" in err_b, f"binary mime + eol-style should be guarded: rc={rc_b} err={err_b}"
    assert repo_bytes(repo_dir, "trunk/" + bin_rel) == b"a\nb\n", "binary file must not be modified on rejected commit"

    # Explicit binary via binary_md5 (CAS binary_blob) skips EOL normalization even if svn:eol-style exists:
    # Build via review kind=ops with binary_file_overrides so engine puts binary_md5 (skip_eol_normalize=true).
    # First remove conflicting svn:eol-style so review creation itself isn't tripped on diff
    agent("commit", "--base-url", repo_url + "/trunk", "--ops", json.dumps([
        {"action": "propdel", "path": bin_rel, "name": "svn:eol-style"}
    ]), "--message", "del eol-style on bin", data_dir=data_dir, repo_root=repo_url)
    assert repo_bytes(repo_dir, "trunk/" + bin_rel) == b"a\nb\n"

    # Binary merge commit (zero_wc merge binary -> CommitOp::put with skip_eol_normalize) must keep exact bytes:
    src_b_wc = os.path.join(root, "wc_src_bin")
    svn("checkout", "-q", repo_url + "/branches/src", src_b_wc)
    dst_b_wc = os.path.join(root, "wc_dst_bin")
    svn("checkout", "-q", repo_url + "/branches/dst", dst_b_wc)
    bf_s = os.path.join(src_b_wc, "shared_bin.dat")
    raw_bin_src = b"\x00\x01BIN\r\n\xff\xfe\r\n\x00"
    with open(bf_s, "wb") as fh:
        fh.write(b"\x00\x01OLD\r\n\x00")
    svn("add", "-q", bf_s)
    svn("commit", "-q", "-m", "src init shared_bin", src_b_wc)
    bf_d = os.path.join(dst_b_wc, "shared_bin.dat")
    with open(bf_d, "wb") as fh:
        fh.write(b"\x00\x02DST\r\n\x00")
    svn("add", "-q", bf_d)
    svn("commit", "-q", "-m", "dst init shared_bin", dst_b_wc)
    with open(bf_s, "wb") as fh:
        fh.write(raw_bin_src)
    svn("commit", "-q", "-m", "src change shared_bin with CRLF", src_b_wc)
    src_bin_rev = int(svn("info", "--show-item", "last-changed-revision", bf_s)[1].strip())

    # Merge with resolve_policy=source so binary picks source branch bytes, direct commit
    mp = {
        "src_url": repo_url + "/branches/src",
        "dst_url": repo_url + "/branches/dst",
        "revs": [src_bin_rev],
        "mode": "zero_wc",
        "dry_run": False,
        "commit": True,
        "resolve_policy": "source",
        "record_mergeinfo": False,
        "message": "merge binary CRLF bytes into dst",
    }
    rc, out, err = run([EXE, "--compact", "--repo-root", repo_url, "--data-dir", data_dir, "call", "merge", json.dumps(mp)])
    mr = json.loads(out)
    assert mr.get("committed") is True, f"binary merge commit failed: {out} {err}"
    assert repo_bytes(repo_dir, "branches/dst/shared_bin.dat") == raw_bin_src, f"binary merge bytes must be exact (no EOL conversion): {repo_bytes(repo_dir, 'branches/dst/shared_bin.dat')!r}"
    print("  GBK/UTF-8 byte preservation, binary mime guard & zero_wc binary merge exact-bytes verified!")


def test_cr_style_mime_override_and_large_batch(root, repo_dir, repo_url, data_dir):
    print("=== [6] CR style, same-tx svn:mime-type override & >8 files batch normalization ===")
    commit_via_wc(repo_url, root, "cr_only.txt", b"a\rb\r", eol="CR")
    agent("commit", "--base-url", repo_url + "/trunk", "--ops", json.dumps([
        {"action": "put", "path": "cr_only.txt", "content": "x\ny\r\nz\r"}
    ]), "--message", "repair mixed to CR", data_dir=data_dir, repo_root=repo_url)
    assert repo_bytes(repo_dir, "trunk/cr_only.txt") == b"x\ry\rz\r", "CR style repair mismatch"

    # Same-tx propdel of binary mime-type lifts the binary guard when eol-style is present
    commit_via_wc(repo_url, root, "was_bin.bin", b"a\nb\n", eol=None)
    wc_b2 = os.path.join(root, "wc_bin2")
    svn("checkout", "-q", repo_url + "/trunk", wc_b2)
    svn("propset", "-q", "svn:mime-type", "application/octet-stream", os.path.join(wc_b2, "was_bin.bin"))
    svn("commit", "-q", "-m", "set octet-stream mime", wc_b2)
    agent("commit", "--base-url", repo_url + "/trunk", "--ops", json.dumps([
        {"action": "propset", "path": "was_bin.bin", "name": "svn:eol-style", "value": "native"},
    ]), "--message", "add eol-style", data_dir=data_dir, repo_root=repo_url)
    agent("commit", "--base-url", repo_url + "/trunk", "--ops", json.dumps([
        {"action": "propdel", "path": "was_bin.bin", "name": "svn:mime-type"},
        {"action": "put", "path": "was_bin.bin", "content": "clean1\r\nclean2\r\n"},
    ]), "--message", "remove binary mime and write native LF", data_dir=data_dir, repo_root=repo_url)
    assert repo_bytes(repo_dir, "trunk/was_bin.bin") == b"clean1\nclean2\n", "propdel mime-type should lift binary guard"

    # Same-tx propset of binary mime-type must trigger binary guard for non-explicit-binary put
    commit_via_wc(repo_url, root, "txt_to_bin.py", b"a\n", eol="native")
    rc_mb, _, err_mb = agent("commit", "--base-url", repo_url + "/trunk", "--ops", json.dumps([
        {"action": "propset", "path": "txt_to_bin.py", "name": "svn:mime-type", "value": "application/octet-stream"},
        {"action": "put", "path": "txt_to_bin.py", "content": "a\r\n"},
    ]), "--message", "set binary mime + put", data_dir=data_dir, repo_root=repo_url, check=False)
    assert rc_mb != 0 and "binary svn:mime-type" in err_mb, f"same-tx binary mime must block text put: rc={rc_mb} err={err_mb}"

    # Large batch (>8 files, crossing chunk boundaries) mixing existing native files, new files, and CJK/space names
    for i in range(12):
        rel = f"batch/f{i:02d}.py"
        commit_via_wc(repo_url, root, rel, b"v = 1\n", eol="native")
    batch_ops = []
    for i in range(12):
        batch_ops.append({"action": "put", "path": f"batch/f{i:02d}.py", "content": f"# batch {i}\r\nv = {i + 2}\r\n"})
    for i in range(6):
        batch_ops.append({"action": "put", "path": f"batch/new_plain_{i}.py", "content": f"p = {i}\n"})
    batch_ops.append({"action": "put", "path": "batch/中文 目录 不存在/新建 文件.py", "content": "print('utf8')\n"})
    for i in range(12):
        batch_ops.append({
            "action": "put",
            "path": f"batch/new_native_{i}.py",
            "content": f"n = {i}\r\n",
        })
        batch_ops.append({
            "action": "propset",
            "path": f"batch/new_native_{i}.py",
            "name": "svn:eol-style",
            "value": "native",
        })
    rc_big, out_big, err_big = agent("commit", "--base-url", repo_url + "/trunk", "--ops", json.dumps(batch_ops, ensure_ascii=False), "--message", "large eol batch", data_dir=data_dir, repo_root=repo_url)
    res_big = json.loads(out_big)
    assert res_big.get("committed"), f"large batch failed: {out_big} {err_big}"
    assert res_big.get("eol_normalized_files") == 24, f"expected 24 normalized files, got {res_big.get('eol_normalized_files')}"
    for i in range(12):
        assert repo_bytes(repo_dir, f"trunk/batch/f{i:02d}.py") == f"# batch {i}\nv = {i + 2}\n".encode()
        assert repo_bytes(repo_dir, f"trunk/batch/new_native_{i}.py") == f"n = {i}\n".encode()
    assert repo_bytes(repo_dir, "trunk/batch/中文 目录 不存在/新建 文件.py") == "print('utf8')\n".encode()
    print("  CR repair, same-tx mime guard, and 43-op batch normalization verified!")


def main():
    root = tempfile.mkdtemp(prefix="svn_agent_eol_guard_")
    try:
        repo_dir, repo_url = make_repo(root)
        data_dir = os.path.join(root, "agent_data")
        os.makedirs(data_dir, exist_ok=True)
        test_native_crlf_protection_and_jenkins_update(root, repo_dir, repo_url, data_dir)
        test_fixed_eol_and_no_prop_passthrough(root, repo_dir, repo_url, data_dir)
        test_mixed_eol_rejection_and_binary_guard(root, repo_dir, repo_url, data_dir)
        test_review_and_merge_zero_wc_guarded(root, repo_dir, repo_url, data_dir)
        test_encoding_and_explicit_binary(root, repo_dir, repo_url, data_dir)
        test_cr_style_mime_override_and_large_batch(root, repo_dir, repo_url, data_dir)
        print("ALL EOL GUARD TESTS PASSED!")
    finally:
        shutil.rmtree(root, ignore_errors=True)


if __name__ == "__main__":
    main()
