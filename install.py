#!/usr/bin/env python3
"""
Install svn-agent and optionally register MCP into Codex CLI.
Windows install dir: %LOCALAPPDATA%\\SvnCliForAgent\\bin (override with SVNAGENT_INSTALL_DIR)
macOS install dir:   ~/Library/Application Support/SvnCliForAgent/bin (override with SVNAGENT_INSTALL_DIR)
Usage:
  py -3 install.py                # Windows: py -3 install.py / macOS: python3 install.py
  py -3 install.py --path         # Also add install dir to user PATH (HKCU on Windows, shell rc on Unix)
  py -3 install.py --codex-mcp    # Also run `codex mcp add svn-agent -- <exe> mcp` (requires codex CLI in PATH)
"""
import argparse
import json
import os
import shutil
import subprocess
import sys

PROJ = os.path.dirname(os.path.abspath(__file__))


def default_install_dir():
    custom = os.environ.get("SVNAGENT_INSTALL_DIR", "").strip()
    if custom:
        return os.path.abspath(os.path.expanduser(custom))
    if sys.platform == "win32":
        base = os.environ.get("LOCALAPPDATA") or os.path.join(os.path.expanduser("~"), "AppData", "Local")
        return os.path.join(base, "SvnCliForAgent", "bin")
    if sys.platform == "darwin":
        return os.path.join(os.path.expanduser("~"), "Library", "Application Support", "SvnCliForAgent", "bin")
    base = os.environ.get("XDG_DATA_HOME") or os.path.join(os.path.expanduser("~"), ".local", "share")
    return os.path.join(base, "svn-agent", "bin")


def add_to_unix_path(install_dir):
    shell = os.path.basename(os.environ.get("SHELL", ""))
    home = os.path.expanduser("~")
    if shell == "bash":
        rc = os.path.join(home, ".bash_profile" if sys.platform == "darwin" else ".bashrc")
    else:
        rc = os.path.join(home, ".zshrc")
    line = f'export PATH="{install_dir}:$PATH"'
    existing = ""
    if os.path.isfile(rc):
        with open(rc, "r", encoding="utf-8") as f:
            existing = f.read()
    if install_dir not in existing:
        with open(rc, "a", encoding="utf-8") as f:
            if existing and not existing.endswith("\n"):
                f.write("\n")
            f.write(f"\n# Added by svn-agent install.py\n{line}\n")
        print(f"Added to PATH in {rc} (restart shell or `source {rc}` to take effect)")
    else:
        print(f"Install dir already present in {rc}")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--path", action="store_true", help="Add install dir to user PATH")
    ap.add_argument("--codex-mcp", action="store_true", help="Register MCP server in Codex CLI")
    args = ap.parse_args()

    exe_name = "svn-agent.exe" if sys.platform == "win32" else "svn-agent"
    src = os.path.join(PROJ, "target", "release", exe_name)
    if not os.path.isfile(src):
        subprocess.run([sys.executable, os.path.join(PROJ, "build.py")], check=True)

    install_dir = default_install_dir()
    os.makedirs(install_dir, exist_ok=True)
    dst = os.path.join(install_dir, exe_name)
    # Atomic replacement via temp file in the same directory + os.replace:
    # On macOS, overwriting an executable's inode while an MCP/daemon process has it mapped
    # invalidates its code signature and makes every new exec of that inode die with SIGKILL (137).
    # Renaming a fresh inode over dst leaves running processes on the old inode untouched.
    import tempfile
    fd, tmp_path = tempfile.mkstemp(prefix=".svn-agent-install-", dir=install_dir)
    os.close(fd)
    try:
        shutil.copy2(src, tmp_path)
        if sys.platform != "win32":
            os.chmod(tmp_path, 0o755)
        os.replace(tmp_path, dst)
    except OSError:
        try:
            if os.path.exists(tmp_path):
                os.unlink(tmp_path)
        except OSError:
            pass
        stale = dst + f".old.{int(__import__('time').time())}"
        try:
            os.rename(dst, stale)
            shutil.copy2(src, dst)
            print(f"Replaced running executable (old binary parked at {stale}; restart Codex/MCP to load new version)")
        except Exception as e:
            raise RuntimeError(f"Cannot replace {dst} (it is locked by a running process): {e}")
    except Exception:
        try:
            if os.path.exists(tmp_path):
                os.unlink(tmp_path)
        except OSError:
            pass
        raise
    print(f"Installed: {dst}")

    if args.path:
        if sys.platform == "win32":
            import winreg
            with winreg.OpenKey(winreg.HKEY_CURRENT_USER, r"Environment", 0, winreg.KEY_READ | winreg.KEY_SET_VALUE) as key:
                try:
                    cur, vtype = winreg.QueryValueEx(key, "Path")
                except FileNotFoundError:
                    cur, vtype = "", winreg.REG_EXPAND_SZ
                parts = [p for p in cur.split(";") if p]
                if not any(p.lower() == install_dir.lower() for p in parts):
                    parts.append(install_dir)
                    winreg.SetValueEx(key, "Path", 0, winreg.REG_EXPAND_SZ, ";".join(parts) + ";")
                    print(f"Added to user PATH: {install_dir} (restart shell to take effect)")
        else:
            add_to_unix_path(install_dir)

    if args.codex_mcp:
        codex_bin = shutil.which("codex")
        if not codex_bin:
            common = os.path.join(os.path.expanduser("~"), ".local", "bin", "codex")
            codex_bin = common if os.path.isfile(common) else None
        ok = False
        if codex_bin:
            cmd = [codex_bin, "mcp", "add", "svn-agent", "--", dst, "mcp"]
            r = subprocess.run(cmd, capture_output=True, text=True)
            print("codex mcp add rc=", r.returncode)
            print(r.stdout, r.stderr)
            ok = r.returncode == 0
        if not ok:
            print("You can manually add to ~/.codex/config.toml:")
            print(f"[mcp_servers.svn-agent]\ncommand = '{dst}'\nargs = ['mcp']")

    # Write project-level .mcp.json so agents working inside this tool dir auto-detect it
    mcp_json = os.path.join(PROJ, ".mcp.json")
    cfg = {"mcpServers": {"svn-agent": {"type": "stdio", "command": dst, "args": ["mcp"]}}}
    with open(mcp_json, "w", encoding="utf-8") as f:
        json.dump(cfg, f, indent=2)
    print(f"Wrote project .mcp.json: {mcp_json}")

if __name__ == "__main__":
    main()
