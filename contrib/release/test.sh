#!/bin/sh
# Tests the release files in /out as a user would use it. Runs as root in the clean
# containers that make.sh starts.
set -eu

fail() {
    echo "FAILED: $1" >&2
    exit 1
}

if [ -x /usr/bin/dnf5 ]; then
    package=$(echo /out/KUA-*.rpm)
    add() { dnf5 install -y -q --setopt=install_weak_deps=0 "$@" > /dev/null; }
    # There is no purge, so the log stays.
    delete() { dnf5 remove -y -q kua > /dev/null && rm -r /var/log/kua "$setting"; }
    needed="fontconfig polkit"
else
    export DEBIAN_FRONTEND=noninteractive
    apt-get update -qq
    package=$(echo /out/KUA-*.deb)
    add() { apt-get install -y -qq --no-install-recommends "$@" > /dev/null; }
    delete() { apt-get purge -y -qq --autoremove kua > /dev/null; }
    needed="libfontconfig1 policykit-1"
fi
helper=/usr/libexec/kua/kua-helper
policy=/usr/share/polkit-1/actions/org.kua.helper.policy

check_helper() {
    [ "$(stat -c '%U:%G %a' "$helper")" = "root:root 755" ] || fail "wrong owner or mode of the helper"
    [ "$(stat -c '%U:%G %a' "$policy")" = "root:root 644" ] || fail "wrong owner or mode of the policy"

    code=0
    "$helper" check install bash || code=$?
    [ "$code" -eq 2 ] || fail "a package that is not a kernel gave exit code $code"
    # Containers use the kernel of the host, so nothing can be changed here.
    code=0
    "$helper" check install linux-image-6.1.0-9-amd64 || code=$?
    [ "$code" -eq 4 ] || fail "a container gave exit code $code"
}

(cd /out && sha256sum -c KUA-*.sha256)

# The package goes first and leaves nothing, so that both tests start in a clean system.
add "$package"
kua --info
command -v pkexec > /dev/null || fail "the package did not install pkexec"
for file in /usr/share/applications/kua.desktop /usr/share/icons/hicolor/scalable/apps/kua.svg; do
    [ "$(stat -c '%U:%G %a' "$file")" = "root:root 644" ] || fail "wrong owner or mode of $file"
done
check_helper
mkdir -p /var/log/kua /etc/default/grub.d
setting=/etc/default/grub.d/zz-kua.cfg
echo "GRUB_DEFAULT=0" > "$setting"
delete
for path in "$helper" "$policy" /usr/bin/kua /var/log/kua "$setting"; do
    [ ! -e "$path" ] || fail "the package left $path"
done
echo "The package works."

# What the README asks for. Desktop systems have it already.
# shellcheck disable=SC2086
add $needed

tar -xzf /out/KUA-*.tar.gz -C /tmp
cd /tmp/KUA-*

# Fails if a library, or a symbol of the glibc, is missing.
./kua --info
[ "KUA-$(./kua --version | cut -d ' ' -f 2)-$(uname -m)" = "$(basename "$PWD")" ] ||
    fail "the version is not the one of the archive"

sh contrib/install-helper.sh
check_helper

sh contrib/install-helper.sh --uninstall
[ ! -e "$helper" ] && [ ! -e "$policy" ] || fail "the helper was not removed"
echo "The archive works."
