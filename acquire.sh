#!/bin/sh
# Run from a trusted directory on a separate credential-free Graviton runner.
# $1 = absolute path to root-owned sfc source, $2 = new private scratch path,
# $3 = absolute path to Rust 1.94.0 bin (not rustup proxies).
set -eu
umask 077
test "$(uname -sm)" = 'Linux aarch64' && test "$(id -u)" != 0 || exit 64
case "$1:$2:$3" in /*:/*:/*) ;; *) exit 64 ;; esac
src=$1
out=$2
bin=$3
mkdir -m 700 "$out"
mkdir "$out/home" "$out/cargo" "$out/sfc"
cp "$src/Cargo.toml" "$out/sfc/"
cp -R "$src/src" "$src/tests" "$src/examples" "$out/sfc/"
cd /
cargo() {
    env -i HOME="$out/home" PATH="$bin:/usr/bin:/bin" CARGO_HOME="$out/cargo" \
        CARGO_TARGET_DIR="$out/target" CARGO_HTTP_TIMEOUT=60 \
        "$bin/cargo" "$@" --manifest-path "$out/sfc/Cargo.toml"
}
# No build, test, build script, or proc macro in the network acquisition phase.
if test -f "$src/Cargo.lock"; then
    cp "$src/Cargo.lock" "$out/sfc/"
else
    cargo generate-lockfile
fi
cargo fetch --locked
sha256sum "$out/sfc/Cargo.lock"
