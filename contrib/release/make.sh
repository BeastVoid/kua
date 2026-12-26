#!/bin/sh
# Builds the release archive, and the packages for Debian and Fedora, and tests them, all in
# containers. Needs podman or docker.
#
#   sh contrib/release/make.sh [output folder]    default: target/dist
#
# With KUA_SKIP_TESTS=1 it does not run the tests of the project, only those of the release files.
#
# The release workflow runs this too, so a release can be tried out on any Linux system.
set -eu

# The oldest supported distro. A program only runs with the glibc it was built with, or
# a newer one.
BUILD_IMAGE=docker.io/library/ubuntu:22.04
TEST_IMAGES="docker.io/library/ubuntu:22.04 docker.io/library/debian:12
docker.io/library/fedora:45"

root=$(cd "$(dirname "$0")/../.." && pwd)
out=${1:-$root/target/dist}
mkdir -p "$out"
out=$(cd "$out" && pwd)

if command -v podman > /dev/null; then
    engine=podman
elif command -v docker > /dev/null; then
    engine=docker
else
    echo "Install podman or docker first." >&2
    exit 1
fi

# The labels of SELinux would make the mounted folders unreadable.
run() {
    "$engine" run --rm --security-opt label=disable "$@"
}

rm -f "$out"/KUA-*
run -e "KUA_SKIP_TESTS=${KUA_SKIP_TESTS:-}" -v "$root:/src:ro" -v "$out:/out" \
    "$BUILD_IMAGE" sh /src/contrib/release/build.sh
for image in $TEST_IMAGES; do
    echo "Testing the release in $image"
    run -v "$root/contrib/release:/scripts:ro" -v "$out:/out:ro" "$image" sh /scripts/test.sh
done
echo "Release files in $out:"
ls -l "$out"
