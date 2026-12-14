#!/bin/sh
# Same checkout, Kiri executable, Cargo and target store. Only rustc changes.
set -eu
kiri=$1
old=$2
new=$3
lab=$(mktemp -d)
trap 'rm -rf -- "$lab"' EXIT
mkdir "$lab/project" "$lab/project/src" "$lab/bin" "$lab/home"
mkdir -m 700 "$lab/cache"
ln -s "$old/cargo" "$lab/bin/cargo"
cd "$lab/project"
printf '%s\n' '[package]' 'name = "switchprobe"' 'version = "0.1.0"' 'edition = "2021"' > Cargo.toml
printf '%s\n' 'fn main() {}' > src/main.rs
export CARGO_HOME="$lab/home"
probe() {
    export PATH="$lab/bin:$1:/usr/bin:/bin"
    cargo -V
    rustc -V
    "$kiri" local "$lab/cache" build --verbose > "$lab/log" 2>&1 || { cat "$lab/log"; exit 1; }
    grep -F "KIRI local $2 target=" "$lab/log"
    grep -F "$3 switchprobe" "$lab/log"
}
probe "$old" cold Compiling
probe "$old" retained Fresh
probe "$new" cold Compiling
probe "$new" retained Fresh
probe "$old" retained Fresh
