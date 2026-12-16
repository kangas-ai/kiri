# Kiri

Kiri is a Cargo subcommand that lets you reuse Rust build outputs through the [Remote Execution API (REAPI)](https://github.com/bazelbuild/remote-apis). Cargo still resolves your dependencies; there’s no second set of build rules.

Inspired by Chromium’s [Siso](https://chromium.googlesource.com/build/+/refs/heads/main/siso/README.md), Kiri checks what it can reuse before deciding where to compile the rest. You can start locally without a server, share verified outputs through a remote cache, or experiment with remote compilation.

## How it works

**On your machine**, `kiri test` and `cargo kiri test` run the workspace-selected Cargo on an unmanaged Linux or macOS checkout. Cargo keeps its usual target directory, filters, and fresh verdicts; installing Kiri alone does not grant shared-cache or worker access. If you want a private build directory outside the checkout, `cargo kiri local` provides one. Reuse the same directory on the next run to benefit from Cargo’s freshness checks.

**Across machines**, a trusted runner can share what it built. Kiri looks up the requested build in an *action cache* (AC). A matching entry tells it which files it needs; the *content-addressable store* (CAS) holds those files by digest. A fresh runner can fetch and verify the test executable, then run it locally. For example, if you need to run a cached test executable, Kiri can fetch it without first downloading every intermediate library from the build.

**For work that still needs compiling**, Kiri has demonstrated hybrid remote execution on a real Cargo workload. In one [NativeLink build](docs/results.md#remote-execution-which-actions-ran-on-workers), workers ran 252 compiler invocations and the coordinator ran 470 locally. None of the 179 workspace units ran remotely in that trial. The [public RE guide](docs/remote-execution.md) shows what you can reproduce today; the experimental workspace client is not the default build path. Connecting a shared cache alone does not dispatch a compiler.

The [intended session architecture](docs/architecture.md#intended-architecture-avoid-the-action-first) distinguishes two ways to avoid a compile: Cargo can recognize an output as fresh and never request the compiler, or Kiri can satisfy a compiler request from a verified result. Neither requires a worker to run. See the [refactor plan](docs/session-refactor.md) for what still needs qualification.

## Try it locally on Linux

With Rust and a native linker installed, build the Cargo subcommand from this repository:

```sh
git clone https://github.com/kangas-ai/kiri.git
cd kiri
cargo install --locked --path . --bin kiri --bin cargo-kiri --bin kiri-session-rustc
```

For a first run, make a small library and give Kiri a private directory outside the checkout:

```sh
cd "$(mktemp -d)"
cargo new --lib hello-kiri
cd hello-kiri
mkdir -m 700 ../kiri-targets
cargo kiri local "$(cd ../kiri-targets && pwd -P)" test --verbose
```

Run the last command again. The first run compiles the library; on the second, look for `Fresh hello-kiri` in Cargo’s output. The tests run both times. You don’t need a server or credentials, and you can go back to `cargo test` at any point. The [five-minute walkthrough](docs/learn.md) takes this a step further: make the test fail without changing a line of Rust.

### Using an existing workspace

For a trusted workspace with a lockfile, `--cargo-owned` keeps a build directory for that checkout across edits. Cargo decides which crates are out of date, including when a build script needs to run. From the workspace root on ARM64 Linux with the pinned Rust toolchain:

```sh
export PATH="$(rustc +1.100.1 --print sysroot)/bin:$PATH"
cargo fetch --locked
mkdir -m 700 "$HOME/kiri-private"
cargo kiri local --cargo-owned "$HOME/kiri-private" test --workspace --verbose
```

Choose a new private directory on first use; keep it for subsequent runs. Local mode runs your project’s code on your machine and uses Cargo offline. It’s for checkouts you trust. If you already keep a warm `target/`, plain Cargo may be faster. See [local builds](docs/checkout.md) for supported options and configuration.

## Share builds between runners

To use an existing [REAPI](https://github.com/bazelbuild/remote-apis) cache in CI, set up one runner as a **writer** and another as a **read-only client**. Give them the same source revision and [pinned build environment](docs/sdk.md). Once configured, run this on the writer and then on the reader:

```sh
cargo kiri test --workspace --tests
```

The writer compiles and publishes the outputs. The reader looks up the requested build, checks the downloaded files and runs the tests on its own machine. This mode uses the source snapshot selected by the runner’s policy, not whatever happens to be in the current directory. A read-only hit needs no remote worker. To see whether it helped, time the reader through verified output and report fresh test execution separately; downloaded bytes alone do not tell you how long the runner waited. See the [shared-cache setup guide](docs/native-buildbarn.md) and [restore timing guide](docs/performance.md#time-a-cold-runner-with-a-warm-cache).

### Workspace mode and unit mode

By default, Kiri uses **workspace mode**: Cargo builds the targets you ask for, and Kiri caches their outputs together. This works well when another runner needs the same build. In the NativeLink trial, a fresh reader restored the test programs in 9.3 seconds; running the tests took another 43.9 seconds. Changing one application file, however, meant the whole build missed the cache.

**Unit mode** (`--kiri-units`) caches individual compiler outputs. Suppose a test uses two libraries and you edit just one. Kiri can fetch the unchanged library and rebuild the edited one and the test. It learns the compiler commands from Cargo, so the first build does extra work. This mode is experimental and currently limited to [selected native `test --lib` builds](docs/planner.md#where-the-model-stops).

Our first priority for 1.0 is reuse **after an edit**: if only the application changed, an empty runner should not have to compile its unchanged dependencies. In a [Linux ARM64 ripgrep trial](docs/results.md#first-edit-with-only-the-parent-on-private-disk), a release build of Kiri restored `regex-syntax` from the parent after an edit. That saved one additional compile in each of two suites, with the same fresh test outcomes as Cargo. The empty runner finished slightly ahead of clean Cargo in both suites, but one observation per suite does not establish a repeatable speedup. Cargo with a retained target was faster in both.

## Platform support

Linux ARM64 and x86-64 run the regular client tests. The configured shared-cache trials use Linux ARM64. The packaged CLI also runs native `local` tests on Apple Silicon and Windows x64 MSVC. On Apple Silicon and Windows x64 MSVC, the packaged CLI is tested with the pinned toolchain and a retained `--cargo-owned` workspace target. The [Windows probe](docs/qualification.md#windows-local-mode-qualification) compares a dependency edit and a runtime-only edit with clean Cargo. Neither native host has qualified parent-only shared-cache reuse. Cross-compilation is outside the 1.0 scope; see the [roadmap](ROADMAP.md) for the distinction between experiments and supported workflows.

[Remote execution](docs/remote-execution.md) is a separate experiment. In the shared-cache example above, a cache miss does not send a compiler job to a remote worker.

## Getting involved

A useful bug report is a small project, the edit you made, and what happened under both Kiri and plain Cargo. See [Contributing](CONTRIBUTING.md) to get started. If you’re curious how Kiri decides which files to fetch, the [planner walkthrough](docs/planner.md) is a good place to start.

In Finnish, *kiri* is the burst of speed at the end of a race.

[MIT license](LICENSE)
