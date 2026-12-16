#!/bin/sh
# Run against a *staged install*, not target/debug. No caller Cargo env or PATH.
set -eu
[ "$#" -eq 2 ] || { printf '%s\n' 'usage: check-session-frontdoors.sh /installed/bin /native/toolchain/bin' >&2; exit 1; }
bins=$(cd "$1" && pwd -P)
tools=$(cd "$2" && pwd -P)
for name in kiri cargo-kiri kiri-session-rustc; do test -x "$bins/$name"; done
for name in cargo rustc; do test -x "$tools/$name"; done
work=$(mktemp -d "${TMPDIR:-/tmp}/kiri-session-entry.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
trap 'exit 1' HUP INT TERM
mkdir -p "$work/home" "$work/project/src" "$work/project/tests" "$work/tmp"
cd "$work/project"
printf '%s\n' '[package]' 'name="entryprobe"' 'version="0.1.0"' 'edition="2021"' > Cargo.toml
: > src/lib.rs
cat > tests/check.rs <<'RUST'
#[test]
fn first_verdict() {
    // The tools directory has no adapter. Kiri must point stock Cargo at its
    // actual installed sibling, not a basename found in the checkout or PATH.
    let wrapper = std::path::Path::new(env!("RUSTC_WRAPPER"));
    assert!(wrapper.is_absolute());
    assert_eq!(wrapper, std::path::Path::new(&std::env::var_os("EXPECTED_WRAPPER").unwrap()));
}
#[test] fn second_verdict() { assert_eq!(std::fs::read_to_string("input").unwrap(), "pass"); }
#[test] fn unselected_canary() { panic!("filters lost"); }
RUST
invoke() {
    expected=$1; shift
    rc=0
    env -i HOME="$work/home" CARGO_HOME="$work/home/.cargo" TMPDIR="$work/tmp" \
        LC_ALL=C PATH="$bins:$tools:/usr/bin:/bin" CARGO_NET_OFFLINE=true EXPECTED_WRAPPER="$bins/kiri-session-rustc" \
        "$@" --offline --test check -- first_verdict second_verdict > "$work/out" 2> "$work/err" || rc=$?
    if [ "$rc" != "$expected" ]; then cat "$work/out" "$work/err" >&2; return 1; fi
    grep -Fxq 'test first_verdict ... ok' "$work/out"
    grep -Fq '1 filtered out' "$work/out"
    if [ "$rc" -eq 0 ]; then grep -Fxq 'test second_verdict ... ok' "$work/out"; else grep -Fxq 'test second_verdict ... FAILED' "$work/out"; fi
}
printf pass > input; invoke 0 "$bins/kiri" test
printf fail > input; invoke 101 "$tools/cargo" kiri test
printf pass > input; invoke 0 "$tools/cargo" kiri test
printf fail > input; invoke 101 "$bins/kiri" test
printf '%s\n' 'Both installed entries preserved two ordered filters, fresh verdicts, exit 101 and sibling wrapper path.'
