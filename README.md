# Kiri

**Fast Rust builds. Keep Cargo.** Kiri is an experimental build accelerator written in Rust, inspired by Chromium’s [Siso](https://chromium.googlesource.com/build/+/refs/heads/main/siso/). You can try it locally without a server or use a shared cache. Remote build execution (RBE) is optional and still in development.

In Finnish, *kiri* is the burst of speed at the end of a race.

Kiri’s goal is to reuse Rust compiler work **after the source changes**, even when Cargo starts with an empty `target/`. If you edit an application but neither of its libraries changes, the next build should be able to reuse both libraries and compile just the application. Cargo still resolves the dependencies; there’s no second set of build rules.

Kiri looks for the requested output first. If the exact test executable is cached, Kiri can fetch it without retrieving the libraries used to link it. It runs the tests again rather than caching a pass or fail.

## What you can run today

The public client compiles locally. Try the [local disk cache experiment](docs/qualification.md#run-the-local-cache-experiment) or connect to [shared REAPI storage](docs/cache.md) without running execution workers.

Start with [Testing Kiri](docs/qualification.md) to build the client and run its regular tests. Running a project through Kiri requires a configured Linux ARM64 runner and a pinned SDK that isn’t bundled. The runner policy selects a source snapshot; these commands don’t pick up uncommitted edits from your checkout:

```sh
cargo kiri check --workspace --all-targets
cargo kiri build --workspace --all-targets --kiri-out /tmp/kiri-new-output
cargo kiri test --workspace --tests
```

Use a new absolute path for the build output. By default Kiri caches the outputs of the Cargo command as a group. The public [`--kiri-units` experiment](docs/planner.md) can reuse individual compiler outputs on a miss, but is limited to native `test --lib` with pure Rust path dependencies.

**Ordinary Cargo commands work in a private prototype, not the public client.** In an isolated checkout we ran `cargo kiri enable`, then ordinary `cargo build` and `cargo test`, then `cargo kiri disable`. The wrapper passed compiler calls through unchanged. Cargo decided what to rebuild; Kiri didn’t fetch or publish artifacts in this mode.

## What changed-revision reuse has shown

Two local fixtures compared an unpublished development build with fresh-target Cargo. The counts are compiler invocations, not elapsed time:

| Edit | Fresh Cargo | Kiri | What Kiri reused |
| --- | ---: | ---: | --- |
| Change only the application’s test assertion | 3 | 1 | Both libraries. The edited test failed as intended. |
| Change a local library | 4 | 2 | The locked, vendored `itoa` registry dependency and an unchanged sibling library. |

Initial capture required extra compilation. These fixtures don’t establish general registry support or a speedup after edits. **Keep a warm Cargo target when you have one:** on unchanged source in a ten-member workspace, retained-target Cargo took 0.392 s versus 31.691 s to restore 4.84 GB locally (median command times, five runs). None of these comparisons measured remote caching or RBE.

See the [qualification results](docs/results.md) for the controls, failures and limits, the [roadmap](ROADMAP.md) for compatibility, or the [contributor guide](CONTRIBUTING.md) to report a case that rebuilds too much or reuses the wrong output.

## Explore the design

- [Why Kiri?](docs/why-kiri.md) — where existing tools fit and when looking up the final output saves work.
- [Architecture](docs/architecture.md) — follow a request from source snapshot to fresh test verdict.
- [Reproducible build environments](docs/sdk.md) — the SDK Kiri needs today and the plan for building your own.
- [Planner](docs/planner.md) — how Kiri identifies recipes and decides which dependencies to visit.
- [Cache and trust](docs/cache.md) — how artifacts move and who can publish executable code.
- [Engineering principles](docs/principles.md) — how we make design decisions and evaluate changes.
- [Remote execution](docs/remote-execution.md) — how execution workers fit alongside shared caching.
