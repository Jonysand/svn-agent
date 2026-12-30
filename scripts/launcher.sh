#!/bin/sh
# Self-updating stdio launcher for svn-agent on macOS / Linux.
# - Keeps stdout pure for MCP JSON-RPC (all download/log output goes to stderr).
# - Override install dir with SVNAGENT_INSTALL_DIR.
set -eu

PKG_VERSION="0.1.2"
PKG_SHA256="${SVNAGENT_PKG_SHA256:-}"
REPO_URL="https://github.com/Jonysand/svn-agent"

OS_NAME="$(uname -s | tr '[:upper:]' '[:lower:]')"
ARCH_NAME="$(uname -m)"
case "$ARCH_NAME" in
  arm64|aarch64) ARCH_NAME="arm64" ;;
  x86_64|amd64) ARCH_NAME="x64" ;;
esac

PLATFORM="${OS_NAME}-${ARCH_NAME}"
if [ "$OS_NAME" = "darwin" ]; then
  DEFAULT_DATA_HOME="${HOME}/Library/Application Support/SvnCliForAgent"
else
  DEFAULT_DATA_HOME="${XDG_DATA_HOME:-${HOME}/.local/share}/svn-agent"
fi

INSTALL_DIR="${SVNAGENT_INSTALL_DIR:-${DEFAULT_DATA_HOME}/bin}"
EXE="${INSTALL_DIR}/svn-agent"
VER_FILE="${INSTALL_DIR}/VERSION.txt"

CUR_VER=""
if [ -f "$VER_FILE" ]; then
  CUR_VER="$(head -n 1 "$VER_FILE" 2>/dev/null || true)"
fi

PKG_ASSET="${SVNAGENT_PKG_ASSET:-svn-agent-${PKG_VERSION}-${PLATFORM}.zip}"
PKG_URL="${SVNAGENT_PKG_URL:-${REPO_URL}/releases/download/v${PKG_VERSION}/${PKG_ASSET}}"

need_install=0
[ -x "$EXE" ] || need_install=1
[ "$CUR_VER" = "$PKG_VERSION" ] || need_install=1

if [ "$need_install" = "1" ]; then
  WORK="$(mktemp -d "${TMPDIR:-/tmp}/svn-agent-bootstrap.XXXXXX")"
  cleanup() { rm -rf "$WORK"; }
  trap cleanup EXIT INT TERM

  archive="${WORK}/${PKG_ASSET}"
  echo "[svn-agent] downloading v${PKG_VERSION} (${PLATFORM}) ..." >&2
  if ! curl -fsSL --retry 3 --connect-timeout 10 -o "$archive" "$PKG_URL"; then
    echo "[svn-agent] download failed: $PKG_URL" >&2
    echo "[svn-agent] No prebuilt package for $PLATFORM yet. Build from source instead:" >&2
    echo "[svn-agent]   brew install subversion && git clone ${REPO_URL}.git && cd svn-agent && python3 build.py" >&2
    exit 1
  fi

  if [ -n "$PKG_SHA256" ]; then
    if command -v shasum >/dev/null 2>&1; then
      ACTUAL_HASH="$(shasum -a 256 "$archive" | awk '{print $1}')"
    else
      ACTUAL_HASH="$(sha256sum "$archive" | awk '{print $1}')"
    fi
    EXPECT_LOWER="$(printf '%s' "$PKG_SHA256" | tr '[:upper:]' '[:lower:]')"
    if [ "$ACTUAL_HASH" != "$EXPECT_LOWER" ]; then
      echo "[svn-agent] SHA256 mismatch: expected $EXPECT_LOWER got $ACTUAL_HASH" >&2
      exit 1
    fi
  fi

  mkdir -p "${WORK}/unpack" "$INSTALL_DIR"
  tar -xf "$archive" -C "${WORK}/unpack"
  # Atomic binary replacement so running MCP processes holding the old inode never see SIGKILL (Code Signature Invalid).
  for item in "${WORK}/unpack"/*; do
    base="$(basename "$item")"
    if [ "$base" = "svn-agent" ]; then
      cp "$item" "${INSTALL_DIR}/.svn-agent.new.$$"
      chmod 755 "${INSTALL_DIR}/.svn-agent.new.$$"
      mv -f "${INSTALL_DIR}/.svn-agent.new.$$" "${INSTALL_DIR}/svn-agent"
    else
      cp -R "$item" "${INSTALL_DIR}/"
    fi
  done
  chmod 755 "$EXE"
  printf '%s\n' "$PKG_VERSION" > "$VER_FILE"
fi

if [ "$#" -eq 0 ]; then
  exec "$EXE" mcp
fi
exec "$EXE" "$@"
