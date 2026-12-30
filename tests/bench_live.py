"""Live latency benchmark against any SVN repository (daemon warm vs cold CLI).
Usage:
  set SVNAGENT_BENCH_URL=https://your-svn-server/repos/project/trunk/src
  py -3 tests/bench_live.py
"""
import json
import os
import socket
import subprocess
import sys
import time

PROJ = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
EXE = os.path.join(PROJ, "target", "release", "svn-agent.exe" if os.name == "nt" else "svn-agent")
BASE = os.environ.get("SVNAGENT_BENCH_URL", "")


def default_data_dir():
    if os.environ.get("SVNAGENT_DATA_DIR"):
        return os.environ["SVNAGENT_DATA_DIR"]
    if os.name == "nt" and os.environ.get("LOCALAPPDATA"):
        return os.path.join(os.environ["LOCALAPPDATA"], "SvnCliForAgent")
    if sys.platform == "darwin":
        return os.path.join(os.path.expanduser("~"), "Library", "Application Support", "SvnCliForAgent")
    return os.path.join(os.environ.get("XDG_DATA_HOME") or os.path.join(os.path.expanduser("~"), ".local", "share"), "svn-agent")


def cli(*args):
    t0 = time.perf_counter()
    p = subprocess.run([EXE, "--data-dir", default_data_dir(), "--compact"] + list(args), capture_output=True, timeout=30)
    dt = (time.perf_counter() - t0) * 1000
    out = p.stdout.decode("utf-8", "replace").strip()
    return dt, p.returncode, out[:180]


def daemon_tool(port, tool, payload):
    s = socket.create_connection(("127.0.0.1", port), timeout=30)
    info = json.loads(open(os.path.join(default_data_dir(), "daemon.json"), encoding="utf-8").read())
    req = json.dumps({"id": 1, "token": info["token"], "method": "tool", "params": {"name": tool, "args": payload}}) + "\n"
    s.sendall(req.encode("utf-8"))
    buf = b""
    while not buf.endswith(b"\n"):
        buf += s.recv(65536)
    s.close()
    r = json.loads(buf.decode("utf-8"))
    return r.get("result", r)


def main():
    if not BASE:
        print("SKIP benchmark: set SVNAGENT_BENCH_URL to a remote SVN directory URL (e.g. https://svn.apache.org/repos/asf/subversion/trunk)")
        return
    print("=== Cold CLI ===")
    for label, args in [
        ("info", ["info", BASE]),
        ("ls", ["ls", BASE]),
        ("log -l 10", ["log", "-l", "10", BASE]),
        ("log -v -l 10", ["log", "-l", "10", "--paths", BASE]),
    ]:
        dt, rc, out = cli(*args)
        print(f"{label:12s} wall={dt:6.1f} ms rc={rc} out={out!r}")

    print("=== Warm daemon (reused keep-alive RA session) ===")
    subprocess.run([EXE, "--data-dir", default_data_dir(), "daemon", "stop"], capture_output=True, timeout=10)
    subprocess.run([EXE, "--data-dir", default_data_dir(), "daemon", "start"], capture_output=True, timeout=30)
    info_path = os.path.join(default_data_dir(), "daemon.json")
    port = json.load(open(info_path, encoding="utf-8"))["port"]
    cases = [
        ("ls root", "ls", {"url": BASE}),
        ("log -l10", "log", {"url": BASE, "limit": 10}),
        ("log -v -l10", "log", {"url": BASE, "limit": 10, "with_paths": True}),
        ("proplist", "proplist", {"url": BASE}),
    ]
    for label, tool, args in cases:
        times = []
        last = None
        for _ in range(8):
            t0 = time.perf_counter()
            last = daemon_tool(port, tool, args)
            times.append((time.perf_counter() - t0) * 1000)
        print(f"{label:14s}: min={min(times):6.1f} avg={sum(times)/len(times):6.1f} ms")
    subprocess.run([EXE, "--data-dir", default_data_dir(), "daemon", "stop"], capture_output=True, timeout=10)


if __name__ == "__main__":
    main()
