#!/usr/bin/env python3
"""E2E test for Codex Visualize inline review delivery.

Uses a temporary local svn repository (never touches remote company SVN) and an
isolated fake CODEX_HOME directory so no real thread visualization folders are
polluted.
"""
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

PROJ = Path(__file__).resolve().parent.parent
EXE = str(PROJ / "target" / "release" / ("svn-agent.exe" if sys.platform == "win32" else "svn-agent"))

_SLUG_RE = re.compile(r"^[a-z0-9]+(?:-[a-z0-9]+)*\.html$")


def run_cli(data_dir, args, env=None, expect_ok=True):
    cmd = [EXE, "--compact", "--data-dir", str(data_dir)] + args
    stdin_data = b"def greet():\n    return 'world'\n\nprint(greet())\n" if "-" in args else None
    p = subprocess.run(cmd, input=stdin_data, capture_output=True, timeout=120, env=env)
    out = p.stdout.decode("utf-8", errors="replace").strip()
    val = json.loads(out) if out.startswith("{") or out.startswith("[") else {}
    if expect_ok and p.returncode != 0:
        raise AssertionError(f"CLI failed ({p.returncode}): {p.stderr.decode('utf-8', 'replace')}\n{out}")
    if p.returncode != 0 and not val:
        err_txt = p.stderr.decode("utf-8", errors="replace").strip()
        val = json.loads(err_txt) if err_txt.startswith("{") else {"error": err_txt}
    return p.returncode, val


def mcp_call_codex(exe, data_dir, codex_home, tool_name, arguments, thread_id):
    init = json.dumps({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "codex-mcp-client", "version": "1.0"}},
    })
    initialized = json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"})
    turn_meta = json.dumps({"thread_id": thread_id, "turn_id": "turn-0001"})
    call = json.dumps({
        "jsonrpc": "2.0", "id": 3, "method": "tools/call",
        "params": {
            "name": tool_name,
            "arguments": arguments,
            "_meta": {"x-codex-turn-metadata": turn_meta},
        },
    })
    env = os.environ.copy()
    env["CODEX_HOME"] = str(codex_home)
    for k in ("CODEX_THREAD_ID", "CODEX_SESSION_ID"):
        env.pop(k, None)
    p = subprocess.run(
        [exe, "mcp", "--data-dir", str(data_dir)],
        input=(init + "\n" + initialized + "\n" + call + "\n").encode("utf-8"),
        capture_output=True, timeout=120, env=env,
    )
    lines = [json.loads(l) for l in p.stdout.decode("utf-8").splitlines() if l.strip().startswith("{")]
    resp = [x for x in lines if x.get("id") == 3]
    assert resp, f"no MCP response for id=3: {p.stdout.decode('utf-8')[:500]} stderr={p.stderr.decode('utf-8')[:500]}"
    result = resp[0]["result"]
    if result.get("isError"):
        raise AssertionError("MCP tool returned isError: " + result["content"][0]["text"])
    return json.loads(result["content"][0]["text"])


