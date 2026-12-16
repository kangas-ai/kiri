# Cache protocol and trust

[Architecture](architecture.md) · [Remote client](../src/remote.rs) · [Protocol types](../src/proto.rs) · [Disk backend](../src/disk.rs)

Kiri needs two kinds of storage. The **action cache (AC)** answers “which result was published for this recipe?” The **content-addressable store (CAS)** answers “give me the bytes with this digest and size.” An AC entry is a reference, not a guarantee that all its objects are still available.

## What changes a configured build’s cache key?

Rebuilding the Kiri client does not by itself change the recipe. Configured workspace and compiler-unit keys bind a versioned build contract and the embedded build scripts instead of the CLI executable bytes. The SDK, policy scope, source and request still matter. Result and payload verification and writer authorization are unchanged. Operators may separately pin the executable they deploy.

Maintainers: bump the build contract when compiler invocation semantics, sandbox inputs, output capture or accepted manifests change incompatibly. Do not bump it for a logging or export-only change that preserves those semantics. Switching from binary-keyed recipes causes a one-time action-cache miss; Kiri does not reinterpret or rewrite old entries.

## A remote lookup

1. Encode the recipe hash and size in a versioned `kiri-index-v1` command. The resulting action digest is the key for `GetActionResult` in the configured instance.
2. Resolve the returned document reference in CAS. Validate the document against the requested recipe, execution identity, inventory and allowed output paths.
3. Retrieve the selected output blobs, checking sizes and hashes before use. Materialize them in a fresh tree. Export only to a new destination or run the test harnesses there.

If the CLI reports `storage client deadline exceeded`, Kiri stopped waiting for a storage operation. This is not a cache miss. During a restore, Kiri stops before exporting outputs or launching tests. A gRPC deadline status instead appears as `storage DeadlineExceeded`.

The index command is a convention between Kiri clients. **It is not a command to send to a worker.** Another REAPI client using the same store won't automatically get a cache hit for an equivalent Cargo command.

## Publication order

A writer identifies missing objects with `FindMissingBlobs`. The transport supports batch operations for small objects and ByteStream for large transfers. Publish the payloads and result document before making the result discoverable with `UpdateActionResult`. A failed upload must not be presented as a successful publication.

There is no atomic transaction spanning the AC and CAS. Objects may be evicted after publication. A missing referenced object is different from an ordinary AC miss; corrupt bytes are different again. The qualification path must reject an incomplete or corrupt restore, not report a hit or silently compile on a reader.

## Who can publish code?

A hash verifies the bytes match a reference. It **does not authenticate the author of that reference**. A malicious writer could publish a malicious executable and its correct hash together.

- Give publication rights only to trusted producers. Enforce read-only access on the server as well as in the client. Keep untrusted projects in separate authorization domains.
- Bind the SDK identity to a verified immutable mount. A configured digest alone is not proof of what is mounted. Include source, toolchain and execution policy changes in the identity boundary.
- Keep client credentials outside the build and test sandbox. The client can contact storage; the compiler and test programs do not need that route.
- Treat a cache reader as a consumer of executable code. Isolate restored tests just as you would freshly compiled ones.

The `offline-proof` feature uses a private local disk store instead of the authenticated transport. It exercises lookup, publication and integrity without a service. It cannot prove network interoperability, server authorization or cross-host behavior.

See [Testing Kiri](qualification.md) for policy and fixture requirements, and [remote execution](remote-execution.md) for the additional trust boundary introduced by workers.
