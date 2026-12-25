#!/usr/bin/env bash
# Build rustytsc-video-test (crates/session/src/videotest.rs) as a .deb that installs beside
# rustytsc's, whose FreeRDP it uses. Needs patchelf, dpkg-deb, and what
# scripts/video-test-streams.py needs.
# Usage: scripts/video-test.sh <output directory>
set -euo pipefail
out="$(realpath -m "${1:?output directory}")"
cd "$(dirname "$0")/.."
version="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
# Named after the distro release whose libraries it needs, as rustytsc's own is.
deb_version="$version-2.$(. /etc/os-release && echo "$ID$VERSION_ID")"
export VIDEO_TEST_STREAMS="${VIDEO_TEST_STREAMS:-$out/streams}"
if [ ! -d "$VIDEO_TEST_STREAMS" ]; then
    mkdir -p "$VIDEO_TEST_STREAMS"
    python3 scripts/video-test-streams.py "$VIDEO_TEST_STREAMS"
fi
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}/video-test"
cargo build --release --locked -p rustytsc-session --features video-test
stage="$(mktemp -d)"
trap 'rm -r "$stage"' EXIT
chmod 755 "$stage"
mkdir -p "$stage/usr/bin" "$stage/DEBIAN"
install -m 755 "$CARGO_TARGET_DIR/release/rustytsc-session" "$stage/usr/bin/rustytsc-video-test"
strip "$stage/usr/bin/rustytsc-video-test"
# (FreeRDP's own library finds WinPR only if this names it too.)
patchelf --set-rpath '$ORIGIN/../lib/rustytsc' --add-needed libwinpr3.so.3 "$stage/usr/bin/rustytsc-video-test"
cat > "$stage/DEBIAN/control" <<EOF
Package: rustytsc-video-test
Version: $deb_version
Architecture: $(dpkg --print-architecture)
Maintainer: rustytsc fork <https://github.com/faptaincrunch/rustytsc>
Depends: rustytsc (>= $version), libegl1
Section: utils
Priority: optional
Description: Measures how rustytsc decodes and draws H.264 on this computer
EOF
dpkg-deb --root-owner-group --build "$stage" "$out/rustytsc-video-test_${deb_version}_$(dpkg --print-architecture).deb"