def assert_valid_visualize_artifact(created, codex_home, expected_tid):
    vref = created.get("codex_visualize_ref")
    assert vref, f"expected codex_visualize_ref, got keys: {list(created.keys())}"
    assert vref.startswith("\ue200visualize\ue202"), f"bad visualize ref start: {vref!r}"
    assert vref.endswith("\ue201"), f"bad visualize ref end: {vref!r}"
    ref_json = json.loads(vref[len("\ue200visualize\ue202"):-len("\ue201")])
    frag_path = Path(ref_json["path"])
    assert frag_path.is_absolute()
    assert ref_json.get("mode") == "wide", f"expected wide mode: {ref_json}"
    assert _SLUG_RE.match(frag_path.name), f"invalid fragment filename: {frag_path.name}"
    assert frag_path.is_file(), f"fragment file missing: {frag_path}"
    assert ".." not in frag_path.parts
    expected_parent = codex_home / "visualizations"
    rel = frag_path.relative_to(expected_parent)
    parts = rel.parts
    assert len(parts) == 5, f"unexpected viz path depth: {rel}"
    assert parts[3] == expected_tid, f"expected thread dir {expected_tid}, got {parts[3]}"
    assert re.fullmatch(r"\d{4}", parts[0]) and re.fullmatch(r"\d{2}", parts[1]) and re.fullmatch(r"\d{2}", parts[2])

    content = frag_path.read_bytes().decode("utf-8")
    assert len(content.encode("utf-8")) < 1_000_000, f"fragment exceeds 1MB: {len(content)}"
    assert len(content.encode("utf-8")) == created["codex_visualize_bytes"]
    for forbidden in ("<!doctype", "<html", "<head", "<body"):
        assert forbidden not in content.lower(), f"fragment contains forbidden wrapper tag {forbidden}"
    assert "fetch(" not in content and "XMLHttpRequest" not in content and "<iframe" not in content.lower()
    assert 'data-role="stage"' in content and 'data-role="btn-prev-hunk"' in content and 'data-role="btn-next-hunk"' in content
    return frag_path, content


