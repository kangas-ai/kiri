# Contributing to Kiri

The most useful bug report is a small example where Cargo and Kiri disagree. If changing one line should make a test fail but a restore still passes, start there.

## Run the regular tests

Use Linux ARM64 and Rust 1.94.0 to match the [tested configuration](docs/results.md). With rustup, run these from the repository root:

```sh
rustup toolchain install 1.94.0 --profile minimal
cargo +1.94.0 fetch --locked
cargo +1.94.0 test --locked --offline --all-targets
cargo +1.94.0 test --locked --offline --all-targets --features offline-proof
```

The first two commands need network access unless the toolchain and crates are already available. These commands pin Rust and the Cargo dependencies, not your OS or linker. They don't require cache credentials. The ignored integration test needs a separate sandbox and SDK; see [Testing Kiri](docs/qualification.md).

## Report a problem

Search [existing issues](https://github.com/kschzt/kiri/issues) first. Include the revision, operating system, architecture, toolchain, sanitized commands, expected result and actual result. Say what changed between runs and whether you kept the Cargo target, local store or remote cache. For a slowdown, compare with Cargo both with and without a retained target. See [timing boundaries](docs/performance.md).

Use synthetic inputs. Don't attach raw logs, environment dumps, private source, paths or credentials. Don't publish details of an exploitable vulnerability in a public issue.

## Where to start

- Follow a final hit through [the planner tests](tests/demand.rs). What would fail if Kiri requested an unnecessary dependency?
- Compare [the local fixture](tests/offline.rs) with the [setup guide](docs/qualification.md). Report the first prerequisite that wasn't clear.
- For a behavior change, start with a failing regression and include a case that must still refuse reuse. For an optimization, count the work removed, not just elapsed time.

Kiri hasn't selected a license yet. Please start with a report or design discussion rather than submitting code until contribution terms are clear.
