"""End-to-end tests for pure-remote zero-WC `grep` and `path_pattern` semantics.

All repositories are temporary local `svnadmin create` repositories (file:// URLs).
No remote repository is modified.
"""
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


def run(cmd, **kw):
    return subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8", errors="replace", **kw)


def tool(exe, data_dir, name, args):
    p = run([exe, "call", name, json.dumps(args), "--data-dir", data_dir, "--compact"])
    out = p.stdout.strip() or p.stderr.strip()
    if p.returncode != 0:
        raise RuntimeError(f"{name} failed rc={p.returncode}: {out}")
    return json.loads(out)


def write_commit(repo_root, rel, content, msg="commit"):
    full = os.path.join(repo_root, rel)
    os.makedirs(os.path.dirname(full), exist_ok=True)
    with open(full, "w", encoding="utf-8", newline="\n") as f:
        f.write(content)
    run(["svn", "--config-dir", ISOLATED_SVN_CFG, "add", "--force", "--parents", full])
    r = run(["svn", "--config-dir", ISOLATED_SVN_CFG, "commit", repo_root, "-m", msg])
    if r.returncode != 0:
        raise RuntimeError(f"commit failed: {r.stderr}")


def main():
    tmp = tempfile.mkdtemp(prefix="svnagent_grep_e2e_")
    try:
        repo = os.path.join(tmp, "repo")
        r = run(["svnadmin", "create", repo])
        assert r.returncode == 0, r.stderr
        url = __file_uri__(repo)

        wc_co = os.path.join(tmp, "wc_co")
        r = run(["svn", "--config-dir", ISOLATED_SVN_CFG, "checkout", url, wc_co, "--quiet"])
        assert r.returncode == 0, r.stderr

        write_commit(wc_co, "mod_a/launcher.py", 'PATCH_LEVEL_DEFAULT = "low"\nalpha_call = 1\n')
        write_commit(wc_co, "mod_a/sub/stage_fetch.py", 'from mod_a import patchconfig\nlevel = patchconfig.PATCH_LEVEL_DEFAULT\n')
        write_commit(wc_co, "client/core/init_patch.py", 'from mod_a.patchconfig import PATCH_LEVEL_DEFAULT\n')
        write_commit(wc_co, "server/logic/game.py", 'PATCH_LEVEL_DEFAULT = "server_override"\n')
        write_commit(wc_co, "client/data/auto_table.py", "# auto generated table\nvalue = 1\n" + ("# filler line\n" * 2000))
        write_commit(wc_co, "Lib/third_party.py", 'PATCH_LEVEL_DEFAULT = "in_lib"\n')
        write_commit(wc_co, "BootLauncher.py", 'if True:\n    PATCH_LEVEL_DEFAULT = "boot"\n')
        write_commit(wc_co, "bin/payload.exe", 'PATCH_LEVEL_DEFAULT = "inside_fake_binary"\n')
        big_content = "big_marker_token_xyz = 1\n" + ("x = 1\n" * (3 * 1024 * 1024 // 8))
        write_commit(wc_co, "core/big_module.py", big_content, "add big module")
        write_commit(wc_co, "core/helper.py", "# big_marker_token_xyz\n", "add helper")

        exe = EXE
        assert os.path.isfile(exe), f"build first: {exe} missing"
        dd = os.path.join(tmp, "data")
        os.makedirs(dd, exist_ok=True)

        # Tainted local WC on disk covering the exact same URL: grep must NEVER read its working files.
        taint_wc = os.path.join(tmp, "taint_wc")
        r = run(["svn", "--config-dir", ISOLATED_SVN_CFG, "checkout", url, taint_wc, "--quiet"])
        assert r.returncode == 0, r.stderr
        with open(os.path.join(taint_wc, "mod_a", "launcher.py"), "w", encoding="utf-8") as f:
            f.write("SUPER_SECRET_LOCAL_UNCOMMITTED_MARKER_999 = True\nPATCH_LEVEL_DEFAULT = 'dirty_wc'\n")
        with open(os.path.join(dd, "config.json"), "w", encoding="utf-8") as f:
            json.dump({"repo_root": url, "wc_search_roots": [tmp]}, f)

        # 1) Exact reported bug pattern: anchored alternation with directory prefixes relative to target URL.
        g1 = tool(exe, dd, "grep", {
            "url": url, "pattern": r"PATCH_LEVEL_DEFAULT\s*=",
            "path_pattern": r"^(mod_a|client/core|BootLauncher)",
        })
        targets = [h["target"] for h in g1["hits"]]
        assert g1["use_local_wc"] is False
        assert g1["complete"] is True, g1
        assert any("mod_a/launcher.py" in t for t in targets), targets
        assert not any("stage_fetch.py" in t for t in targets), targets
        assert not any("client/core/init_patch.py" in t for t in targets), targets
        assert any("BootLauncher.py" in t for t in targets), targets
        assert not any("server" in t or "Lib/" in t or ".exe" in t for t in targets), targets
        texts = " ".join(h["text"] for h in g1["hits"])
        assert "SUPER_SECRET_LOCAL_UNCOMMITTED_MARKER_999" not in texts, "LEAKED LOCAL WC CONTENT"
        assert "dirty_wc" not in texts, "LEAKED DIRTY WC VALUE"
        assert 'PATCH_LEVEL_DEFAULT = "low"' in texts
        print("  [1] anchored ^(a|b/c|d) path_pattern + zero local WC leak: OK")

        # 2) Suffix pattern & root-only pattern
        g2 = tool(exe, dd, "grep", {"url": url, "pattern": "PATCH_LEVEL_DEFAULT", "path_pattern": r"launcher\.py$"})
        assert len(g2["hits"]) == 1 and g2["hits"][0]["target"].endswith("/mod_a/launcher.py"), g2
        g2b = tool(exe, dd, "grep", {"url": url, "pattern": "PATCH_LEVEL_DEFAULT", "path_pattern": r"^[^/]+\.py$"})
        assert all(h["target"].endswith("BootLauncher.py") for h in g2b["hits"]), g2b
        print("  [2] suffix / root-only path patterns: OK")

        # 3) Directory pruning efficiency
        g3 = tool(exe, dd, "grep", {"url": url, "pattern": "value = 1", "path_pattern": "^core/helper"})
        assert g3["dirs_fetched_network"] <= 2, g3
        assert g3["hit_count"] == 0, g3
        print("  [3] NFA directory pruning visits only relevant dirs: OK")

        # 4) Large file guard and transparency
        g4 = tool(exe, dd, "grep", {"url": url, "pattern": "big_marker_token_xyz", "path_pattern": "^core/"})
        assert g4["skipped_large_files"] == 1, g4
        assert g4["complete"] is False
        assert any("big_module.py" in s["target"] for s in g4["skipped_samples"])
        g4b = tool(exe, dd, "grep", {"url": url, "pattern": "big_marker_token_xyz", "path_pattern": "^core/", "max_file_size": 0})
        assert g4b["complete"] is True and g4b["hit_count"] >= 2, g4b
        print("  [4] max_file_size protection + override: OK")

        # 5) Incremental tree cache correctness after new commits
        write_commit(wc_co, "core/new_module_added_later.py", "late_token_777 = True\n", "add late file")
        write_commit(wc_co, "server/logic/game.py", "LATE_SERVER_TOKEN_888 = 1\n", "update server file")
        g5a = tool(exe, dd, "grep", {"url": url, "pattern": "late_token_777", "path_pattern": "^core/"})
        assert g5a["hit_count"] == 1, f"missed new commit in cached dir: {g5a}"
        g5b = tool(exe, dd, "grep", {"url": url, "pattern": "LATE_SERVER_TOKEN_888", "path_pattern": "^server/"})
        assert g5b["hit_count"] == 1, f"missed updated file: {g5b}"
        g5c = tool(exe, dd, "grep", {"url": url, "pattern": "server_override", "path_pattern": "^server/"})
        assert g5c["hit_count"] == 0, f"stale content returned: {g5c}"
        print("  [5] incremental tree cache stays exact after new commits: OK")

        # 6) exclude_dirs
        g6 = tool(exe, dd, "grep", {"url": url, "pattern": "PATCH_LEVEL_DEFAULT", "exclude_dirs": ["server", "Lib", "bin"]})
        assert not any("/server/" in h["target"] or "/Lib/" in h["target"] for h in g6["hits"])
        print("  [6] exclude_dirs honored: OK")

        # 7) Historical revision read
        log_v = tool(exe, dd, "log", {"url": url + "/server/logic/game.py", "limit": 5, "with_paths": False})
        revs = [e["rev"] for e in log_v]
        assert len(revs) >= 2, revs
        g_old = tool(exe, dd, "grep", {"url": url, "pattern": "server_override", "path_pattern": "^server/", "rev": revs[-1]})
        assert g_old["hit_count"] == 1, f"historical rev grep failed: {g_old}"
        print("  [7] historical revision grep: OK")

        print("ALL REMOTE GREP E2E TESTS PASSED")
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    main()
