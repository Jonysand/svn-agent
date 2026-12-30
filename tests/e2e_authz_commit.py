#!/usr/bin/env python3
"""E2E tests for authz-restricted SVN repositories (parent directories unreadable/unwritable).

Starts a local isolated svnserve daemon with authz rules. Zero remote writes.
"""
import json
import os
import re
import shutil
import socket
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


class LocalSvnserve:
    def __init__(self, work_dir):
        self.work = work_dir
        work_dir = os.path.realpath(work_dir)
        self.work = work_dir
        self.repo = os.path.join(work_dir, "repo")
        self.data_dir = os.path.join(work_dir, "agent_data")
        self.root_url = self.file_url = __file_uri__(self.repo)
        subprocess.run(["svnadmin", "create", self.repo], check=True)

        seed_ops = [
            {"action": "mkdir", "path": "MainLine"},
            {"action": "put", "path": "MainLine/readme.txt", "content": "mainline v1\n"},
            {"action": "mkdir", "path": "branches"},
            {"action": "mkdir", "path": "branches/b1"},
            {"action": "put", "path": "branches/b1/a.txt", "content": "b1-a v1\n"},
            {"action": "mkdir", "path": "branches/b1/sub"},
            {"action": "mkdir", "path": "branches/b2"},
            {"action": "put", "path": "branches/b2/b.txt", "content": "b2-b v1\n"},
            {"action": "mkdir", "path": "readonly_sub"},
            {"action": "put", "path": "readonly_sub/ro.txt", "content": "ro v1\n"},
            {"action": "mkdir", "path": "deep"},
            {"action": "mkdir", "path": "deep/x"},
            {"action": "mkdir", "path": "deep/x/y"},
            {"action": "put", "path": "deep/x/y/f.txt", "content": "deep v1\n"},
            {"action": "mkdir", "path": "wc_dir"},
            {"action": "put", "path": "wc_dir/target.py", "content": "val = 1\n"},
            {"action": "put", "path": "wc_dir/dump.config", "content": "keep = 1\n"},
        ]
        self.admin_commit(self.file_url, seed_ops, "seed")

        self.authz_path = os.path.join(self.repo, "conf", "authz")
        self.set_authz(self.default_authz())

        s = socket.socket()
        s.bind(("127.0.0.1", 0))
        self.port = s.getsockname()[1]
        s.close()
        self.srv = subprocess.Popen([
            "svnserve", "-d", "--listen-host", "127.0.0.1", "--listen-port", str(self.port),
            "-r", work_dir, "--foreground",
        ], stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        for _ in range(50):
            try:
                c = socket.create_connection(("127.0.0.1", self.port), timeout=0.2)
                c.close()
                break
            except OSError:
                time.sleep(0.1)
        self.root_url = "svn://127.0.0.1:" + str(self.port) + "/repo"
        # Isolate libsvn config/auth dir so local tests NEVER write credentials into the user's
        # ~/.subversion/auth or macOS Keychain, and never read unrelated cached credentials.
        svn_cfg = os.path.join(work_dir, "svn_cfg")
        os.makedirs(os.path.join(svn_cfg, "auth"), exist_ok=True)
        with open(os.path.join(svn_cfg, "servers"), "w", encoding="utf-8") as sf:
            sf.write("[global]\nstore-passwords = no\nstore-auth-creds = no\npassword-stores =\n")
        self.svn_config_dir = svn_cfg
        self.env = dict(
            os.environ,
            SVNAGENT_SVN_USERNAME="tester",
            SVNAGENT_SVN_PASSWORD="secretpw",
            SVNAGENT_SVN_CONFIG_DIR=svn_cfg,
        )

    def default_authz(self):
        return (
            "[/]\n* =\n"
            "[/MainLine]\ntester = rw\n"
            "[/branches/b1]\ntester = rw\n"
            "[/branches/b2]\ntester = rw\n"
            "[/readonly_sub]\ntester = r\n"
            "[/deep/x/y]\ntester = rw\n"
            "[/wc_dir]\ntester = rw\n"
        )

    def set_authz(self, text):
        with open(self.authz_path, "w", encoding="utf-8", newline="\n") as f:
            f.write(text)
        with open(os.path.join(self.repo, "conf", "svnserve.conf"), "w", encoding="utf-8", newline="\n") as f:
            f.write("[general]\nanon-access = none\nauth-access = write\nauthz-db = authz\npassword-db = passwd\n")
        with open(os.path.join(self.repo, "conf", "passwd"), "w", encoding="utf-8", newline="\n") as f:
            f.write("[users]\ntester = secretpw\n")

    def stop(self):
        try:
            self.srv.terminate()
            self.srv.wait(timeout=5)
        except Exception:
            try:
                self.srv.kill()
            except Exception:
                pass

    def run_cli(self, args, use_auth=True, check=True):
        cmd = [EXE, "--compact", "--repo-root", self.root_url, "--data-dir", self.data_dir] + args
        env = self.env if use_auth else dict(os.environ, SVNAGENT_SVN_CONFIG_DIR=self.svn_config_dir, SVNAGENT_SVN_NO_AUTH_CACHE="1")
        p = subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=60, env=env)
        if check and p.returncode != 0:
            raise AssertionError("CLI failed rc=%s: %s\nstdout=%s\nstderr=%s" % (p.returncode, " ".join(args), p.stdout, p.stderr))
        out = (p.stdout or "").strip()
        try:
            val = json.loads(out) if out else {}
        except json.JSONDecodeError:
            val = {"raw": out, "stderr": p.stderr}
        if check and isinstance(val, dict) and val.get("ok") is False and "error" in val:
            raise AssertionError("Tool returned error: %s" % val)
        return p.returncode, val

    def call(self, tool, payload, check=True, use_auth=True):
        return self.run_cli(["call", tool, json.dumps(payload, ensure_ascii=False)], use_auth=use_auth, check=check)

    def admin_commit(self, base, ops, msg):
        p = subprocess.run(
            [EXE, "--compact", "--repo-root", base, "--data-dir", os.path.join(self.work, "admin_data"), "call", "commit",
             json.dumps({"base_url": base, "message": msg, "ops": ops}, ensure_ascii=False)],
            capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=60,
            env={k: v for k, v in os.environ.items() if k not in ("SVNAGENT_SVN_USERNAME", "SVNAGENT_SVN_PASSWORD")},
        )
        assert p.returncode == 0, (p.stdout, p.stderr)
        return json.loads(p.stdout or "{}")

    def admin_cat(self, url):
        p = subprocess.run(
            [EXE, "--compact", "--repo-root", self.file_url, "--data-dir", os.path.join(self.work, "admin_data"), "call", "cat",
             json.dumps({"url": url.replace(self.root_url, self.file_url)})],
            capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=60,
            env={k: v for k, v in os.environ.items() if k not in ("SVNAGENT_SVN_USERNAME", "SVNAGENT_SVN_PASSWORD")},
        )
        res = json.loads(p.stdout or "{}") if p.returncode == 0 else {}
        return res.get("content") if p.returncode == 0 else None

    def admin_last_changed_rev(self, url):
        p = subprocess.run(
            [EXE, "--compact", "--repo-root", self.file_url, "--data-dir", os.path.join(self.work, "admin_data"), "call", "info",
             json.dumps({"url": url.replace(self.root_url, self.file_url)})],
            capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=60,
            env={k: v for k, v in os.environ.items() if k not in ("SVNAGENT_SVN_USERNAME", "SVNAGENT_SVN_PASSWORD")},
        )
        res = json.loads(p.stdout or "{}") if p.returncode == 0 else {}
        return res.get("stat", {}).get("created_rev", -1)


