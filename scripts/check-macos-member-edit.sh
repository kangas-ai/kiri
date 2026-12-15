#!/usr/bin/env bash
# Pass the absolute directory containing the native cargo-kiri binary.
set -euo pipefail
umask 077
[[ $(uname -sm) == 'Darwin arm64' && $1 == /* && -x $1/cargo-kiri ]]
path="$(rustc --print sysroot)/bin:$1:/usr/bin:/bin"
work=$(mktemp -d '/private/tmp/kiri member.XXXXXX')
trap 'rm -rf "$work"' EXIT
mkdir -p "$work"/{cache,home,consumer,ws/app/tests,ws/member/src}
cd "$work/ws"
run() { env -i HOME="$work/home" CARGO_HOME="$work/consumer" PATH="$path" "$@"; }
printf '%s\n' '[workspace]' 'members=["app","member"]' 'resolver="2"' > Cargo.toml
for name in app member; do
  printf '%s\n' '[package]' "name=\"$name\"" 'version="0.1.0"' 'edition="2021"' > "$name/Cargo.toml"
done
printf '%s\n' '[dependencies]' 'member={path="../member"}' >> app/Cargo.toml
printf '%s\n' 'pub const VALUE: &str = include_str!("../value");' > member/src/lib.rs
printf '%s\n' '#[test] fn matches_runtime() { assert_eq!(member::VALUE, std::fs::read_to_string("expected").unwrap()); }' > app/tests/contract.rs
printf first > member/value
printf first > app/expected
run cargo generate-lockfile --offline
check() {
  local mode=$1 rc=$2 verdict=$3 compile=$4 status=0 oracle=0
  local flags=(test -p app --test contract --verbose)
  run cargo kiri local --cargo-owned "$work/cache" "${flags[@]}" > "$work/log" 2>&1 || status=$?
  cat "$work/log"
  grep -Fq "KIRI local cargo-owned $mode target=" "$work/log"
  if [[ $compile == yes ]]; then
    for name in app member; do grep -Eq "^[[:space:]]*Compiling $name v" "$work/log"; done
  elif grep -Eq '^[[:space:]]*Compiling ' "$work/log"; then return 1; fi
  run cargo "${flags[@]}" --locked --offline --target-dir "$(mktemp -d "$work/oracle.XXXXXX")" > "$work/control" 2>&1 || oracle=$?
  cat "$work/control"
  [[ $status == "$rc" && $oracle == "$rc" ]]
  for log in log control; do grep -Fxq "test matches_runtime ... $verdict" "$work/$log"; done
}
check cold 0 ok yes
printf second > member/value
check retained 101 FAILED yes
printf second > app/expected
check retained 0 ok no
