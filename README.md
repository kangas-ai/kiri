# Kiri

Kiri is an experimental Rust build accelerator for Cargo, inspired by [Siso](https://chromium.googlesource.com/build/+/refs/heads/main/siso/README.md). Kiri grew out of experience running remote builds for Chromium. You can use it locally or connect it to a shared build cache.

Cargo already does a good job when you run `cargo test` twice on the same machine. The second run has a `target/` directory full of useful work. A fresh CI runner usually starts without it. Kiri lets that runner ask for the compiled program it needs, instead of first downloading an entire `target/` directory or compiling everything again. Your `Cargo.toml` and `Cargo.lock` are still the build definition.

## Try it on Linux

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

Kiri uses the [Remote Execution API](https://github.com/bazelbuild/remote-apis) to talk to a cache such as Buildbarn or NativeLink. You can use the storage part of the protocol without running execution workers or adding Bazel files to your project.

Set up one runner as a **writer** and another as a **read-only client**. Give them the same source revision and [pinned build environment](docs/sdk.md). Once configured, run this on the writer and then on the reader:

```sh
cargo kiri test --workspace --tests
```

The writer compiles and publishes the outputs. The reader looks up the requested build, checks the downloaded files and runs the tests on its own machine. This mode uses the source snapshot selected by the runner’s policy, not whatever happens to be in the current directory. The [shared-cache setup guide](docs/native-buildbarn.md) covers the SDK, server permissions and first build.

## What to expect after an edit

An exact repeat and a new revision are different jobs. On NativeLink, a fresh reader restored the same revision’s test programs in **9.3 seconds**; running the tests took another **43.9 seconds**. In the same study, changing one application file missed the whole-workspace cache entry. Reusing an unchanged library after its consumer changes is the harder problem Kiri is working on. The [benchmarks](docs/results.md) show both cases, alongside comparisons with retained Cargo.

## Platform support

Kiri’s client is tested on Linux ARM64 and x86-64. The shared-cache setup described above uses Linux ARM64. Native macOS and Windows support is in development. Cross-compilation through Kiri is not yet supported; the goal is to use the cross-toolchain you already have working with Cargo.

[Remote execution](docs/remote-execution.md) is a separate experiment. In the shared-cache example above, a cache miss does not send a compiler job to a remote worker.

## Getting involved

A useful bug report is a small project, the edit you made, and what happened under both Kiri and plain Cargo. See [Contributing](CONTRIBUTING.md) to get started. If you’re curious how Kiri decides which files to fetch, the [planner walkthrough](docs/planner.md) is a good place to start.

In Finnish, *kiri* is the burst of speed at the end of a race.

[MIT license](LICENSE)
