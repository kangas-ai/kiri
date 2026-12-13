# Kiri

**Fast Rust builds. Keep Cargo.**

Kiri is a demand-driven build accelerator for Cargo, written in Rust and inspired by Chromium's [Siso](https://chromium.googlesource.com/build/+/refs/heads/main/siso/). You can try Kiri’s [local disk cache](docs/qualification.md#run-the-local-cache-experiment) without a server or an account. To share build artifacts across machines, use a cache that speaks the [Remote Execution API](https://github.com/bazelbuild/remote-apis).

**Remote build execution (RBE) is optional.** You can use a shared cache without running a single worker. Today Kiri compiles locally; [distributed compilation](docs/remote-execution.md) is in development.

Keep your `Cargo.toml` and `Cargo.lock`. There's no second set of build rules to maintain.

> **Experimental.** Kiri currently runs on isolated Linux ARM64 runners with a pinned SDK. It isn't a drop-in tool for an ordinary checkout yet. [See what's been tested.](docs/results.md)

In Finnish, *kiri* is the burst of speed at the end of a race.

## Build less. Download less.

A fresh CI runner needs to run your tests. Another machine already built the exact test executable. Why download every library used to link it?

A compiler cache asks, “Have I compiled this crate before?” Kiri starts one step earlier: “Do I need this crate at all?”

```text
            app tests  ← cache hit: fetch and run
             /     \
           left   right   ← no library downloads
```

Kiri looks up the requested output first. On a verified hit, it retrieves the executable and the files needed to run it, then runs the tests again. It doesn't restore the entire `target/` directory or reuse a previous test verdict.

On a miss, the two modes behave differently:

- **Workspace mode** lets Cargo handle the whole operation, including feature selection, build scripts, procedural macros and linking. Kiri caches the requested outputs as a group. A single edit can invalidate that group.
- **Unit mode** (`--kiri-units`) learns compiler commands from Cargo and follows dependencies only where results are missing. If `left` changes, Kiri can rebuild `left` and the test program while retrieving `right` from cache. Initial capture costs an extra compilation. This experiment currently supports native `test --lib` workspaces with pure Rust path dependencies under [specific restrictions](docs/planner.md).

## From a laptop to a build cluster

The goal is to make the same workflow useful at every scale:

- **On a laptop**, reuse work across branches and checkouts without needing an account or a server.
- **Across a team**, share verified artifacts through a remote cache without depending on a particular provider.
- **In CI**, start with an empty target directory and retrieve only what the job needs.
- **On a build cluster**, distribute compilation and pass intermediate artifacts directly between workers through shared storage.

Today, compilation runs locally. Kiri has a local disk backend for offline trials and a native [Remote Execution API](https://github.com/bazelbuild/remote-apis) client for shared storage. Remote caching doesn't require execution workers. [Distributed compilation](docs/remote-execution.md) is a design goal, not a feature of the public client.

## Correctness comes first

A cache miss costs time. A false hit can ship the wrong program. When Kiri can't establish that reuse is safe, it should decline the hit.

The [offline integration test](tests/offline.rs) leaves just three files in the cache: the final action entry, a manifest and a test executable. A fresh reader must run the test with one lookup, two object reads and zero compiler invocations. Then a separate case changes a dependency so the test **must fail**. A stale executable would incorrectly pass.

We publish [results, including failures](docs/results.md), alongside [how we measure them](docs/performance.md). A warm Cargo build with an intact `target/` is worth beating, too.

## Try Kiri

Start with [Testing Kiri](docs/qualification.md). You can build Kiri and run its regular tests with Cargo alone. Running a project through Kiri still requires a custom Linux SDK that isn’t bundled with the repo.

On a configured runner, the **runner policy selects the source snapshot**, not your current directory. Uncommitted edits in your checkout aren't picked up automatically.

```sh
cargo kiri check --workspace --all-targets
cargo kiri build --workspace --all-targets --kiri-out /tmp/kiri-new-output
cargo kiri test --workspace --tests
```

Use a new absolute path for the build destination. On a writer, add `--kiri-control` to compare with uncached Cargo in the same sandbox.

## Explore the design

- [Why Kiri?](docs/why-kiri.md) — where existing tools fit and when looking up the final output saves work.
- [Architecture](docs/architecture.md) — follow a request from source snapshot to fresh test verdict.
- [Reproducible build environments](docs/sdk.md) — the SDK Kiri needs today and the plan for building your own.
- [Planner](docs/planner.md) — how Kiri identifies recipes and decides which dependencies to visit.
- [Cache and trust](docs/cache.md) — how artifacts move and who can publish executable code.
- [Engineering principles](docs/principles.md) — how we make design decisions and evaluate changes.

## Contributing

See the [compatibility matrix and roadmap](ROADMAP.md) and [contributor guide](CONTRIBUTING.md) for setup and first steps.

A small workspace that exposes a wrong result or an unnecessary rebuild is especially useful. Include the Cargo and Kiri commands, toolchain version, cache state and what you expected to happen. For performance reports, include the plain Cargo baseline and say whether you kept `target/` between runs. Please remove private source, paths and credentials before sharing.
