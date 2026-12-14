# Five-minute exercise: why can Cargo say `Fresh` and still fail a test?

You'll run one test twice. Between runs you'll change **no Rust code**. The second time Cargo should call the crate `Fresh`, yet the test should fail. This uses Kiri's real `local` command and the marker-file trick from its [checkout test](../tests/checkout.rs). You don't need a cache server, credentials or a mounted SDK.

## Before you start

Use a normal, non-root Linux account with the [pinned Rust toolchain](../rust-toolchain.toml), Cargo and a native linker. Use an unconfigured environment: `local` refuses Cargo configuration files, compiler overrides and machines configured as Kiri runners. It runs trusted code on your host, not in a sandbox.

From the Kiri repository root, build the default client once. The five minutes are for the exercise, not the toolchain install, dependency fetch or first build. With rustup, in the same shell:

```sh
export RUSTUP_TOOLCHAIN=$(rustup show active-toolchain | cut -d" " -f1)
repo=$(pwd -P)
cargo build --locked --bin cargo-kiri --target-dir "$repo/target"
kiri="$repo/target/debug/cargo-kiri"
```

This setup can fetch crates. Add `--offline` to `cargo build` if the locked dependencies are already available. The exercise itself uses no external crates.

## 1. Give Cargo a test with an answer that can change

Make a disposable library and a private directory for its build products. The test passes if it cannot find a file named `fail-now`.

```sh
lab=$(mktemp -d /tmp/kiri-lesson.XXXXXXXX)
mkdir -m 700 "$lab/targets"
cargo new --quiet --lib --vcs none "$lab/probe"
cd "$lab/probe"
cat > src/lib.rs <<'RS'
#[test]
fn no_marker() {
    assert!(std::fs::metadata("fail-now").is_err());
}
RS
"$kiri" local "$lab/targets" test --lib --verbose
```

Look for `KIRI local cold`, `Compiling probe` and `test no_marker ... ok`. Kiri picked a new directory; Cargo compiled the test and ran it.

**Predict the next run:** if the executable stays the same but `fail-now` exists, which of those three lines should change?

```sh
touch fail-now
"$kiri" local "$lab/targets" test --lib --verbose
```

Look for `KIRI local retained`, `Fresh probe` and **`test no_marker ... FAILED`**. The nonzero exit is the result you want. Kiri found the same target directory, Cargo decided the compiled program was up to date, and that program saw the new file when it ran. `Fresh` describes the build, not the verdict. Nothing was restored from a Kiri artifact cache.

Remove the file and run the command again: the test should pass. Then return to your checkout and discard just this lesson's files.

```sh
rm fail-now
"$kiri" local "$lab/targets" test --lib --verbose
cd "$repo"
rm -r -- "$lab"
```

If you see `local uncached` instead of `local retained`, you're not exercising the retained path. Use the small library above, not Kiri's own workspace; see [local mode's limits](checkout.md#what-gets-reused). You can stop here.

## 2. Compare the prediction with cold Cargo

**Optional: what if the source changes?** An application checks that `left + right == 7`. If `left` changes from 3 to 6 and `right` stays 4, should yesterday's executable still pass? Should today's?

On an isolated Linux system, from the repository root with the locked dependencies available, select the verified native Rust toolchain (not a directory of rustup proxies):

```sh
export RUST_BIN="$(rustc --print sysroot)/bin"
cargo test --locked --offline --test cargo_invalidation retention_matches_cold_cargo_products -- --ignored --exact --nocapture
```

Look for **one test run**, then the two `edit-left` launches. The old program prints `3:4:present:` and exits 0; the new one prints `6:4:present:` and exits 1. The enclosing test expects both. The [fixture](../tests/cargo_invalidation.rs) predicts that the script's generated text and the `right` library can be kept, then **rebuilds everything** in an empty Cargo target and compares the bytes. Identical products are reuse candidates, not hits. `present:` means the script found an empty file, which is different from finding no file.

For the other half of the decision — *if* an entry is available, which dependencies do we still need? — run the [planner trace](planner.md#run-the-planner). Its `hit` and `miss` replies are supplied by the test. Its `build` lines describe planned work, not compiler invocations.

## What would count as an actual hit?

In the [local-store experiment](qualification.md#run-the-local-cache-experiment), a writer publishes an artifact. A separate reader with no retained target looks up the current recipe, verifies the manifest and executable, and launches the test. In the [pruned-store case](../tests/offline.rs) only the final entry, manifest and executable remain: the reader must make one lookup, read two objects, compile nothing and launch once. A missing or corrupt executable must not run. This is a verified **local disk** restore, not remote execution or a speed measurement. It needs the prepared Linux ARM64 sandbox and verified SDK described in that guide.
