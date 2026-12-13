# Kiri

**A demand-driven build accelerator for Cargo.**

If your test executable is already cached, why download all the libraries used to build it?

Kiri starts with the output you asked for. On a verified hit, it retrieves the executable and the files needed to run it, then runs the tests again. It doesn't restore the entire `target/` directory or reuse a previous test verdict.

> **Experimental.** Kiri currently targets isolated Linux ARM64 runners with a pinned SDK. It isn't a drop-in accelerator for an ordinary checkout yet. Full workspace compatibility and performance are still being measured.

## How it works

A compiler cache asks, “Have I compiled this crate before?” Kiri first asks, “Do I need this crate at all?”

```text
            app tests  ← cache hit: fetch and run
             /     \
           left   right   ← no library downloads
```

On a miss, the answer depends on the execution mode:

- **Workspace mode** delegates the whole build to Cargo. Cargo handles feature selection, build scripts, procedural macros and linking. Kiri caches the requested outputs as a group. A changed input can invalidate the whole group.
- **Unit mode** (`--kiri-units`) learns compiler commands from Cargo, then walks dependencies only where a requested result is missing. If `left` changes, Kiri can rebuild `left` and the test executable while retrieving `right` from cache. This mode currently supports a narrow class of native `test --lib` workspaces with pure Rust path dependencies. Initial capture costs an extra compilation.

Kiri is written in Rust. It runs builds locally and speaks the Remote Execution API directly to a content-addressable store and action cache. No remote execution workers are required. The design takes inspiration from [Siso](https://chromium.googlesource.com/build/+/refs/heads/main/siso/).

## Documentation

- [Why Kiri?](docs/why-kiri.md) — where existing tools fit and when a final-output lookup saves work.
- [Engineering principles](docs/principles.md) — how we make design decisions and evaluate changes.
- [Architecture](docs/architecture.md) — follow a request from source snapshot to fresh test verdict.
- [Planner](docs/planner.md) — recipe identities, dependency pruning and the limits of unit replay.
- [Cache and trust](docs/cache.md) — REAPI, local storage and who can publish executable code.
- [Results](docs/results.md) — measured outcomes, failed trials and what remains unproven.
- [Performance](docs/performance.md) — read receipts and compare equivalent builds.
- [Remote execution](docs/remote-execution.md) — proposed worker protocol, not a shipped feature.

## Using Kiri

On a configured runner, Kiri is a Cargo subcommand. The runner policy selects a clean source snapshot, not the current directory.

```sh
cargo kiri check --workspace --all-targets
cargo kiri build --workspace --all-targets --kiri-out /tmp/kiri-new-output
cargo kiri test --workspace --tests
```

The build destination must be a new absolute path. Use `--kiri-control` on a writer to compare against uncached Cargo in the same sandbox.

## What counts as a cache hit?

The [offline integration test](tests/offline.rs) creates a fresh reader with only three files in its cache: the final action entry, a manifest and a test executable. It requires one lookup, two object reads, zero compiler invocations and a fresh test run. A second case changes a dependency so a passing test must fail, just as it does under Cargo.

The test uses local storage and requires no cache server or credentials. It still needs the sandbox and SDK. See [the qualification guide](docs/qualification.md) for setup, reproducible trials and current limitations.
