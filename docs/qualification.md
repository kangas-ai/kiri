# Kiri qualification runbook

Internal runner instructions. For an introduction, see the [Kiri README](../README.md).

`cargo-kiri` is a standalone
Rust 1.94.0 workspace; `cargo kiri` is the Cargo external-subcommand spelling.
No Python in this path. No execution RPC, Bazel, reclient proxy, or user login.
Qualify the baseline independently before a live comparison.

## Independent acquisition and qualification

On a separate credential-free Graviton runner with ordinary public Cargo access,
from `/`, use an operator-controlled pinned checkout and a new private location:

```sh
/bin/sh "$SRC/acquire.sh" "$SRC" "$NEW" "$RUST_BIN"
```

This copies just the standalone package, generates the standalone lock if not
present and fetches crates but runs no package code. Return `$NEW/sfc/Cargo.lock`
and SHA-256 through the internal handoff. Review the complete lock, versions,
sources and checksums, and pin the accepted lock before building. The parent
Cargo.lock does **not** apply. No extra software or changes inside the pilot SDK.
With networking removed, fresh isolated runner scratch, verified lock installed
and the same isolated registry, use:

```sh
cd /
run_cargo() {
  env -i HOME="$NEW/home" PATH="$RUST_BIN:/usr/bin:/bin" CARGO_HOME="$NEW/cargo" \
    CARGO_TARGET_DIR="$NEW/target" "$RUST_BIN/cargo" "$@" --locked --offline \
    --manifest-path "$NEW/sfc/Cargo.toml"
}
run_cargo test --all-targets
run_cargo build --release --bin cargo-kiri --example proof
```

Install exactly the same reviewed `$NEW/target/release/cargo-kiri` and
`$NEW/target/release/examples/proof` at canonical root-owned paths on both hosts.
Keep scratch private. Use dedicated Linux ARM64 runners and no shared caches
other than the authorized pilot instance. Build errors or absent lock are not proof.

## Offline executable proof (no RBE service or client credentials)

Use the same acquired source, reviewed standalone lock and isolated toolchain.
The Graviton host must already have unprivileged bubblewrap and the independently
verified immutable pilot SDK mounted read-only. No `policy.json`, certificates,
proxy, AWS identity or transport daemon is required. This is a separate binary
build: the feature replaces only the storage adapter and trusted test inputs.
Never install this binary as the authenticated client.

```sh
export KIRI_PROOF_SDK="$SDK_SHA256"
# run_cargo above clears environment; supply the pin explicitly for the ignored test.
run_cargo test --features offline-proof --all-targets
env -i HOME="$NEW/home" PATH="$RUST_BIN:/usr/bin:/bin" CARGO_HOME="$NEW/cargo" \
  CARGO_TARGET_DIR="$NEW/target" KIRI_PROOF_SDK="$SDK_SHA256" \
  "$RUST_BIN/cargo" test --manifest-path "$NEW/sfc/Cargo.toml" --locked --offline \
  --features offline-proof --test offline -- --ignored --nocapture
```

Each invocation creates a distinct process, source and target. The test removes
all but the final action row, metadata and executable in a *separate* private
store and requires exactly one lookup attempt and two object-read attempts on a
fresh passing reader. Changing left from 3 to 6 must turn the same assertion red
in Cargo, the rebuilding writer and the reader. A sibling change must miss.
Missing and byte-corrupt metadata and payloads must fail before any test runs.
Attempt and byte counters are filesystem observations, not remote performance.
For additional offline diagnostic runs, set `KIRI_PROOF_SOURCE` to the canonical
export, `KIRI_PROOF_CACHE` to a new private 0700 directory and `KIRI_PROOF_ROLE`
to `writer` or `reader`. The offline build uses synthetic fixed build stamps;
this is not release qualification. Use the same `cargo-kiri` test commands
below directly (the cross-host proof example intentionally clears environment).

## Operator boundary

