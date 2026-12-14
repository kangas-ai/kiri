# Private disk targets for a trusted checkout

Use the default binary, an unprivileged user, a preinstalled native Cargo/Rust toolchain on PATH and a new, dedicated, private local directory outside the checkout. Use an absolute canonical path (no symlinks), mode 0700, on a machine and filesystem you trust. Do not share, sync or seed this directory. Do not use a runner cache or a directory from another user.

```sh
mkdir -m 700 "$HOME/kiri-private"
cargo kiri local "$HOME/kiri-private" build --release
cargo kiri local "$HOME/kiri-private" check
cargo kiri local "$HOME/kiri-private" test --verbose
```

Supported options: `--workspace`, `--all-targets`, `--lib`, `--bins`, `--tests`, `--all-features`, `--no-default-features`, `--release`, `--verbose`, `--message-format=json`. Cargo validates combinations. No configuration, wrapper or target-directory arguments. No implicit local mode on missing or broken policy, a remote miss or failed authentication. The runner policy directory, a proof role or an offline-proof binary prevents this mode, even when requested explicitly.

## What gets reused

* `local cold` creates a private target directory. `local retained` selects an existing directory, **not** a successful action. Cargo still checks its fingerprints and toolchain, decides whether to recompile and executes tests. Look for Cargo's `Fresh` with `--verbose`. There is no serialized success verdict, manifest upload, CAS export or independent reader.
* The initial partition is for one dependency-free package at the workspace root with ordinary library/binary targets under `src/`. The key hashes the canonical checkout path, Cargo and rustc version reports, current Cargo.toml, Cargo.lock and sorted names and bytes of ordinary Rust sources under `src/`. No Git index, commit, file timestamp, archive or environment dump. New and dirty Rust files count. Cargo can create/update Cargo.lock as in a normal build. A change selects a different target tree, even if its mtime was restored. This trades disk for conservative invalidation; edits don't share intermediate units. Remove unused private targets only when idle.
* `local uncached` runs the requested offline Cargo operation with a fresh target. Examples include build scripts, proc macros, dependencies, other workspace layouts, non-Rust source assets, links, large files and possible external input markers. The marker filter is conservative, not a Rust parser or proof of hermeticity. Cargo remains authoritative even if a marker isn't recognized. Successful builds retain the reported directory for the user; uncached tests/checks and failed uncached builds discard it. Nothing selects that directory for reuse. Dependencies must already be available offline. Unsupported options, unsafe caches, discovered Cargo config files and compiler overrides are refused rather than retried under different trust settings.

## Reading an uncached reason

For example, add a `build.rs` containing `fn main() {}` to an otherwise eligible dependency-free crate and run `cargo kiri local "$HOME/kiri-private" check`. Expect `KIRI local uncached reason=build-script`: Cargo discovered a build-script target, whose inputs Kiri doesn't try to predict. Even an empty build script selects a fresh target on every invocation. Keep the script if the package needs it; this message explains reuse, not a build failure.

The reason is one fixed category, not an inventory of files or environment values. `nonstandard-source`, for example, can mean a non-Rust asset under `src/`; `metadata-unavailable` means Cargo's metadata probe failed, while `identity-unavailable` covers unclassified probe errors. Read the following Cargo diagnostics for the result of the requested operation.

## Boundary

This is ordinary **host execution**, not a sandbox. Use trusted code, tooling and a stable checkout only. Kiri passes only PATH, HOME, CARGO_HOME, RUSTUP_HOME and RUSTUP_TOOLCHAIN from the host. It doesn't inventory `.git`, `.env` or credential directories. Cargo and programs it runs can still read host files, use the network or embed data into artifacts; `--offline` controls Cargo resolution, not arbitrary programs. Keep secrets out of sources, manifests, paths and build inputs. Kiri does not verify locally retained artifacts against an independent authority. Never import these results into a trusted or shared store. The separate SDK recipe does not acquire or authenticate upstream tools, mount a sandbox or supply project dependencies here.

## Qualification

In a clean unconfigured user environment with no runner policy, run from the package directory:

```sh
cargo test --locked --offline --test checkout -- --ignored --nocapture
```

Require one passing test. It exercises independent CLI invocations, actual Cargo freshness, fresh test failure despite unchanged sources, a same-mtime edit, deletion, uncached build-script failure, environment filtering, role refusal and cache ownership boundary checks. It is not a benchmark.
