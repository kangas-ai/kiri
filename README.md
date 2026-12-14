# Kiri

Kiri is an experimental Rust build accelerator for Cargo, inspired by [Siso](https://chromium.googlesource.com/build/+/refs/heads/main/siso/README.md). Kiri grew out of experience running remote builds for Chromium. You can use it locally or connect it to a shared build cache. Kiri reuses compiled programs, never test verdicts.

In Finnish, *kiri* is the burst of speed at the end of a race.

Kiri’s goal is to reuse Rust compiler work **after the source changes**, even when Cargo starts with an empty `target/`. If you edit an application but neither of its libraries changes, the next build should be able to reuse both libraries and compile just the application. Cargo still resolves the dependencies; there’s no second set of build rules.

**[Start here: make a test fail without recompiling it](docs/learn.md).** Run a tiny library's test, create one empty file, and run it again. Look for Cargo's `Fresh` next to a failing assertion. This five-minute Linux exercise uses the default client, no cache server or SDK; allow separately for building Kiri itself.

**Platform support:** Kiri currently runs on Linux. CI tests the client on ARM64 and x86-64; the verified SDK and remote-execution trials use Linux ARM64. Native macOS and Windows are not yet supported.

**Cross-compilation:** Not yet supported through Kiri. The goal is to use the cross-toolchain you already use with Cargo, not make you configure each host–target pair twice. Building for another platform and running tests there are separate capabilities.

## Which kind of reuse am I seeing?

| If you're running… | What happens |
| --- | --- |
| [`cargo kiri local` in a trusted checkout](docs/checkout.md) | Kiri selects a private target directory. In supported packages Cargo can reuse what's there; Cargo still decides whether to compile and runs the tests. |
| [The planner trace](docs/planner.md#run-the-planner) | A test supplies cache replies and prints which files Kiri would request. Nothing is transferred. |
| `cargo kiri enable` with the Linux `native-wrapper` feature | Ordinary compiler invocations pass through to the next compiler or wrapper. Enabling it is **not** enabling the [sealed compiler cache experiment](docs/qualification.md#native-compiler-cache-gate). |
| [A configured cache reader](docs/qualification.md) | The runner selects a source snapshot and pinned SDK, not your working tree. On a final test hit it verifies and restores the requested output without compiling its dependencies, then runs the test. |

The configured client caches a Cargo command's outputs as a group by default. [`--kiri-units`](docs/planner.md#where-the-model-stops) experiments with reuse of individual compiler outputs for selected native library tests. Neither shared storage nor the local exercise requires remote execution; [execution workers](docs/remote-execution.md) are a separate experiment.

## What changed-revision reuse has shown

Two local fixtures compared an earlier development build with fresh-target Cargo. The counts are compiler invocations, not elapsed time:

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

## License

[MIT](LICENSE).
