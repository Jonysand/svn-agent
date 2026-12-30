#!/usr/bin/env python3
"""
One-click build helper for svn-agent.
On Windows: locates Visual Studio Build Tools via vswhere and sets INCLUDE/LIB/PATH.
On macOS/Linux: ensures Homebrew/MacPorts subversion prefix is discoverable, then runs cargo.
Runtime does NOT depend on Python.
"""
import os
import shutil
import subprocess
import sys

PROJ = os.path.dirname(os.path.abspath(__file__))

def find_vs_install():
    vswhere = os.path.join(os.environ.get("ProgramFiles(x86)", r"C:\Program Files (x86)"), "Microsoft Visual Studio", "Installer", "vswhere.exe")
    if os.path.isfile(vswhere):
        r = subprocess.run([vswhere, "-latest", "-products", "*", "-requires", "Microsoft.VisualStudio.Component.VC.Tools.x86.x64", "-property", "installationPath"], capture_output=True, text=True)
        p = r.stdout.strip()
        if p and os.path.isdir(p):
            return p
    for cand in [r"C:\Program Files\Microsoft Visual Studio\18\Community", r"C:\Program Files (x86)\Microsoft Visual Studio\2019\Community", r"C:\Program Files\Microsoft Visual Studio\2022\Community"]:
        if os.path.isdir(cand):
            return cand
    raise RuntimeError("MSVC toolchain not found. Install Visual Studio Build Tools with C++ workload.")

def find_kit_ver():
    kits_inc = r"C:\Program Files (x86)\Windows Kits\10\Include"
    vers = sorted(os.listdir(kits_inc))
    for v in reversed(vers):
        if os.path.isdir(os.path.join(r"C:\Program Files (x86)\Windows Kits\10\Lib", v)):
            return v
    return "10.0.19041.0"

def main():
    if sys.platform != "win32":
        env = os.environ.copy()
        extra_paths = []
        if shutil.which("brew"):
            try:
                r = subprocess.run(["brew", "--prefix", "subversion"], capture_output=True, text=True, timeout=15)
                svn_prefix = r.stdout.strip()
                if r.returncode == 0 and svn_prefix:
                    env.setdefault("SVNAGENT_SVN_PREFIX", svn_prefix)
                    extra_paths.append(os.path.join(svn_prefix, "bin"))
            except Exception:
                pass
            brew_bin = os.path.dirname(shutil.which("brew"))
            extra_paths.append(brew_bin)
        env["PATH"] = os.pathsep.join(extra_paths + [env.get("PATH", "")])
        cmd = ["cargo", "build", "--release"] + sys.argv[1:]
        print("Running:", " ".join(cmd), flush=True)
        r = subprocess.run(cmd, cwd=PROJ, env=env)
        sys.exit(r.returncode)

    vs = find_vs_install()
    msvc_root = os.path.join(vs, "VC", "Tools", "MSVC")
    msvc_ver = sorted(os.listdir(msvc_root))[-1]
    msvc_dir = os.path.join(msvc_root, msvc_ver)
    bin_dir = os.path.join(msvc_dir, "bin", "Hostx64", "x64")
    kit_ver = find_kit_ver()
    kits_root = r"C:\Program Files (x86)\Windows Kits\10"

    env = os.environ.copy()
    env["PATH"] = os.pathsep.join([bin_dir, env.get("PATH", "")])
    env["INCLUDE"] = ";".join([
        os.path.join(msvc_dir, "include"),
        os.path.join(kits_root, "Include", kit_ver, "ucrt"),
        os.path.join(kits_root, "Include", kit_ver, "um"),
        os.path.join(kits_root, "Include", kit_ver, "shared"),
    ])
    env["LIB"] = ";".join([
        os.path.join(msvc_dir, "lib", "x64"),
        os.path.join(kits_root, "Lib", kit_ver, "ucrt", "x64"),
        os.path.join(kits_root, "Lib", kit_ver, "um", "x64"),
    ])
    env["CC"] = os.path.join(bin_dir, "cl.exe")
    env["CXX"] = env["CC"]
    env["AR"] = os.path.join(bin_dir, "lib.exe")
    env["CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER"] = os.path.join(bin_dir, "link.exe")

    cmd = ["cargo", "build", "--release"] + sys.argv[1:]
    print("Running:", " ".join(cmd))
    r = subprocess.run(cmd, cwd=PROJ, env=env)
    sys.exit(r.returncode)

if __name__ == "__main__":
    main()
