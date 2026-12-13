# Testing Kiri

You can build Kiri and run its regular tests with Cargo. You don't need a cloud account, a cache server or access to private infrastructure.

## Start here

From the repository root, using Rust 1.94.0 on Linux ARM64:

```sh
cargo test --locked --all-targets
cargo build --locked --release --bin cargo-kiri
```

These commands use the checked-in `Cargo.lock` and public crates.io packages. They test Kiri itself. They **don't** run a project through Kiri's sandbox or contact a remote cache.

## Run the local cache experiment

The [integration test](../tests/offline.rs) builds a three-crate workspace, removes the intermediate libraries from the cache and runs the tests again in a fresh process. The second run must pass with one lookup, two object reads and no compilation. Then the test changes a dependency so the assertion must fail. It also checks that Kiri rejects missing or corrupt artifacts.

**This test needs a custom Linux environment.** The repository doesn't yet include a ready-to-use SDK image or a script to build one. If you have only a checkout, stop after the regular tests above.

The [sandbox code](../src/policy.rs) currently expects:

- A non-root Linux ARM64 user who can run `/usr/bin/bwrap` (bubblewrap) with unprivileged user namespaces.
- A read-only SquashFS image mounted at `/opt/gl-hermetic/sdk` with no nested mounts. Inside it, provide Rust under `/opt/rust`, vendored crates under `/opt/vendor`, the system tools and libraries needed to compile and link, and empty `/src`, `/target`, `/tmp`, `/pilot`, `/dev` and `/proc` directories.
- An independently verified SHA-256 digest for that SDK. Kiri checks the mount layout but doesn't verify that the supplied digest belongs to the mounted image.

With that environment ready, set `KIRI_PROOF_SDK` to the verified digest and run:

```sh
cargo test --locked --features offline-proof --test offline -- --ignored --nocapture
```

`offline-proof` uses a local disk cache and synthetic build stamps. It needs no credentials. Cargo itself may still download dependencies unless you've already fetched them and pass `--offline`.

## Try a shared cache

The default binary uses the [Remote Execution API](https://github.com/bazelbuild/remote-apis) for **storage only**. You can supply your own compatible cache. You don't need execution workers, Bazel or reclient.

In addition to the sandbox above, the client expects root-owned configuration in `/etc/gl-hermetic/kiri`: `policy.json`, `ca.pem`, `client.pem` and `client.key`. Keep the private key readable only by root and the intended client role. Use separate client identities and enforce read-only access for readers on the server. Never put credentials in the checkout or SDK.

The [policy definition](../src/policy.rs) requires:

- `endpoint` (HTTPS gRPC URL), `domain` (TLS hostname), `scope` (cache instance ending in `/cargo-demand`) and `role` (`writer` or `reader`).
- `source` (absolute path to a clean, immutable source export with `Cargo.toml` and `Cargo.lock`, without `.git`, `.cargo`, `target` or symlinks), `commit` (full Git object ID), `epoch` (commit time in Unix seconds), `sdk_sha256` and `jobs` (1–64).

The policy selects the source, not your working directory. With matching source and SDK on both machines, run the following first on the writer and then on a fresh reader:

```sh
cargo kiri test --workspace --tests
```

Make sure `cargo-kiri` is on `PATH`. Compare both runs with `cargo kiri test --workspace --tests --kiri-control` on the writer. Check that the reader actually hit the cache, compiled nothing and ran the same tests with the same results. A matching exit code alone isn't enough.

See [cache and trust](cache.md) for the security model, [performance](performance.md) for timing comparisons and [results](results.md) for what has actually passed.
