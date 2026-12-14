#!/bin/sh
# Independent sequential control, only inside the approved credential-free ARM64 SDK.
# From an empty private execution root: /bin/sh /.../control.sh ABS_FIXTURE_DIR NEW_ABS_EVIDENCE
set -eu
umask 077
test "$(uname -sm)" = 'Linux aarch64' && test "$(id -u)" != 0
case "$1:$2" in /*:/*) ;; *) exit 64 ;; esac
src=$(realpath "$1")
work=$(pwd -P)
test "$work" != / && test -z "$(ls -A .)"
mkdir -m 700 "$2"
evidence=$(realpath "$2")
case "$evidence/" in "$work/"*) exit 64 ;; esac
# Predefined sequence; independent of the graph planner, scheduler, and network adapter.
compile() {
    name=$1 source=$2 operands=$3 direct=$4
    cp "$src/$source.rs" lib.rs
    set -- /opt/rust/bin/rustc --sysroot=/opt/rust --edition=2021 --crate-type=rlib \
        --target=aarch64-unknown-linux-gnu -Cpanic=abort -Cdebuginfo=0 -Copt-level=1 -Cmetadata=kiri_graph_v1 "--crate-name=$name"
    if test -n "$operands"; then
        mkdir deps
        for d in $operands; do cp "$out/lib$d.rlib" deps/; done
        set -- "$@" -Ldependency=deps
    fi
    for d in $direct; do set -- "$@" --extern "$d=deps/lib$d.rlib"; done
    target="lib$name.rlib"
    if test "$name" = answer; then set -- "$@" --emit=obj; target=answer.o; fi
    env -i "$@" lib.rs -o "$target"
    mv "$target" "$out/"
    rm lib.rs
    if test -n "$operands"; then rm -r deps; fi
    sum=$(sha256sum "$out/$target")
    size=$(wc -c <"$out/$target")
    jq -nc --arg n "$name" --arg h "${sum%% *}" --argjson s "$size" '{($n):{hash:$h,size:$s}}' >>"$out/pins.ndjson"
}
for variant in base leaf; do
    out="$evidence/$variant"
    mkdir "$out"
    source=leaf
    if test "$variant" = leaf; then source=leaf_changed; fi
    compile leaf "$source" '' ''
    compile middle middle 'leaf' 'leaf'
    compile shared shared '' ''
    compile left left 'leaf middle shared' 'middle shared'
    compile right right 'shared' 'shared'
    compile answer answer 'leaf middle shared left right' 'left right'
    jq -s 'add' "$out/pins.ndjson" >"$out/pins.json"
done
jq -n --slurpfile b "$evidence/base/pins.json" --slurpfile l "$evidence/leaf/pins.json" \
    '{base:$b[0],leaf:$l[0]}' >"$evidence/graph.json"