Dedicated unprivileged Linux/aarch64 trial account and immutable credential-free
SquashFS SDK with Rust in `/opt/rust`, vendored sources in `/opt/vendor`,
and empty `/src`, `/target`, `/tmp`, `/pilot`, `/dev` and `/proc` mount points.
Mount it at `/opt/gl-hermetic/sdk`. The operator must verify the image
and mount against the independent SDK pin **before every trial**; Kiri enforces
the read-only mount shape, not independent loop-backing-file attestation. Use an
immutable clean Git export (no .git, target, .cargo, source symlinks, uncontrolled
files or checkout credentials). Kiri snapshots all files, modes and directory
membership and fixes their mtimes. Configured commit and epoch are *build stamps*,
not source authentication. Source bytes are hashed independently. Use matched
trusted hosts, sandbox support, host quotas, no instance credentials in the
sandbox. Restrict to reviewed workspace input; no third-party tenants or code.

Root-owned `/etc/gl-hermetic/kiri` contains `policy.json`, `ca.pem`, `client.pem`
and `client.key` (private key restricted to root + dedicated role group). No
credentials in CLI args, checkout, logs or build environment. Policy fields:

* `role`: `writer` or `reader`. Server requires distinct authenticated identities;
  only writer may update AC/CAS; no Execute for either. Never share a key.
* `scope`: a dedicated server-authorized instance ending in `/cargo-demand`
  (for example `example/pilot/cargo-demand`), `endpoint`: operator HTTPS gRPC
  URI, `domain`: certificate DNS name. Independent from the reclient trial.
* `source`: canonical absolute path of fresh immutable export, `commit`: full
  object ID, `epoch`: positive commit seconds, `sdk_sha256`: independent SHA-256
  pin, `jobs`: fixed equal Cargo job count (1–64). No source location from cwd.
* Optional `generated_dirs`: relative paths of new writable build output directories
  under the source snapshot. Parents must already exist. Optional `commit_env`:
  uppercase variable ending in `_SOURCE_COMMIT` to receive the commit stamp.
  Both settings contribute to the cache identity.
* Optional `comparison`: `{ "hash": "<64 hex>", "size": <byte-count> }` from
  the trusted matched-output trial only. Reader-only `cargo kiri compare` drains
  and verifies that one object in scratch then discards it. No arbitrary digest CLI.

All Cargo compiler, build script, proc macro and test processes run in networkless
bubblewrap with fixed SDK paths, fresh writable temp, read-only snapshot and no
host credential mounts. Only the publisher and reader talk to storage. Matching
kernel, binary digest, SDK, bwrap, policy, source content, flags and runtime test
arguments are part of the final identity. AC is trusted by authenticated writer
policy, not a signed supply-chain attestation. Never grant a checkout write access.

## What runs

**Default:** one sealed Cargo operation owns arbitrary locked offline dependency
resolution, features, Cargo host tools, scripts, generated inputs, profiles and
native linking. `build` exports root artifacts into `--kiri-out NEW_ABSOLUTE_DIR`;
`check` replays compiler diagnostics on a successful verified hit, not a test
verdict. `test` requires explicit target selection; Cargo records the harness
invocations via target runner. Kiri re-executes the inventoried binaries on both
miss and hit in a fresh runtime view. No unit-graph lookup or compiler startup on
a final hit. No broad `target/` or `suite.bin` transfer. Runtime projection covers
workspace executables, source fixtures, configured generated directories and SDK
libraries. Runtime-only `OUT_DIR` files, non-SDK dynamic libraries, custom
harness side effects, ignored doctests, other targets, exact Cargo presentation
and error paths are not generally qualified. A missing runtime dependency must
fail the run. `--kiri-control` forces real Cargo (no AC, no capture runner) under
the same sandbox and compiler counter. No silent fallback.

