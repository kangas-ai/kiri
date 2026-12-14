# Kiri

Kiri is an experimental Rust build accelerator for Cargo, inspired by [Siso](https://chromium.googlesource.com/build/+/refs/heads/main/siso/README.md). Kiri grew out of experience running remote builds for Chromium. You can use it locally or connect it to a shared build cache.

## Try it locally

From the Kiri checkout, install the Cargo subcommand:

```sh
cargo install --locked --path . --bin cargo-kiri
```

Then, from a Rust project you trust:

```sh
mkdir -m 700 "$HOME/kiri-private"
cargo kiri local "$HOME/kiri-private" test --verbose
```

Choose a new directory outside the project. Kiri uses it for Cargo’s build files. Run the command again and look for `Fresh` in Cargo’s output. Local builds run offline, so fetch any dependencies first.

For a small project to try this on, follow the [five-minute walkthrough](docs/learn.md). For a workspace with dependencies or build scripts, see [local workspace mode](docs/checkout.md#opt-in-to-cargo-owned-workspace-targets).

## Use a shared cache

A CI runner often starts with an empty `target/`. With Kiri, one runner can publish compiled programs to a shared cache and another can fetch them and run the tests. Cargo still reads your `Cargo.toml` and `Cargo.lock`; you don’t need a second set of build rules.

You’ll need a [pinned build environment](docs/sdk.md) and a cache that speaks the Remote Execution API (REAPI), such as Buildbarn or NativeLink. The [setup guide](docs/native-buildbarn.md) walks through publishing a build and restoring it on a second runner. Compilation runs locally in this setup. [Remote execution](docs/remote-execution.md) is a separate experiment.

## Platform support

Kiri runs on Linux. We test the client on ARM64 and x86-64. The shared-cache setup uses Linux ARM64. Native macOS, Windows and cross-compilation are not yet supported. For cross builds, the goal is to use the toolchain you already have working with Cargo.

## More about Kiri

- [Benchmarks](docs/results.md) — build times after edits, with a warm target and on a fresh runner.
- [Architecture](docs/architecture.md) — how Kiri decides what to build and what to fetch.
- [Contributing](CONTRIBUTING.md) · [Roadmap](ROADMAP.md) · [MIT license](LICENSE)

In Finnish, *kiri* is the burst of speed at the end of a race.
