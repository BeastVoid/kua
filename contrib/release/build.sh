#!/bin/sh
# Builds the release archive and the Debian package. Runs as root in the container that make.sh starts, with the
# project in /src (read only) and the result in /out.
set -eu

export DEBIAN_FRONTEND=noninteractive
apt-get update -qq
apt-get install -y -qq --no-install-recommends \
    build-essential ca-certificates curl libfontconfig1-dev pkg-config > /dev/null
# The Rust of the distro is too old.
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs |
    sh -s -- -y --profile minimal --default-toolchain stable
. "$HOME/.cargo/env"

export CARGO_TARGET_DIR=/build CARGO_INCREMENTAL=0
cd /src
if [ -z "${KUA_SKIP_TESTS:-}" ]; then
    CARGO_PROFILE_DEV_DEBUG=0 cargo test --workspace --locked
fi
cargo build --release --locked -p kua -p kua-helper

version=$(/build/release/kua --version | cut -d ' ' -f 2)
name="KUA-$version-$(uname -m)"
dir="/tmp/$name"
# The same layout as the project, which install-helper.sh needs.
install -d "$dir/contrib/polkit"
install -m 0755 /build/release/kua /build/release/kua-helper "$dir"
install -m 0755 contrib/install-helper.sh "$dir/contrib"
install -m 0644 contrib/polkit/org.kua.helper.policy "$dir/contrib/polkit"
install -m 0644 LICENSE README.md "$dir"

# Owned by root, so that the archive has nothing of the machine that built it.
tar -C /tmp --sort=name --owner=0 --group=0 --numeric-owner -czf "/out/$name.tar.gz" "$name"

# The same programs as a Debian package, with an entry in the applications menu.
deb=/tmp/deb
install -D -m 0755 /build/release/kua "$deb/usr/bin/kua"
install -D -m 0755 /build/release/kua-helper "$deb/usr/libexec/kua/kua-helper"
install -D -m 0644 contrib/polkit/org.kua.helper.policy \
    "$deb/usr/share/polkit-1/actions/org.kua.helper.policy"
install -D -m 0644 contrib/release/deb/kua.desktop "$deb/usr/share/applications/kua.desktop"
install -D -m 0644 assets/kua.svg "$deb/usr/share/icons/hicolor/scalable/apps/kua.svg"
install -D -m 0644 LICENSE "$deb/usr/share/doc/kua/copyright"
size=$(du -sk "$deb" | cut -f 1)
install -d "$deb/DEBIAN"
sed -e "s/@VERSION@/$version/" -e "s/@ARCH@/$(dpkg --print-architecture)/" \
    -e "s/@SIZE@/$size/" contrib/release/deb/control > "$deb/DEBIAN/control"
install -m 0755 contrib/release/deb/postrm "$deb/DEBIAN/postrm"
# The default compression of Ubuntu is not known by every Debian tool.
dpkg-deb --root-owner-group -Zxz --build "$deb" "/out/$name.deb"

cd /out
for file in "$name.tar.gz" "$name.deb"; do
    sha256sum "$file" > "$file.sha256"
done