def main():
    work = tempfile.mkdtemp(prefix="svn-authz-e2e-")
    env = LocalSvnserve(work)
    try:
        root = env.root_url

        print("[1] Sanity: tester cannot list /branches, can read /branches/b1")
        rc, _ = env.call("ls", {"url": root + "/branches"}, check=False)
        assert rc != 0, "expected /branches to be authz-forbidden"
        rc, _ = env.call("ls", {"url": root + "/branches/b1"})
        assert rc == 0

        print("[2] Direct commit across two unreadable-sibling branches with base_url=/svn root...")
        ops = [
            {"action": "put", "path": root + "/branches/b1/a.txt", "content": "b1-a v2\n"},
            {"action": "put", "path": root + "/branches/b2/b.txt", "content": "b2-b v2\n"},
        ]
        _, dry = env.call("commit", {"base_url": root, "message": "cross-branch dry run", "dry_run": True, "ops": ops})
        assert dry.get("dry_run") is True and dry.get("split_by_authz") is True and dry.get("authz_group_count") == 2, dry
        assert env.admin_cat(root + "/branches/b1/a.txt") == "b1-a v1\n"
        assert env.admin_cat(root + "/branches/b2/b.txt") == "b2-b v1\n"

        _, res = env.call("commit", {"base_url": root, "message": "cross-branch commit", "ops": ops})
        assert res.get("committed") is True and res.get("split_by_authz") is True, res
        assert len(res.get("revisions", [])) == 2, res
        assert env.admin_cat(root + "/branches/b1/a.txt") == "b1-a v2\n"
        assert env.admin_cat(root + "/branches/b2/b.txt") == "b2-b v2\n"
        print("   OK: 2 atomic branch revisions:", res["revisions"])

        print("[3] Same-branch multiple subdirs with unreadable base_url=/branches still commit in ONE atomic revision...")
        ops3 = [
            {"action": "put", "path": "b1/sub/one.txt", "content": "one\n"},
            {"action": "put", "path": "b1/a.txt", "content": "b1-a v3\n"},
            {"action": "put", "path": "b1/new_deep_dir/l2/newfile.py", "content": "print('nested mkdir')\n"},
        ]
        _, res3 = env.call("commit", {"base_url": root + "/branches", "message": "same branch one rev", "ops": ops3})
        assert res3.get("committed") is True and res3.get("split_by_authz") is False, res3
        assert isinstance(res3.get("revision"), int) and res3["revision"] > 0, res3
        assert env.admin_cat(root + "/branches/b1/sub/one.txt") == "one\n"
        assert env.admin_cat(root + "/branches/b1/a.txt") == "b1-a v3\n"
        assert env.admin_cat(root + "/branches/b1/new_deep_dir/l2/newfile.py") == "print('nested mkdir')\n"
        print("   OK: merged into single revision", res3["revision"])

        print("[4] Deep authz subtree (/deep/x unreadable, /deep/x/y readable) plus /MainLine in a single ops review...")
        review_ops = [
            {"action": "put", "path": root + "/MainLine/readme.txt", "content": "mainline v2\n"},
            {"action": "put", "path": root + "/deep/x/y/f.txt", "content": "deep v2\n"},
            {"action": "put", "path": root + "/branches/b2/b.txt", "content": "b2-b v3\n"},
        ]
        _, rc_res = env.call("review_create", {
            "kind": "ops", "base_url": root, "title": "Cross authz subtree review",
            "message": "test cross-authz commit", "ops": review_ops, "open": False,
        })
        html_file = rc_res["review_html_path"]
        rid = rc_res["review_id"]
        _, dry_r = env.call("review_dry_run", {"review_id": rid})
        assert dry_r.get("dry_run_ok") is True, dry_r
        assert env.admin_cat(root + "/MainLine/readme.txt") == "mainline v1\n"

        _, commit_r = env.call("review_commit", {"review_file": html_file, "approve_first": True, "message": "test cross-authz commit"})
        assert commit_r.get("committed") is True, commit_r
        assert env.admin_cat(root + "/MainLine/readme.txt") == "mainline v2\n"
        assert env.admin_cat(root + "/deep/x/y/f.txt") == "deep v2\n"
        assert env.admin_cat(root + "/branches/b2/b.txt") == "b2-b v3\n"
        print("   OK: single review HTML committed across 3 disjoint authorized roots, revisions:", commit_r.get("commit_result", {}).get("revisions"))

        print("[5] Real partial-commit recovery via pre-commit hook (preflight abort skips hook -> passes; group1 commits, group2 hook-rejected)...")
        p_ops = [
            {"action": "put", "path": root + "/MainLine/readme.txt", "content": "mainline v3\n"},
            {"action": "put", "path": root + "/readonly_sub/ro.txt", "content": "committed on retry\n"},
        ]
        _, p_create = env.call("review_create", {
            "kind": "ops", "base_url": root, "title": "Partial authz test",
            "message": "partial authz test commit", "ops": p_ops, "open": False,
        })
        p_html = p_create["review_html_path"]

        # Give readonly_sub write authz so preflight passes, then block actual commit of readonly_sub via pre-commit hook
        # (svnserve only runs pre-commit hook on real commit, NOT on aborted dry-run transactions).
        authz_rw = env.default_authz().replace("[/readonly_sub]\ntester = r", "[/readonly_sub]\ntester = rw")
        env.set_authz(authz_rw)
        # Create a custom target dir /blocked_by_hook so authz is rw but pre-commit hook rejects it
        env.admin_commit(env.file_url, [{"action": "mkdir", "path": "blocked_sub"}, {"action": "put", "path": "blocked_sub/b.txt", "content": "orig\n"}], "add blocked_sub")
        authz_rw2 = authz_rw + "[/blocked_sub]\ntester = rw\n"
        env.set_authz(authz_rw2)

        # Recreate review containing MainLine + blocked_sub
        _, p_create = env.call("review_create", {
            "kind": "ops", "base_url": root, "title": "Partial authz via hook test",
            "message": "partial authz hook commit",
            "ops": [
                {"action": "put", "path": root + "/MainLine/readme.txt", "content": "mainline v3\n"},
                {"action": "put", "path": root + "/blocked_sub/b.txt", "content": "committed on retry\n"},
            ],
            "open": False,
        })
        p_html = p_create["review_html_path"]
        svnlook = shutil.which("svnlook") or (
            "C:\\Program Files\\TortoiseSVN\\bin\\svnlook.exe"
            if os.path.isfile("C:\\Program Files\\TortoiseSVN\\bin\\svnlook.exe")
            else "C:\\Program Files\\Subversion\\bin\\svnlook.exe"
        )
        if os.name == "nt":
            hook_path = os.path.join(env.repo, "hooks", "pre-commit.bat")
            with open(hook_path, "w", encoding="ascii", newline="\r\n") as hf:
                hf.write(
                    "@echo off\r\n"
                    f'"{svnlook}" changed -t "%~2" "%~1" | findstr /i "blocked_sub" >nul\r\n'
                    "if %errorlevel%==0 (\r\n"
                    "  echo blocked_by_test_precommit_hook 1>&2\r\n"
                    "  exit /b 1\r\n"
                    ")\r\n"
                    "exit /b 0\r\n"
                )
        else:
            hook_path = os.path.join(env.repo, "hooks", "pre-commit")
            with open(hook_path, "w", encoding="utf-8", newline="\n") as hf:
                hf.write(
                    "#!/bin/sh\n"
                    f'"{svnlook}" changed -t "$2" "$1" | grep -qi "blocked_sub"\n'
                    "if [ $? -eq 0 ]; then\n"
                    "  echo blocked_by_test_precommit_hook 1>&2\n"
                    "  exit 1\n"
                    "fi\n"
                    "exit 0\n"
                )
            os.chmod(hook_path, 0o755)

        rc, p_err = env.call("review_commit", {"review_file": p_html, "approve_first": True}, check=False)
        assert rc != 0 or p_err.get("committed") is not True, (rc, p_err)
        err_text = json.dumps(p_err, ensure_ascii=False) + str(p_err.get("stderr", ""))
        assert env.admin_cat(root + "/MainLine/readme.txt") == "mainline v3\n", "first group should have committed: " + err_text
        assert env.admin_cat(root + "/blocked_sub/b.txt") == "orig\n", "hook-blocked group must NOT commit"

        html_after1 = open(p_html, "r", encoding="utf-8").read()
        m = re.search(r"<script[^>]*id=\"svn-agent-review-data\"[^>]*>(.*?)</script>", html_after1, re.S)
        payload_after1 = json.loads(m.group(1))
        inc_paths = [f["url"] for f in payload_after1["review"]["files"] if f.get("included", True)]
        assert inc_paths == [root + "/blocked_sub/b.txt"], (inc_paths, err_text[:600])

        # Remove pre-commit hook and retry the exact same HTML -> should commit ONLY the remaining file
        os.remove(hook_path)
        _, retry_res = env.call("review_commit", {"review_file": p_html, "approve_first": True}, check=True)
        assert retry_res.get("committed") is True, retry_res
        assert env.admin_cat(root + "/blocked_sub/b.txt") == "committed on retry\n"
        main_info = env.admin_last_changed_rev(root + "/MainLine/readme.txt")
        ro_info = env.admin_last_changed_rev(root + "/blocked_sub/b.txt")
        assert ro_info > main_info, (main_info, ro_info)
        print("   OK: partial commit retry committed only remaining file (ro r%s > nt r%s)" % (ro_info, main_info))
        env.set_authz(env.default_authz())

        print("[6] Optimistic lock conflict during preflight aborts ALL groups (zero partial writes)...")
        _, inf = env.call("info", {"url": root + "/branches/b2/b.txt"})
        cur_rev = inf["stat"]["created_rev"]
        env.admin_commit(env.file_url, [{"action": "put", "path": "branches/b2/b.txt", "content": "bumped by someone else\n"}], "bump b2")
        lock_ops = [
            {"action": "put", "path": root + "/MainLine/readme.txt", "content": "should not commit\n"},
            {"action": "put", "path": root + "/branches/b2/b.txt", "content": "stale edit\n", "base_rev": cur_rev},
        ]
        rc, lock_res = env.call("commit", {"base_url": root, "message": "should all rollback", "ops": lock_ops}, check=False)
        assert rc != 0 or lock_res.get("committed") is not True, lock_res
        assert env.admin_cat(root + "/MainLine/readme.txt") == "mainline v3\n", "MainLine must NOT be committed when sibling group conflicts"
        assert env.admin_cat(root + "/branches/b2/b.txt") == "bumped by someone else\n"
        print("   OK: preflight conflict rolled back all groups atomically (0 writes).")

        print("[7] wc_local include_files filter + local pristine baseline lookup...")
        wc_path = os.path.join(work, "wc_test")
        p_co = subprocess.run([
            "svn", "--config-dir", ISOLATED_SVN_CFG, "checkout", "--non-interactive", "--username", "tester", "--password", "secretpw",
            root + "/wc_dir", wc_path,
        ], capture_output=True, text=True, env=env.env, timeout=30)
        assert p_co.returncode == 0, p_co.stderr
        with open(os.path.join(wc_path, "target.py"), "w", encoding="utf-8", newline="\n") as f:
            f.write("val = 2\nextra = True\n")
        with open(os.path.join(wc_path, "dump.config"), "w", encoding="utf-8", newline="\n") as f:
            f.write("keep = 999  # unrelated dirty file\n")
        _, wc_rev = env.call("review_create", {
            "kind": "wc_local", "wc_path": wc_path, "include_files": ["target.py"],
            "title": "wc_local filtered review", "message": "wc local filtered commit", "open": False,
        })
        assert wc_rev["files_count"] == 1, wc_rev
        with open(wc_rev["review_json_path"], "r", encoding="utf-8") as f:
            wmeta = json.load(f)
        wf = wmeta["files"][0]
        assert wf["path"].replace("\\", "/") == "target.py", wf["path"]
        assert (wf.get("old_size") or 0) > 0 and wf.get("additions") == 2 and wf.get("deletions") == 1, wf
        _, wres = env.call("review_commit", {"review_file": wc_rev["review_html_path"], "approve_first": True})
        assert wres.get("committed") is True, wres
        assert env.admin_cat(root + "/wc_dir/target.py") == "val = 2\nextra = True\n"
        assert env.admin_cat(root + "/wc_dir/dump.config") == "keep = 1\n", "unrelated dump.config must never be committed"
        print("   OK: wc_local include_files excluded unrelated file and committed exact target.")

        print("[8] Percent-encoded URL (%7E tilde) ancestry comparison in authz planner...")
        env.admin_commit(env.file_url, [{"action": "mkdir", "path": "branches/b3~x"}, {"action": "put", "path": "branches/b3~x/f.py", "content": "v = 1\n"}], "seed b3~x")
        env.set_authz(env.default_authz() + "[/branches/b3~x]\ntester = rw\n")
        enc_base = env.root_url + "/branches/b3%7Ex"
        enc_file = enc_base + "/f.py"
        _, enc_rev = env.call("review_create", {
            "kind": "ops", "base_url": enc_base, "title": "encoded url review", "message": "encoded path commit",
            "ops": [{"action": "put", "path": enc_file, "content": "v = 2\n"}], "open": False,
        })
        _, enc_res = env.call("review_commit", {"review_file": enc_rev["review_html_path"], "approve_first": True})
        assert enc_res.get("committed") is True, enc_res
        assert env.admin_cat(env.root_url + "/branches/b3~x/f.py") == "v = 2\n"
        print("   OK: percent-encoded URL (%7E) correctly resolved readable commit root and committed.")
        print("\nALL AUTHZ COMMIT E2E TESTS PASSED!")
    finally:
        env.stop()
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    main()
