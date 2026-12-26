#!/usr/bin/env python3
"""
Install svn-agent to %LOCALAPPDATA%\\SvnCliForAgent\\bin and optionally register MCP into Codex CLI.
Usage:
  py -3 install.py                # Install exe to user bin dir (no system changes outside user dir)
  py -3 install.py --path         # Also append install dir to user PATH (HKCU Environment)
  py -3 install.py --codex-mcp    # Also run `codex mcp add svn-agent -- <exe> mcp` (requires codex CLI in PATH)
"""
import argparse
import json
import os
import shutil
import subprocess
import sys
import winreg

PROJ = os.path.dirname(os.path.abspath(__file__))

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--path", action="store_true", help="Add install dir to user PATH")
    ap.add_argument("--codex-mcp", action="store_true", help="Register MCP server in Codex CLI")
    args = ap.parse_args()

    src = os.path.join(PROJ, "target", "release", "svn-agent.exe")
    if not os.path.isfile(src):
        subprocess.run([sys.executable, os.path.join(PROJ, "build.py")], check=True)

    install_dir = os.path.join(os.environ["LOCALAPPDATA"], "SvnCliForAgent", "bin")
    os.makedirs(install_dir, exist_ok=True)
    dst = os.path.join(install_dir, "svn-agent.exe")
    try:
        shutil.copy2(src, dst)
    except PermissionError:
        # Windows: a running exe cannot be overwritten directly, but can be renamed while in use.
        # Rename the old running exe aside, copy the new one into place, and schedule old removal on next reboot (or leave until next run).
        stale = dst + f".old.{int(__import__('time').time())}"
        try:
            os.rename(dst, stale)
            shutil.copy2(src, dst)
            print(f"Replaced running executable (old binary parked at {stale}; restart Codex/MCP to load new version)")
        except Exception as e:
            raise RuntimeError(f"Cannot replace {dst} (it is locked by a running process): {e}")
    print(f"Installed: {dst}")

    if args.path:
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

    if args.codex_mcp:
        # Also install wrapper config note and run codex mcp add
        cmd = ["codex", "mcp", "add", "svn-agent", "--", dst, "mcp"]
        r = subprocess.run(cmd, capture_output=True, text=True)
        print("codex mcp add rc=", r.returncode)
        print(r.stdout, r.stderr)
        if r.returncode != 0:
            print("You can manually add to ~/.codex/config.toml:")
            print(f'[mcp_servers.svn-agent]\ncommand = \'{dst}\'\nargs = ["mcp"]')

    # Write project-level .mcp.json so agents working inside this tool dir auto-detect it
    mcp_json = os.path.join(PROJ, ".mcp.json")
    cfg = {"mcpServers": {"svn-agent": {"type": "stdio", "command": dst, "args": ["mcp"]}}}
    with open(mcp_json, "w", encoding="utf-8") as f:
        json.dump(cfg, f, indent=2)
    print(f"Wrote project .mcp.json: {mcp_json}")

if __name__ == "__main__":
    main()
