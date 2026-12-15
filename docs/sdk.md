# Reproducible build environments

Kiri's SDK is the set of tools, headers and libraries a build can see. The goal is simple: **you build the SDK from a recipe you can inspect.** Keep it on your machine, rebuild it in CI or share it through infrastructure you control.

## Why `Cargo.lock` isn't enough

Imagine two machines building the same commit with the same `Cargo.lock`. A build script finds OpenSSL on both, but one machine has newer headers. The resulting programs can differ even though every Rust crate matches. A shared cache needs to tell those builds apart.

The SDK puts those native dependencies alongside `rustc`, Cargo, the Rust standard library, the linker and the Linux userspace. A project can add a native library without requiring every contributor to install it on their host.

## Build your own SDK

Follow the [local assembly recipe](sdk-build.md). Supply the tools and userspace yourself. Kiri verifies inputs and assembles the root; it does not fetch or authenticate them for you. [Locked Git sources](vendor-git.md) require separate approval in workspace mode.

## How two machines agree

The lockfile identifies the ingredients. The SDK digest identifies the environment they produced. Two independent builds from the same lockfile should yield the same digest over paths, file contents, symlink targets and build-visible metadata. If they differ, don't share cached results between them. A matching SDK is only one part of the [build identity](planner.md).

An archive checksum answers a different question: did you receive the expected archive? A SquashFS file and an OCI image can represent the same filesystem while having different checksums. Verify the downloaded format and its relationship to the environment the compiler actually sees.

## Operator-declared offline test cache (Linux ARM64 runner)

For harnesses that honor `XDG_CACHE_HOME`, an operator may extend the **final SDK image** with `pilot/kiri-test-cache-v1/`. Do this in a separate image-packaging step after base SDK assembly; never edit a mounted SDK or reuse the base pin. Use approved, non-secret inputs, not a copy of someone's cache. Record origin, upstream version, checksum/signature verification, platform and license/redistribution approval separately. Kiri supplies no MongoDB artifacts, downloader or license grant.

Use real directories (0555) and regular data (0444) or executables (0555); no links, special nodes or special permission bits. Use a clean staging filesystem without ACLs or capabilities. Pin the v1 tree independently: hash the UTF-8 compact JSON object sorted by relative path, whose values are `[decimal_permission_bits,"lowercase_file_sha256"]` (empty string for a directory). Include every descendant, not the root; no trailing newline. Pin and verify the resulting **whole image**, mount it at the usual read-only SquashFS SDK path without submounts, and provision its new `sdk_sha256` through the usual trusted channel. The tree pin supplements, never replaces, image verification.

Add `"test_cache":{"version":1,"sha256":"<64 lowercase hex digits>"}` to the operator's `policy.json` (or trusted offline-proof stamp). Omit the field for normal behavior. Kiri checks the tree before test lookup. The private `/pilot` normally masks the image directory. Only a fresh harness launch overlays the verified directory read-only at `/pilot/kiri-test-cache-v1` and gets that fixed `XDG_CACHE_HOME`. Compilation and the private home/tmp and network isolation are unchanged. Cache changes in policy cannot turn a previous verdict into a pass: a hit reuses compiled programs, not their results. `test --kiri-control` runs within Cargo's build sandbox and is refused with a declaration. This facility is not an environment override for local checkout, external consumers or stock Cargo.

### Linux gate (synthetic only)

On a qualified, unprivileged Linux ARM64 runner, with the locked dependencies already available, run:

```sh
cargo test --locked --offline --bin cargo-kiri test_cache::tests
cargo build --locked --offline --features offline-proof --bin cargo-kiri
```

For the integration gate, provision an image as above with a single 0444 `sentinel` containing exactly `synthetic\n` (one newline). To calculate its policy pin:

```sh
file_hash=$(printf 'synthetic\n' | sha256sum | cut -d' ' -f1)
printf '{"sentinel":[292,"%s"]}' "$file_hash" | sha256sum
```

Provision two root-owned offline policy files under trusted non-writable ancestors. Both use `commit` = 40 zeros, `epoch` = 1700000000, `jobs` = 3 and the v1 declaration; use the correct tree digest in `GOOD_POLICY`, 64 zeros in `BAD_POLICY`. Export their absolute paths, `KIRI_BIN` (absolute offline-proof binary) and `KIRI_PROOF_SDK` (verified image pin), then `bash scripts/check-test-cache.sh`. Require a writer and a zero-compile reader fresh pass, refusal for the incorrect pin, and a fresh reader failure on the same compilation without a declaration. The probe checks build isolation, test reads and rejected writes. Do not waive these checks on a Mac.

### Focused NativeLink trial (separate operator inputs)

1. Use the same clean NativeLink revision, locked dependencies, SDK tools and source stamp as the plain-Cargo baseline. Separately approve and verify the exact Linux ARM64 MongoDB 7.0.11 distribution; stage just the pre-seeded cache layout proven by that baseline under the v1 directory. Preserve relative names and executable bits. Do not put binaries in Kiri, its tests, source snapshot or result store. Pin both tree and image as above. If the harness needs a writable cache, stop rather than loosening the mount.
2. In an isolated proof scope, run `cargo-kiri kiri test -p nativelink-store --test mongo_store_test -- --test-threads=1` as writer, then independently as reader with the same pins. Require **17 passed, 0 failed, 1 ignored** on both, no external network, and a reader hit with zero compiles and a fresh harness launch. Record source/image/tree digests, counts, exit codes and Kiri receipts; don't infer parity from a compile or `--list`.
3. Repeat as reader with the same SDK but a wrong tree digest: require refusal and no harness verdict. Omit the declaration: require a fresh failure consistent with the missing offline seed, not a replayed pass. Do not enable DNS or populate the cache on demand.

## Sharing is optional

- **Local development:** keep the SDK on disk. No registry or cache service is necessary.
- **CI:** rebuild from the committed recipe and lockfile, or fetch a verified SDK from your own content-addressed store or OCI registry.
- **Remote execution:** a [worker](remote-execution.md) must provide the environment named by the action. If it can't verify that environment, it should decline the action rather than substitute its host toolchain.

Keep credentials out of SDKs and build processes. Review upstream sources before accepting new pins: a checksum can confirm that bytes match a lockfile, not that the software is trustworthy. The same distinction applies to [who can publish cached programs](cache.md).
