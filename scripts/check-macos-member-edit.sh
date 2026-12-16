#!/usr/bin/env bash
# Pass the absolute directory containing the native cargo-kiri binary.
set -euo pipefail
umask 077
[[ $(uname -sm) == 'Darwin arm64' && $1 == /* && -x $1/cargo-kiri ]]
path="$(rustc --print sysroot)/bin:$1:/usr/bin:/bin"
work=$(mktemp -d '/private/tmp/kiri member.XXXXXX')
trap 'rm -rf "$work"' EXIT
mkdir -p "$work"/{cache,home,consumer,ws}
rustc --edition=2021 "$(dirname "$0")/native-member-edit.rs" -o "$work/probe"
cd "$work/ws"
env -i HOME="$work/home" CARGO_HOME="$work/consumer" PATH="$path" "$work/probe" "$work/cache" "$work"
