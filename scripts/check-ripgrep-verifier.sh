#!/usr/bin/env bash
# Offline SDK gate, not ordinary CI. Arguments: local ripgrep Git repo, offline-proof
# cargo-kiri binary, new evidence directory. Never run tools from the ripgrep tree.
set -euo pipefail
[[ $# == 3 && $(uname -sm) == 'Linux aarch64' && $(id -u) != 0 ]] || {
    printf 'requires non-root Linux ARM64: %s RIPGREP_REPO OFFLINE_PROOF_BIN NEW_EVIDENCE_DIR\n' "$0" >&2; exit 2;
}
: "${KIRI_PROOF_SDK:?set independently verified mounted SDK digest}"
repo=$(realpath "$1"); kiri=$(realpath "$2"); mkdir -m 700 -- "$3"; logs=$(realpath "$3")
pin=3e85c6c148fdce38a99ceeb9d2780dc7b03b4a4f
target=aarch64-unknown-linux-gnu
umask 077
lab=$(mktemp -d /var/tmp/kiri-rg.XXXXXXXX); trap 'rm -rf -- "$lab"' EXIT
mkdir "$lab/src" "$lab/cache"
git -C "$repo" archive --format=tar "$pin" | tar -xf - -C "$lab/src"
config=$lab/src/.cargo/config.toml
printf '%s  %s\n' a6418a38fd083027020966c58864319055bdf46fcf65557a825a46873af05f44 "$config" | sha256sum --check
[[ -L $lab/src/HomebrewFormula && $(readlink "$lab/src/HomebrewFormula") == pkg/brew ]]
run() {
    local label=$1 role=$2; shift 2
    env -i KIRI_PROOF_SOURCE="$lab/src" KIRI_PROOF_CACHE="$lab/cache" KIRI_PROOF_ROLE="$role" \
        KIRI_PROOF_SDK="$KIRI_PROOF_SDK" "$kiri" test --target "$target" "$@" \
        >"$logs/$label.out" 2>"$logs/$label.err"
}
metric() {
    # Exactly one terminal record. Missing fields are not evidence of zero work.
    jq -Rse 'split("\n") | map(select(startswith("KIRI ")) | .[5:] | fromjson) |
        if length == 1 then .[0] else error("expected one KIRI record") end' "$logs/$1.err" >"$logs/$1.json"
}
suite() {
    local suite=$1 count=$2 mode label check; shift 2
    for mode in control writer reader; do
        label=$suite-$mode
        if [[ $mode == control ]]; then run "$label" writer --kiri-control "$@"; else run "$label" "$mode" "$@"; fi
        metric "$label"
        case $mode in
            control) check='.outcome == "uncached-cargo" and .compiles > 0' ;;
            writer) check='.outcome == "published" and .compiles > 0 and .launched == 1' ;;
            reader) check='.outcome == "hit" and .compiles == 0 and .probes == 0 and .launched == 1' ;;
        esac
        jq -e ".passed == true and ($check)" "$logs/$label.json" >/dev/null
        LC_ALL=C grep -E '^test [^ ]+( - should panic)? \.\.\. ok$' "$logs/$label.out" | LC_ALL=C sort >"$logs/$label.names"
        [[ $(uniq "$logs/$label.names" | wc -l) -eq $count && $(wc -l <"$logs/$label.names") -eq $count ]]
        cmp "$logs/$suite-control.names" "$logs/$label.names"
    done
    jq -se 'length == 3 and (map(.recipe) | unique | length == 1) and
        .[0].recipe != null and .[1].manifest != null and .[1].manifest == .[2].manifest' \
        "$logs/$suite-"{control,writer,reader}.json >/dev/null
}
# Only this temporary export changes. An active table must get a config refusal,
# not a successful cache hit or an ordinary Cargo error on an unrelated input.
cp "$config" "$lab/original"
printf '\n[target.%s]\nrustflags = ["--cfg", "active_config_probe"]\n' "$target" >>"$config"
if run active writer -p ignore --lib; then printf 'active config admitted\n' >&2; exit 1; fi
metric active
jq -e '.outcome == "failed" and .reason == "unsupported root Cargo config"' "$logs/active.json" >/dev/null
mv "$lab/original" "$config"
suite ignore 217 -p ignore --lib
suite integration 386 -p ripgrep --test integration
printf 'Verified 603 named tests on clean Cargo, writer and zero-compile reader; logs: %s\n' "$logs"
