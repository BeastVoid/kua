#!/bin/sh
# Installs or removes kua-helper and its polkit policy. Run as root.
#
#   sudo sh contrib/install-helper.sh [path/to/kua-helper]    install
#   sudo sh contrib/install-helper.sh --uninstall             remove
#
# Works in the project folder and in the release archive. The helper runs as root, so it
# must be owned by root and not writable by others.
set -eu

HELPER_DIR=/usr/libexec/kua
POLICY_DIR=/usr/share/polkit-1/actions
POLICY=$POLICY_DIR/org.kua.helper.policy
# The default kernel: on Debian and Arch, and on Fedora.
SETTINGS="/etc/default/grub.d/zz-kua.cfg /etc/kernel/install.d/96-kua-default.install"

if [ "$(id -u)" -ne 0 ]; then
    echo "Run this script as root, for example with sudo." >&2
    exit 1
fi

if [ "${1:-}" = "--uninstall" ]; then
    rm -f "$HELPER_DIR/kua-helper" "$POLICY"
    rmdir "$HELPER_DIR" 2>/dev/null || true
    echo "kua-helper removed. The log /var/log/kua is kept."
    for setting in $SETTINGS; do
        if [ -e "$setting" ]; then
            echo "The default kernel chosen with KUA is kept too, in $setting."
            echo "The README tells how to undo it."
        fi
    done
    exit 0
fi

root=$(cd "$(dirname "$0")/.." && pwd)
if [ -n "${1:-}" ]; then
    binary=$1
elif [ -e "$root/kua-helper" ]; then
    # The release archive.
    binary=$root/kua-helper
else
    binary=$root/target/release/kua-helper
fi
if [ ! -x "$binary" ]; then
    echo "$binary not found. Build it first: cargo build --release -p kua-helper" >&2
    exit 1
fi
if [ ! -d "$POLICY_DIR" ]; then
    echo "$POLICY_DIR not found. Install polkit first, as KUA needs pkexec." >&2
    exit 1
fi

install -d -m 0755 -o root -g root "$HELPER_DIR"
install -m 0755 -o root -g root "$binary" "$HELPER_DIR/kua-helper"
install -m 0644 -o root -g root "$root/contrib/polkit/org.kua.helper.policy" "$POLICY"
echo "Installed $HELPER_DIR/kua-helper and the polkit policy."
