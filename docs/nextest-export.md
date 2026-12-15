# Stock nextest handoff (experimental, 0.9.152)

Use the same command on the writer and reader, with a different **fresh** output pathname:

```sh
cargo kiri test --workspace --tests --no-run --kiri-nextest --kiri-out "$export_dir"
```

This selects a separate build recipe. The writer asks sandboxed Cargo for its locked, offline format-v1 package graph (`--all-features --filter-platform aarch64-unknown-linux-gnu`). Cargo's `test --no-run` still builds the ordinary default feature selection. Kiri joins each reported workspace executable to that graph by package ID, manifest, and target and requires the executable to be among that artifact's filenames. It does not enumerate tests or run nextest at build time. The graph is part of the digest-bound inventory; scope access to it like the source, not like public test statistics.

The reader needs no prebuilt Cargo target, native nextest list, archive, or inventory template. It verifies executable paths, SHA-256, sizes and modes, installs the metadata files in private staging, checks their bytes and publishes the directory by rename. Inside a **separately provisioned test sandbox**, invoke the installed binary directly; do not dispatch the consumer through `cargo`:

```sh
"$nextest_bin" nextest run \
  --cargo-metadata "$export_dir/nextest/cargo-metadata.json" \
  --binaries-metadata "$export_dir/nextest/binaries-metadata.json" \
  --workspace-remap "$matching_source" --target-dir-remap "$export_dir/target"
```

Use `list --message-format json` in place of `run` for fresh test discovery. A full list **executes** harnesses. The export contains neither test names inferred from source nor cached verdicts. The two metadata files bypass independent stock build and package-graph discovery paths. See the [0.9.152 reuse interface](https://github.com/nextest-rs/nextest/blob/26ebeda79b9ae1d008cf64ddb01984bcaa6e1239/cargo-nextest/src/reuse_build.rs), [binary-list wire types and ID rules](https://github.com/nextest-rs/nextest/blob/26ebeda79b9ae1d008cf64ddb01984bcaa6e1239/nextest-metadata/src/test_list.rs), and [how upstream interprets Cargo messages](https://github.com/nextest-rs/nextest/blob/26ebeda79b9ae1d008cf64ddb01984bcaa6e1239/nextest-runner/src/list/binary_list.rs). The supported input is `BinaryListSummary`, **not** JSON from a full list.

## What the export does not prove

`nextest/runtime-requirements.json` marks runtime closure **not verified**. The first slice supports Kiri's native Linux ARM64 GNU debug layout, library, bin, and integration harnesses and Cargo-reported supporting bins. It rejects alternate profiles/targets, Git sources, generated source directories, build scripts, proc macros and dynamic library targets rather than emitting plausible blank build-script or library metadata. It may conservatively reject inactive targets present in the full graph. The unavailable Rust libdir is intentional; a guessed sysroot would be incorrect.

The consumer must independently bind the same source revision, package working directories, data files, compatible loader/shared libraries, environment, nextest configuration and required services. In particular a NativeLink suite needs its own declared runtime files, helper processes/service dependencies and isolation policy; prove these per selected suite, including missing-input refusals. Build scripts and generated files in its dependency graph need a verified closure export before that workspace can be admitted. This feature does not start services, grant network access, install compilers, run arbitrary shell snippets, or fall back to Cargo. The example is an invocation, not a sandbox policy.

At NativeLink `f22e642`, `nativelink-store::mongo_store_test` attempted a runtime download from `fastdl.mongodb.org`. Pin and verify the MongoDB artifact and prove the offline override and any loopback/service requirements before running it networkless. Separately, upstream's native-Cargo workflow runs `pnpm run test` in `nativelink-store/tests/azurite_runner` (pnpm 11.22.0, Azurite 3.37.0); that is a distinct step, not a dependency of every nextest case. An adapter-assisted trial used nextest 0.9.152, Rust 1.97.1, SDK libstd DSOs for proc-macro tests, matching `/src` package paths, and a writable package CWD for `directory_cache_test`. None of that runtime closure is supplied or verified by this exporter. NativeLink parity remains pending.

## Linux admission gate

On the isolated non-root Linux ARM64 GNU runner with the verified read-only SDK mounted, offline locked dependencies, bubblewrap/user namespaces, Python 3.9+ and child-process strace, set `RUST_BIN` to the verified Rust bin directory, `NEXTEST_BIN` to stock cargo-nextest **0.9.152**, and `KIRI_PROOF_SDK` to the provisioned SDK digest. From the pinned checkout:

```sh
set -eu
export PATH="$RUST_BIN:/usr/bin:/bin"
work=$(mktemp -d /var/tmp/kiri-nextest.XXXXXXXX)
export CARGO_TARGET_DIR="$work/build"
"$RUST_BIN/cargo" test --locked --offline --features offline-proof --target aarch64-unknown-linux-gnu --bin cargo-kiri nextest::
"$RUST_BIN/cargo" build --locked --offline --features offline-proof --target aarch64-unknown-linux-gnu --bin cargo-kiri
KIRI_BIN="$CARGO_TARGET_DIR/aarch64-unknown-linux-gnu/debug/cargo-kiri" \
  python3 -I scripts/check-nextest-export.py "$work/evidence"
```

The first command selects five focused Rust tests. The script requires a writer publication and a zero-compile reader hit after deleting the writer export. Stock nextest must list two targets and three tests (one ignored), run two by default, run only the ignored test when requested, and return 100 with the fixture assertion message on the selected failing test. Tool traps and per-phase exec traces cover discovery and execution. A build-script fixture must be refused without publishing an export. Keep the evidence directory; a syntax check, unit pass, or successful build alone is not a stock-nextest gate pass.
