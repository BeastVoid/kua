#!/bin/sh
# Tests the release archive in /out as a user would use it. Runs as root in the clean
# containers that make.sh starts.
set -eu

fail() {
    echo "FAILED: $1" >&2
    exit 1
}

export DEBIAN_FRONTEND=noninteractive
apt-get update -qq
# What the README asks for. Desktop systems have it already.
apt-get install -y -qq --no-install-recommends libfontconfig1 policykit-1 > /dev/null

cd /out
sha256sum -c KUA-*.tar.gz.sha256
tar -xzf KUA-*.tar.gz -C /tmp
cd /tmp/KUA-*

# Fails if a library, or a symbol of the glibc, is missing.
./kua --info
[ "KUA-$(./kua --version | cut -d ' ' -f 2)-$(uname -m)" = "$(basename "$PWD")" ] ||
    fail "the version is not the one of the archive"

helper=/usr/libexec/kua/kua-helper
policy=/usr/share/polkit-1/actions/org.kua.helper.policy
sh contrib/install-helper.sh
[ "$(stat -c '%U:%G %a' "$helper")" = "root:root 755" ] || fail "wrong owner or mode of the helper"
[ "$(stat -c '%U:%G %a' "$policy")" = "root:root 644" ] || fail "wrong owner or mode of the policy"

code=0
"$helper" check install bash || code=$?
[ "$code" -eq 2 ] || fail "a package that is not a kernel gave exit code $code"
# Containers use the kernel of the host, so nothing can be changed here.
code=0
"$helper" check install linux-image-6.1.0-9-amd64 || code=$?
[ "$code" -eq 4 ] || fail "a container gave exit code $code"

sh contrib/install-helper.sh --uninstall
[ ! -e "$helper" ] && [ ! -e "$policy" ] || fail "the helper was not removed"
echo "The archive works."
