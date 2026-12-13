# Reproducible build environments

Kiri's SDK is the set of tools, headers and libraries a build can see. The goal is simple: **you build the SDK from a recipe you can inspect.** Keep it on your machine, rebuild it in CI or share it through infrastructure you control. No Kiri-operated server or account is required.

## What works today

The public client runs builds in a Linux ARM64 sandbox with a manually prepared, read-only SquashFS SDK. The repository doesn't yet include an SDK builder. See [Testing Kiri](qualification.md) for the required layout and the tests you can run without an SDK.

**The commands and file formats below are proposed, not available in the public client yet.**

## Why `Cargo.lock` isn't enough

Imagine two machines building the same commit with the same `Cargo.lock`. A build script finds OpenSSL on both, but one machine has newer headers. The resulting programs can differ even though every Rust crate matches. A shared cache needs to tell those builds apart.

The SDK puts those native dependencies alongside `rustc`, Cargo, the Rust standard library, the linker and the Linux userspace. A project can add a native library without requiring every contributor to install it on their host.

## Build your own SDK

A project that links against OpenSSL might commit this `kiri.toml` alongside `Cargo.toml`:

```toml
[sdk]
base = "debian:trixie"
rust = "1.94.0"
packages = ["clang", "lld", "pkg-config", "libssl-dev"]
```

```sh
cargo kiri doctor
cargo kiri sdk build
```

`doctor` would check the host architecture, sandbox support and missing tools. `sdk build` would resolve the recipe, verify the upstream downloads and assemble the SDK locally. With the inputs already on disk, rebuilding shouldn't require a network connection.

A moving tag like `debian:trixie` is a starting point, not a reproducible input. The first resolution would write `kiri.lock` with the target platform, exact base digest, toolchain components, package versions, transitive dependencies and checksums. Review and commit that lockfile. Subsequent builds should use the locked inputs or fail with the missing or mismatched item, never silently upgrade it.

`Cargo.lock` still belongs to Cargo. The proposed builder keeps project crates separate from the SDK so updating a Rust dependency doesn't force you to rebuild the toolchain. Today's manual setup instead expects vendored crates inside the SDK.

## How two machines agree

The lockfile identifies the ingredients. The SDK digest identifies the environment they produced. Two independent builds from the same lockfile should yield the same digest over paths, file contents, symlink targets and build-visible metadata. If they differ, don't share cached results between them. A matching SDK is only one part of the [build identity](planner.md).

An archive checksum answers a different question: did you receive the expected archive? A SquashFS file and an OCI image can represent the same filesystem while having different checksums. Verify the downloaded format and its relationship to the environment the compiler actually sees.

## Sharing is optional

- **Local development:** keep the SDK on disk. No registry or cache service is necessary.
- **CI:** rebuild from the committed recipe and lockfile, or fetch a verified SDK from your own content-addressed store or OCI registry.
- **Remote execution:** a [worker](remote-execution.md) must provide the environment named by the action. If it can't verify that environment, it should decline the action rather than substitute its host toolchain.

Keep credentials out of SDKs and build processes. Review upstream sources before accepting new pins: a checksum can confirm that bytes match a lockfile, not that the software is trustworthy. The same distinction applies to [who can publish cached programs](cache.md).
