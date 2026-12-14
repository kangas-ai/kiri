#!/usr/bin/env bash
# Build the existing checkout qualification with the pin, then run it without Cargo
# as the launcher: neither rustup proxies nor the repository override select tools.
set -euo pipefail
case ${1:-} in stable|beta|nightly) channel=$1 ;; *) exit 2 ;; esac
cd "$(dirname "$0")/.."
pin=$(python3 -I -c 'import tomllib; print(tomllib.load(open("rust-toolchain.toml", "rb"))["toolchain"]["channel"])')
rustup toolchain install "$pin" --profile minimal
rustc +"$pin" -vV
cargo +"$pin" -vV

lab=$(mktemp -d)
trap 'rm -rf -- "$lab"' EXIT
cargo +"$pin" test --locked --test checkout --no-run --target-dir "$lab/target" \
    --message-format=json-render-diagnostics > "$lab/artifacts"
suite=$(jq -ser 'map(select(.reason == "compiler-artifact" and .target.name == "checkout" and .profile.test and .executable != null)) | if length == 1 then .[0].executable else error("expected one checkout suite") end' "$lab/artifacts")

bin=$(rustc +"$channel" --print sysroot)/bin
export PATH="$bin:/usr/bin:/bin" RUSTUP_TOOLCHAIN="$channel"
cargo -vV
rustc -vV
# The real build logs its selected target, Cargo artifact events and legacy path
# presence. Run the false-positive controls in the same qualification job.
for probe in unrelated_or_stale_rlib_does_not_qualify checkout_dirty_retained_and_fallback; do
    "$suite" --include-ignored --exact "$probe" --nocapture | tee "$lab/result"
    # libtest also exits zero when an exact filter no longer selects any test.
    grep -Fq 'test result: ok. 1 passed;' "$lab/result"
done
