#!/bin/sh
# Installs or removes kua-helper and its polkit policy. Run as root.
#
#   sudo contrib/install-helper.sh [path/to/kua-helper]    install
#   sudo contrib/install-helper.sh --uninstall             remove
#
# The helper runs as root, so it must be owned by root and not writable by others.
set -eu

HELPER_DIR=/usr/libexec/kua
POLICY=/usr/share/polkit-1/actions/org.kua.helper.policy

if [ "$(id -u)" -ne 0 ]; then
    echo "Run this script as root, for example with sudo." >&2
    exit 1
fi

if [ "${1:-}" = "--uninstall" ]; then
    rm -f "$HELPER_DIR/kua-helper" "$POLICY"
    rmdir "$HELPER_DIR" 2>/dev/null || true
    echo "kua-helper removed. The log /var/log/kua is kept."
    exit 0
fi

root=$(cd "$(dirname "$0")/.." && pwd)
binary=${1:-$root/target/release/kua-helper}
if [ ! -x "$binary" ]; then
    echo "$binary not found. Build it first: cargo build --release -p kua-helper" >&2
    exit 1
fi

install -d -m 0755 -o root -g root "$HELPER_DIR"
install -m 0755 -o root -g root "$binary" "$HELPER_DIR/kua-helper"
install -m 0644 -o root -g root "$root/contrib/polkit/org.kua.helper.policy" "$POLICY"
echo "Installed $HELPER_DIR/kua-helper and the polkit policy."
