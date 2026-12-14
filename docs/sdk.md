# Reproducible build environments

Kiri's SDK is the set of tools, headers and libraries a build can see. The goal is simple: **you build the SDK from a recipe you can inspect.** Keep it on your machine, rebuild it in CI or share it through infrastructure you control.

## Why `Cargo.lock` isn't enough

Imagine two machines building the same commit with the same `Cargo.lock`. A build script finds OpenSSL on both, but one machine has newer headers. The resulting programs can differ even though every Rust crate matches. A shared cache needs to tell those builds apart.

The SDK puts those native dependencies alongside `rustc`, Cargo, the Rust standard library, the linker and the Linux userspace. A project can add a native library without requiring every contributor to install it on their host.

## Build your own SDK

Follow the [local assembly recipe](sdk-build.md). Supply the tools and userspace yourself. Kiri verifies inputs and assembles the root; it does not fetch or authenticate them for you. [Locked Git sources](vendor-git.md) require separate approval in workspace mode.

## How two machines agree

The lockfile identifies the ingredients. The SDK digest identifies the environment they produced. Two independent builds from the same lockfile should yield the same digest over paths, file contents, symlink targets and build-visible metadata. If they differ, don't share cached results between them. A matching SDK is only one part of the [build identity](planner.md).

An archive checksum answers a different question: did you receive the expected archive? A SquashFS file and an OCI image can represent the same filesystem while having different checksums. Verify the downloaded format and its relationship to the environment the compiler actually sees.

## Sharing is optional

- **Local development:** keep the SDK on disk. No registry or cache service is necessary.
- **CI:** rebuild from the committed recipe and lockfile, or fetch a verified SDK from your own content-addressed store or OCI registry.
- **Remote execution:** a [worker](remote-execution.md) must provide the environment named by the action. If it can't verify that environment, it should decline the action rather than substitute its host toolchain.

Keep credentials out of SDKs and build processes. Review upstream sources before accepting new pins: a checksum can confirm that bytes match a lockfile, not that the software is trustworthy. The same distinction applies to [who can publish cached programs](cache.md).
