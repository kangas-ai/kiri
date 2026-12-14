# Remote execution: a separate compiler experiment

[Architecture](architecture.md) · [Cache protocol](cache.md) · [REAPI specification](https://github.com/bazelbuild/remote-apis/blob/main/build/bazel/remote/execution/v2/remote_execution.proto)

The public client runs builds locally. It uses remote storage without asking a worker to run a command. This page describes how to extend that design; it is not a setup guide or a claim of worker compatibility.

## One compilation first

Start with a single native Rust compilation whose inputs can be enumerated. The worker must provide the pinned toolchain and execution environment, or receive them as declared inputs. A compiler version string is not a complete toolchain identity.

1. Try the ordinary recipe lookup. A valid final hit should need no worker at all.
2. On a miss, resolve concrete dependency outputs. Build a deterministic input directory tree containing source and required artifacts, preserving paths and executable bits.
3. Encode a real REAPI `Command` with arguments, working directory, environment and declared outputs. Bind the command and input root to an `Action` with the required platform properties. Upload missing inputs and descriptors.
4. Call `Execute`. Track the operation name and use `WaitExecution` to resume observation after a disconnect rather than blindly submitting duplicate work. Bound waits and retries.
5. Distinguish a cached action result from a worker execution, a compiler error from an infrastructure error, and either from an invalid output. Check output names, sizes and digests before use.

The recipe index must remain separate from this executable action. Its purpose is to let the client discover a result **before** it knows every concrete input digest.

## Keep intermediate artifacts remote

If `left` and `right` compile remotely and a remote linker needs both libraries, pass their CAS references into the link input tree. The client should not download both libraries just to upload them again. If the link runs locally, those same libraries are real local inputs and must be fetched.

CAS eviction complicates this optimization. If a worker cannot find a required blob, identify the missing digest, recover it from a verified copy or rebuild the responsible dependency, then retry within a bound. Do not treat digest mismatches as routine eviction. A production design must also handle cancellation and avoid repeated recovery loops.

## What would count as proof?

- An isolated, explicitly authorized worker executes a fresh action with no local compiler fallback. The output passes an independent functional check.
- Repeating the request distinguishes a cache hit from another execution. A changed input produces the expected changed behavior.
- A multi-crate example shows intermediate artifacts crossing worker boundaries without being downloaded by the client. Deleting a disposable intermediate exercises bounded recovery.
- Neither build inputs nor logs contain client credentials. Cache-only deployments require no execution permissions.

That still would not establish general Cargo compatibility. Build scripts, procedural macros, generated files, native libraries and host-versus-target toolchains each need their own correctness evidence.
