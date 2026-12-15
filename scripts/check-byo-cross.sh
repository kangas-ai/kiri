#!/usr/bin/env bash
# Linux half of the two-runner rehearsal. Do not execute target programs here.
set -euo pipefail
[[ $(uname -sm) == 'Linux aarch64' && $# == 2 && -x $1 && $2 == /* && ! -e $2 ]]
umask 077
fixture=$(realpath "$(dirname "$0")/../tests/fixtures/byo-cross")
kiri=$(realpath "$1")
out=$2
bin=$(rustc --print sysroot)/bin
target=x86_64-pc-windows-gnu
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
mkdir "$out" "$work"/{home,cargo,cache,missing-cache,host-tools,cli}
cp "$kiri" "$work/cli/cargo-kiri"
cp -R "$fixture" "$work/project"
cd "$work/project"
# Same direct Rust installation, offline Cargo, no runner Cargo config/overrides.
clean() { env -i HOME="$work/home" CARGO_HOME="$work/cargo" CARGO_NET_OFFLINE=true PATH="$toolpath" "$@"; }
toolpath="$bin:$work/cli:/usr/bin:/bin"
clean rustc -vV
clean x86_64-w64-mingw32-gcc --version
control() {
  clean cargo build --locked --offline --target "$target" --target-dir "$work/control-$1"
  cp "$work/control-$1/$target/debug/byo-cross.exe" "$out/cargo-$1.exe"
}
trial() {
  clean cargo kiri local --cargo-owned "$1" build --target "$target" --verbose
}
control old
trial "$work/cache" 2>&1 | tee "$work/first"
grep -Fq 'KIRI local cargo-owned cold target=' "$work/first"
# Select the *reported* directory, not the first executable found under /tmp.
targetdir=$(sed -n 's/^KIRI local cargo-owned cold target="\([^"]*\)"$/\1/p' "$work/first")
[[ $targetdir == "$work/cache/"* ]]
exe="$targetdir/$target/debug/byo-cross.exe"
cp "$exe" "$out/kiri-old.exe"
trial "$work/cache" 2>&1 | tee "$work/repeat"
grep -Fxq "KIRI local cargo-owned retained target=\"$targetdir\"" "$work/repeat"
grep -Eq '^[[:space:]]*Fresh byo-cross v0\.1\.0([[:space:]]|$)' "$work/repeat"
cmp "$exe" "$out/kiri-old.exe"
# Cargo uses mtimes for rerun-if-changed; don't backdate or reuse a coarse tick.
sleep 1
grep -Fxq 'int answer(void) { return 41; }' answer.c
printf '%s\n' 'int answer(void) { return 42; }' > answer.c
control new
trial "$work/cache" 2>&1 | tee "$work/changed"
grep -Fxq "KIRI local cargo-owned retained target=\"$targetdir\"" "$work/changed"
cp "$exe" "$out/kiri-new.exe"
# New private target; keep native tools for the host build script but remove
# cross tools from PATH. An unrelated error (or success) is not evidence.
for tool in cc as ld; do ln -s "/usr/bin/$tool" "$work/host-tools/$tool"; done
toolpath="$bin:$work/cli:$work/host-tools"
if trial "$work/missing-cache" > "$work/missing" 2>&1; then
  printf 'cross build unexpectedly succeeded without MinGW\n' >&2; exit 1
fi
grep -F 'cannot launch x86_64-w64-mingw32-gcc' "$work/missing" || { cat "$work/missing" >&2; exit 1; }
[[ -z $(find "$work/missing-cache" -type f \( -name byo-cross -o -name '*.exe' \) -print -quit) ]]
# Same runner table as the companion native-inactive oracle. Here the table
# matches the actual build target; Cargo builds but must never launch its runner.
mkdir -p "$work/wasi-project"/{src,.cargo} "$work/wasi-cache" "$work/refused-cache"
cp Cargo.toml Cargo.lock "$work/wasi-project/"
cd "$work/wasi-project"
printf '%s\n' '[target.wasm32-wasip1]' "runner='./probe-runner'" > .cargo/config.toml
cat > probe-runner <<'SH'
#!/bin/sh
: > "$HOME/runner-launched"
exit 91
SH
chmod 700 probe-runner
printf '%s\n' 'fn main() { assert_ne!(std::env::var("HOST").unwrap(), std::env::var("TARGET").unwrap()); println!("cargo:rustc-env=HOST_SCRIPT=ran"); }' > build.rs
printf '%s\n' 'fn main() { println!("{}", env!("HOST_SCRIPT")); }' > src/main.rs
toolpath="$bin:$work/cli:/usr/bin:/bin"
wasi=wasm32-wasip1
clean cargo build --locked --offline --release --target "$wasi" --target-dir "$work/wasi-control"
wasi_build() { clean cargo kiri local --cargo-owned "$work/wasi-cache" build --release --target "$wasi" --verbose; }
wasi_build 2>&1 | tee "$work/wasi-cold"
wasidir=$(sed -n 's/^KIRI local cargo-owned cold target="\([^"]*\)"$/\1/p' "$work/wasi-cold")
[[ $wasidir == "$work/wasi-cache/"* ]]
module="$wasi/release/byo-cross.wasm"
cmp "$work/wasi-control/$module" "$wasidir/$module"
[[ $(od -An -tx1 -N4 "$wasidir/$module" | tr -d ' \n') == 0061736d ]]
wasi_build 2>&1 | tee "$work/wasi-repeat"
grep -Fxq "KIRI local cargo-owned retained target=\"$wasidir\"" "$work/wasi-repeat"
grep -Eq '^[[:space:]]*Fresh byo-cross v0\.1\.0([[:space:]]|$)' "$work/wasi-repeat"
cmp "$work/wasi-control/$module" "$wasidir/$module"
for op in run test; do
  status=0
  clean cargo kiri local --cargo-owned "$work/refused-cache" "$op" --target "$wasi" > "$work/refused" 2>&1 || status=$?
  [[ $status == 1 ]]
  grep -F 'unsupported local operation or option' "$work/refused"
done
[[ ! -e $work/home/runner-launched && -z $(find "$work/refused-cache" -mindepth 1 -print -quit) ]]
cd "$out"
for exe in cargo-{old,new}.exe kiri-{old,new}.exe; do
  x86_64-w64-mingw32-objdump -f "$exe" | grep 'file format pei-x86-64'
done
sha256sum cargo-{old,new}.exe kiri-{old,new}.exe > SHA256SUMS
