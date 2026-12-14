# Kiri

**Fast Rust builds. Keep Cargo.** Kiri is an experimental build accelerator written in Rust, inspired by Chromium’s [Siso](https://chromium.googlesource.com/build/+/refs/heads/main/siso/). You can try it locally without a server or use a shared cache. Remote build execution (RBE) is optional and still in development.

In Finnish, *kiri* is the burst of speed at the end of a race.

Kiri’s goal is to reuse Rust compiler work **after the source changes**, even when Cargo starts with an empty `target/`. If you edit an application but neither of its libraries changes, the next build should be able to reuse both libraries and compile just the application. Cargo still resolves the dependencies; there’s no second set of build rules.

Kiri looks for the requested output first. If the exact test executable is cached, Kiri can fetch it without retrieving the libraries used to link it. It runs the tests again rather than caching a pass or fail.

## What you can run today

Start with [a local checkout](docs/checkout.md). Install the default client with `cargo install --locked --path . --bin cargo-kiri`. In a trusted project with its dependencies already available offline, try:

```sh
mkdir -m 700 "$HOME/kiri-private"
cargo kiri local "$HOME/kiri-private" test --verbose
```

Run the test again. For a supported dependency-free package, Cargo rechecks the retained target. Other projects may get a fresh target. This is not a shared-cache hit.

For shared storage, follow [Testing Kiri](docs/qualification.md). The following commands need a configured Linux ARM64 runner with a [pinned SDK](docs/sdk.md). The runner selects a snapshot, not your working tree:

```sh
cargo kiri check --workspace --all-targets
cargo kiri build --workspace --all-targets --kiri-out /tmp/kiri-new-output
cargo kiri test --workspace --tests
```

Use a new absolute path for the build output. By default Kiri caches the outputs of the Cargo command as a group. The [`--kiri-units` experiment](docs/planner.md) reuses individual compiler outputs on a restricted set of native library tests.

On Linux, build with `--features native-wrapper` for project-local `cargo kiri enable`, `status` and `disable`. Normal compiler calls pass through. The [sealed compiler cache](docs/qualification.md#native-compiler-cache-gate) is a separate experiment, not the default behavior of `enable`.

## What changed-revision reuse has shown

Two local fixtures compared an earlier development build with fresh-target Cargo. The counts are compiler invocations, not elapsed time:

| Edit | Fresh Cargo | Kiri | What Kiri reused |
| --- | ---: | ---: | --- |
| Change only the application’s test assertion | 3 | 1 | Both libraries. The edited test failed as intended. |
| Change a local library | 4 | 2 | The locked, vendored `itoa` registry dependency and an unchanged sibling library. |

Initial capture required extra compilation. These fixtures don’t establish general registry support or a speedup after edits. **Keep a warm Cargo target when you have one:** on unchanged source in a ten-member workspace, retained-target Cargo took 0.392 s versus 31.691 s to restore 4.84 GB locally (median command times, five runs). None of these comparisons measured remote caching or RBE.

See the [qualification results](docs/results.md) for the controls, failures and limits, the [roadmap](ROADMAP.md) for compatibility, or the [contributor guide](CONTRIBUTING.md) to report a case that rebuilds too much or reuses the wrong output.

## Explore the design

[Study one source edit](docs/learn.md): predict which libraries can be reused, compare the prediction with files from a cold Cargo build, then run the stale and fresh executables. Start with the short planner trace; the cold comparison needs Linux. Neither needs a cache server or a mounted SDK.

- [Why Kiri?](docs/why-kiri.md) — where existing tools fit and when looking up the final output saves work.
- [Architecture](docs/architecture.md) — follow a request from source snapshot to fresh test verdict.
- [Reproducible build environments](docs/sdk.md) — the SDK Kiri needs today and the plan for building your own.
- [Planner](docs/planner.md) — how Kiri identifies recipes and decides which dependencies to visit.
- [Cache and trust](docs/cache.md) — how artifacts move and who can publish executable code.
- [Engineering principles](docs/principles.md) — how we make design decisions and evaluate changes.
- [Remote execution](docs/remote-execution.md) — how execution workers fit alongside shared caching.
