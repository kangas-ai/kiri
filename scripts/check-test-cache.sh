#!/usr/bin/env bash
# Linux ARM64 only. See docs/sdk.md for SDK contents and trusted policy variants.
set -eu
umask 077
: "${KIRI_BIN:?absolute offline-proof cargo-kiri binary}" "${KIRI_PROOF_SDK:?}" "${GOOD_POLICY:?}" "${BAD_POLICY:?}"
[ "$(uname -sm)" = 'Linux aarch64' ] && [ "$(id -u)" != 0 ] || exit 1
work=$(mktemp -d); trap 'rm -rf "$work"' EXIT
export KIRI_PROOF_SOURCE=$work/source KIRI_PROOF_CACHE=$work/store
mkdir -p "$work/source/src" "$work/store"
printf '[package]\nname="cache_probe"\nversion="0.1.0"\nedition="2021"\n' > "$work/source/Cargo.toml"
printf 'version = 3\n[[package]]\nname="cache_probe"\nversion="0.1.0"\n' > "$work/source/Cargo.lock"
cat > "$work/source/build.rs" <<'RS'
fn main() {
    assert!(std::env::var_os("XDG_CACHE_HOME").is_none());
    assert!(!std::path::Path::new("/pilot/kiri-test-cache-v1/sentinel").exists());
}
RS
cat > "$work/source/src/lib.rs" <<'RS'
#[test]
fn probe() {
    assert!(option_env!("XDG_CACHE_HOME").is_none());
    let Some(cache) = std::env::var_os("XDG_CACHE_HOME") else { panic!("no declared cache") };
    let cache = std::path::Path::new(&cache);
    assert_eq!(cache, std::path::Path::new("/pilot/kiri-test-cache-v1"));
    assert!(std::fs::read_to_string("/proc/self/mountinfo").unwrap().lines().any(|line| {
        let mut fields = line.split_whitespace().skip(4);
        fields.next() == cache.to_str() && fields.next().unwrap().split(',').any(|f| f == "ro")
    }));
    assert_eq!(std::fs::read(cache.join("sentinel")).unwrap(), b"synthetic\n");
    assert!(std::fs::write(cache.join("new"), "no").is_err());
    assert!(std::fs::write(cache.join("sentinel"), "no").is_err());
}
RS
run() { "$KIRI_BIN" kiri test --lib >"$work/log" 2>&1 || { rc=$?; return "$rc"; }; }
export KIRI_PROOF_POLICY=$GOOD_POLICY KIRI_PROOF_ROLE=writer
run; grep -F 'test probe ... ok' "$work/log"; grep -F '"outcome":"published"' "$work/log"
export KIRI_PROOF_ROLE=reader
run; grep -F 'test probe ... ok' "$work/log"; grep -F '"outcome":"hit"' "$work/log"
grep -F '"compiles":0' "$work/log"
export KIRI_PROOF_POLICY=$BAD_POLICY
if run; then exit 1; fi
grep -F 'test cache digest mismatch' "$work/log"; grep -F '"outcome":"failed"' "$work/log"; ! grep -Fq 'test probe ...' "$work/log" || exit 1
unset KIRI_PROOF_POLICY
if run; then exit 1; else [ "$?" = 101 ]; fi
grep -F 'no declared cache' "$work/log"; grep -F '"outcome":"hit"' "$work/log"