def main():
    tmp = Path(tempfile.mkdtemp(prefix="svnagent_viz_test_"))
    try:
        repo_dir = tmp / "repo"
        svn_cfg = tmp / "svn_cfg"
        svn_cfg.mkdir()
        scfg = ["--config-dir", str(svn_cfg), "--non-interactive", "--no-auth-cache"]
        subprocess.run(["svnadmin", "create", str(repo_dir)], check=True, capture_output=True)
        repo_url = repo_dir.as_uri()
        wc_dir = tmp / "wc"
        subprocess.run(["svn", "mkdir", repo_url + "/trunk", "-m", "create trunk"] + scfg, check=True, capture_output=True)
        subprocess.run(["svn", "checkout", repo_url + "/trunk", str(wc_dir)] + scfg, check=True, capture_output=True)
        (wc_dir / "demo.py").write_text("def greet():\n    return 'hello'\n\nprint(greet())\n", encoding="utf-8")
        (wc_dir / "bin.dat").write_bytes(b"\x00\x01\x02\xff\x00BINARY")
        subprocess.run(["svn", "add", str(wc_dir / "demo.py"), str(wc_dir / "bin.dat")] + scfg, check=True, capture_output=True)
        subprocess.run(
            ["svn", "commit", str(wc_dir), "-m", "init"] + scfg,
            check=True, capture_output=True,
        )

        data_dir = tmp / "data"
        codex_home = tmp / "codex_home"
        data_dir.mkdir()
        codex_home.mkdir()

        env_clean = os.environ.copy()
        for k in ("CODEX_THREAD_ID", "CODEX_SESSION_ID", "CODEX_INTERNAL_ORIGINATOR_OVERRIDE", "CODEX_VERSION", "CODEX_HOME"):
            env_clean.pop(k, None)
        env_clean["SVNAGENT_NO_OPEN"] = "1"

        print("=== [1] Non-Codex CLI context keeps pure HTML review delivery ===")
        f_url = repo_url + "/trunk/demo.py"
        _, plain = run_cli(data_dir, [
            "review", "create", "--kind", "edit", "--url", f_url,
            "--from-file", "-",
            "--message", "ticket #1234 test viz", "--no-open",
        ], env=env_clean)
        assert plain.get("review_html_path") and os.path.isfile(plain["review_html_path"])
        assert "codex_visualize_ref" not in plain, "plain non-Codex context must not return codex_visualize_ref"
        print("  Non-Codex delivery OK")

        print("=== [2] Codex MCP call with _meta thread_id returns inline visualize ref ===")
        tid = "01a2b234-51d1-73f0-a74b-8944644ac8f9"
        created = mcp_call_codex(EXE, data_dir, codex_home, "svn_review_create", {
            "kind": "ops",
            "base_url": repo_url,
            "message": "ticket #1234 multi-file review",
            "ops": [
                {"action": "put", "path": repo_url + "/trunk/demo.py", "content": "def greet():\n    return 'hello from codex'\n\nprint(greet())\n"},
                {"action": "put", "path": repo_url + "/trunk/new_helper.py", "content": "VALUE = 123\n"},
                {"action": "put", "path": repo_url + "/trunk/new_bin.dat", "content_base64": "AAEC/w=="},
            ],
        }, tid)
        frag_path, frag_text = assert_valid_visualize_artifact(created, codex_home, tid)
        assert created.get("browser_opened") is False, "Codex review must not pop external browser by default"
        assert created["codex_visualize_truncated"] is False
        assert "new_bin.dat" in frag_text
        assert "AAEC/w==" not in frag_text, "binary base64 must not be embedded in visualize fragment"
        print(f"  Visualize fragment generated: {frag_path.name} ({created['codex_visualize_bytes']} bytes), binary marked only")

        print("=== [3] svn_review_visualize tool + CLI review visualize ===")
        hp = created["review_html_path"]
        v2 = mcp_call_codex(EXE, data_dir, codex_home, "svn_review_visualize", {
            "review_file": hp, "codex_thread_id": "01a2c000-1111-7222-8333-444455556666",
        }, tid)
        frag2, _ = assert_valid_visualize_artifact(v2, codex_home, "01a2c000-1111-7222-8333-444455556666")
        assert frag2.is_file()

        env_cli_codex = dict(env_clean, CODEX_THREAD_ID=tid, CODEX_HOME=str(codex_home))
        _, cli_v = run_cli(data_dir, ["review", "visualize", "--file", hp], env=env_cli_codex)
        assert_valid_visualize_artifact(cli_v, codex_home, tid)
        assert cli_v["next_step"].find("codex_visualize_ref") != -1
        print("  MCP svn_review_visualize + CLI review visualize OK")

        print("=== [4] review_update in Codex refreshes inline visualize preview ===")
        updated = mcp_call_codex(EXE, data_dir, codex_home, "svn_review_update", {
            "review_id": created["review_id"],
            "resolved_overrides": {repo_url + "/trunk/new_helper.py": "VALUE = 999\n"},
        }, tid)
        assert updated.get("codex_visualize_ref"), f"update should return codex_visualize_ref: {list(updated.keys())}"
        frag_up, frag_up_text = assert_valid_visualize_artifact(updated, codex_home, tid)
        assert "VALUE = 999" in frag_up_text, "updated visualize fragment must contain updated content"
        print("  review_update Codex inline refresh OK")

        print("=== [5] Huge diff budget cap (< 980KB) + fingerprint gate on commit ===")
        big_old = "\n".join(f"old line {i} " + "x" * 80 for i in range(6000)) + "\n"
        big_new = "\n".join(f"new line {i} " + "y" * 80 for i in range(6000)) + "\n"
        big_local = tmp / "big_local.py"
        big_local.write_text(big_old, encoding="utf-8")
        subprocess.run(["svn", "import", str(big_local), repo_url + "/trunk/big.py", "-m", "seed big file"] + scfg, check=True, capture_output=True)
        big_c = mcp_call_codex(EXE, data_dir, codex_home, "svn_review_create", {
            "kind": "edit", "url": repo_url + "/trunk/big.py",
            "content": big_new,
            "message": "ticket #1234 big diff", "codex_thread_id": tid,
        }, tid)
        frag_big, _ = assert_valid_visualize_artifact(big_c, codex_home, tid)
        assert big_c["codex_visualize_bytes"] <= 980_000
        assert big_c["codex_visualize_truncated"] is True

        rc, err = run_cli(data_dir, ["call", "review_commit", json.dumps({
            "review_file": hp, "approve_first": True, "expected_content_sha256": "0" * 64,
        })], env=env_clean, expect_ok=False)
        assert rc != 0 and "指纹不匹配" in json.dumps(err, ensure_ascii=False), f"expected sha mismatch rejection, got rc={rc} {err}"
        print("  Budget cap & expected_content_sha256 gate OK")

        print("\nALL CODEX VISUALIZE E2E TESTS PASSED")
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    main()
