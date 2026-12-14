# Kiri

Kiri is an experimental Rust build accelerator for Cargo, inspired by [Siso](https://chromium.googlesource.com/build/+/refs/heads/main/siso/README.md). Kiri grew out of experience running remote builds for Chromium.

Kiri connects Cargo builds to remote build execution (RBE) infrastructure without asking you to maintain a second set of build rules. You can use Kiri entirely on your own machine. No RBE server or shared cache is required. Cargo resolves the dependencies from your `Cargo.toml` and `Cargo.lock`. Kiri can use an RBE backend such as Buildbarn or NativeLink to look up a build and fetch its outputs on another machine. You can start with just the shared cache and compile locally; running compiler jobs on remote workers is still experimental.

## How it works

**On your machine**, Kiri gives Cargo a private directory for its build files. Use the same directory next time and Cargo can pick up where it left off. This is a useful way to keep build files outside a checkout. If your usual `target/` is already warm, there’s little reason to move it for speed alone.

**Across machines**, a trusted runner can share what it built. Kiri looks up the requested build in an *action cache* (AC). A matching entry tells it which files it needs; the *content-addressable store* (CAS) holds those files by digest. A fresh runner can fetch and verify the test executable, then run it locally. For example, if you need to run a cached test executable, Kiri can fetch it without first downloading every intermediate library from the build.

**For work that still needs compiling**, remote execution (RE) is a separate option we’re developing. The idea is to send a compiler invocation and its inputs to a worker and get the output back through the same cache. Kiri’s [experimental driver](docs/remote-execution.md) has compiled a small Rust dependency graph on NativeLink workers. We’re now testing what it takes to send compiler jobs from a real Cargo workspace to those workers. Connecting a cache alone still leaves compilation on your machine.

## Try it locally on Linux

With Rust and a native linker installed, build the Cargo subcommand from this repository:

```sh
git clone https://github.com/kangas-ai/kiri.git
cd kiri
cargo install --locked --path . --bin cargo-kiri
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

The writer compiles and publishes the outputs. The reader looks up the requested build, checks the downloaded files and runs the tests on its own machine. This mode uses the source snapshot selected by the runner’s policy, not whatever happens to be in the current directory. The [shared-cache setup guide](docs/native-buildbarn.md) covers the SDK, server permissions and first build.

### Workspace mode and unit mode

By default, Kiri uses **workspace mode**: Cargo builds the targets you ask for, and Kiri caches their outputs together. This works well when another runner needs the same build. In the NativeLink trial, a fresh reader restored the test programs in 9.3 seconds; running the tests took another 43.9 seconds. Changing one application file, however, meant the whole build missed the cache.

**Unit mode** (`--kiri-units`) caches individual compiler outputs. Suppose a test uses two libraries and you edit just one. Kiri can fetch the unchanged library and rebuild the edited one and the test. It learns the compiler commands from Cargo, so the first build does extra work. This mode is experimental and currently limited to [selected native `test --lib` builds](docs/planner.md#where-the-model-stops).

Today, unit mode is opt-in. We’re testing automatic reuse after a whole-build cache miss: edit the application, start with an empty target directory, and check which dependencies Kiri can safely fetch from the previous revision. See the [benchmarks](docs/results.md) for what happens on repeat builds and after edits.

## Platform support

Kiri’s client is tested on Linux ARM64 and x86-64. The shared-cache setup described above uses Linux ARM64. Native macOS and Windows support is in development. Cross-compilation through Kiri is not yet supported; the goal is to use the cross-toolchain you already have working with Cargo.

[Remote execution](docs/remote-execution.md) is a separate experiment. In the shared-cache example above, a cache miss does not send a compiler job to a remote worker.

## Getting involved

A useful bug report is a small project, the edit you made, and what happened under both Kiri and plain Cargo. See [Contributing](CONTRIBUTING.md) to get started. If you’re curious how Kiri decides which files to fetch, the [planner walkthrough](docs/planner.md) is a good place to start.

In Finnish, *kiri* is the burst of speed at the end of a race.

[MIT license](LICENSE)