**`--kiri-units`** is an additional constrained `test --lib` experiment, not
required for the default workspace path. Real Cargo records the compiler and test
commands on the first cold capture. A learned blueprint includes file membership,
non-Rust contents, SDK, driver, command and build stamps. It is not keyed by Rust
source contents; each Rust unit includes its own complete package tree instead.
The planner hashes recipes recursively and computes concrete execution identities
from the selected output digests on misses. Direct and transitive rlibs are
required operands of a local compile. Captured rustc commands are re-executed
with only package-local source and declared dependencies available. This costs
an additional compilation during first calibration; both costs are counted.
Only subdirectory path libraries in a native, pure Rust test workspace are in
scope. Scripts, registry paths, proc macros, cross-package file reads and custom
layouts must not be assumed equivalent; use stock Cargo control and reject any
difference. Even a changed build stamp invalidates the blueprint. No claim of
fine-grained cross-commit reuse for general workspaces. No fixture graph in the planner.

## Reproducible trials

Use a new empty directory per run. `$BIN` and `$PROOF` are the reviewed absolute
binary paths. `$E` is a private evidence directory outside source. `proof` retains
only counts, digests of sorted libtest result lines and summary metrics, not raw
Cargo, diagnostics or test logs. Keep direct command output private. Compare
receipts only *after* independent execution. `proof` is a trial aid for trusted
inputs, not an authorization or verification service.

1. On each host separately: `$PROOF fixture NEW_SOURCE_DIR base`. Provision this
   immutable path in the trusted policy. Use the same fixed synthetic source
   stamp across controlled fixture edits only. The three crates match the Python
   reference workload; run its local proof separately for its reference counters.
2. On the writer, then on a completely independent reader, then compare:

```sh
"$PROOF" trial "$BIN" uncached-cargo pass "$E/control" test --kiri-units -p app --lib
"$PROOF" trial "$BIN" published pass "$E/writer" test --kiri-units -p app --lib
"$PROOF" trial "$BIN" hit pass "$E/reader" test --kiri-units -p app --lib
"$PROOF" compare "$E/writer" "$E/reader" "$E/control"
```

3. Repeat with new fixture exports `leaf` (left source), `core` (root source,
   not a hot-core benchmark), `sibling` (new unused file) and `fail` (deliberate
   assertion). For `leaf` and `fail`, require `published fail` and `hit fail` with exit 101
   for each underlying Kiri run. Separately require the real Cargo control to fail
   with the same test. For `leaf`, expect two compiles, one sibling rlib read;
   `core` one compile; `sibling` forces recapture. Require changed identities.
   Reader first against an unpopulated changed input or separately provisioned
   different SDK: expect `failed refuse`, zero tests. Keep results distinct from
   storage faults. For corrupt/missing stream, denied writer operations and
   cancellation, use an isolated test endpoint and separate new destinations;
   never damage shared pilot state or stop live work. No cache pass is accepted
   without the corresponding verified artifacts and a fresh verdict.
4. For a real workspace, prepare matched immutable native exports and trusted stamps.
   Use workspace mode, not `--kiri-units`:

```sh
"$BIN" kiri build --workspace --all-targets --kiri-out "$E/root-new"
"$BIN" kiri test --workspace --tests
```

   Also exercise `check --workspace --all-targets`. Use `proof trial` as above
   with `success` for non-tests and `pass` for passing tests. Compare per-case
   fresh verdicts and sorted inventory against stock Cargo, not merely exit or
   counts; repeat test commands with `-- --list --format terse` as distinct
   inventory actions and compare. Keep unqualified any runtime requirement the
   projection does not supply. Use an independent changed leaf and hot core
   source and actual matched build stamps; do not attribute different flags,
   runner sizes, target layout, tests, network or server warmth to client speed.
5. For client-only comparison arrange the identical reclient output in the
   approved scope; use `cargo kiri compare` only if already authorized. Compare
   verified bytes and read-to-disk time on matched hosts and empty destinations.
   Separately compare time to **usable** output and full verdict, not just RPC
   speed, for cold/identical/leaf/hot-core. Count the initial calibration, all
   actual compiles, manifest/payload bytes, intermediate reads, RPCs and hashing.
   `omitted_logical_bytes` is logical scratch file volume, **not** saved network
   bytes. CAS counters exclude gRPC framing; wire bytes remain unknown. Accept
   speed claims only from matched observed measurements.
