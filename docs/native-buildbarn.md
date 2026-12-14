# Independent, storage-only Buildbarn qualification

Run only as a dedicated, authorized trial. No execution service, proxy, live
fault injection, production enrollment or customer data. Follow the [operator
boundary](qualification.md#operator-boundary) for trusted inputs and policy.

## Build and regression gates

On the credential-free, network-isolated ARM64 build runner with the reviewed
standalone lock and fetched registry, from `/` (`$SRC` = package directory):

```sh
cargo test --locked --offline --manifest-path "$SRC/Cargo.toml" --all-targets
cargo build --locked --offline --manifest-path "$SRC/Cargo.toml" --release --bin cargo-kiri --example proof
```

No `offline-proof` feature on the deployed binary. Copy the same pinned binary
and proof driver to trusted canonical absolute paths `$BIN` and `$PROOF` on each
host and verify both hashes. On a separate credential-free runner, exercise
actual missing and corrupted local objects through the same planner/executor:

```sh
KIRI_PROOF_SDK="$SDK_SHA256" cargo test --locked --offline --manifest-path "$SRC/Cargo.toml" \
  --features offline-proof --test offline -- --ignored --nocapture
```

The native tests use independent wire fixtures and feed short, corrupted,
failed, oversized and empty-progress ByteStream replies and malformed batches
into the actual response handlers. They also cover early Write completion. The
private offline test removes and corrupts both the manifest and executable and
requires refusal before launching tests. These are not live fault injections.

## Two separate clients

Start with a new dedicated server-authorized instance ending `/cargo-demand`.
Same immutable SDK, clean fixture content, build stamps, job cap, platform and
binary on both machines. Configure an independent writer identity (AC and CAS
read/write) and a reader identity (AC and CAS read-only); server policy must
deny Execute and cross-instance access. Never copy credentials between hosts.
Record real server authorization and request counters separately from receipts.
Reader role in a receipt alone cannot establish server-side authorization.

`$E` is a private new evidence directory on each host. Generate the same base
fixture **independently** on each host with `"$PROOF" fixture "$NEW_SOURCE" base`.
The trusted operator sets each source to that clean immutable export. For this
fixture only, use fixed identical synthetic `commit` and `epoch`, no generated
directories or commit variable. Do not copy any target, manifest, action key,
receipt, local proxy state or producer cache to the independent reader.

1. On the reader, **before** publication, verify a cold refusal (not a timed-out
   RPC): require the server to corroborate a single AC NotFound, no write, no
   compiler or test and no Execute. An arbitrary failure does not count.

```sh
"$PROOF" trial "$BIN" failed miss "$E/miss" test --kiri-units -p app --lib
```

2. On the writer, first run a real Cargo control, then publish. Demand a cold
   writer with nonzero compiler count, a confirmed AC update, fresh passing
   test, and no Execute. Do not reuse an old writer hit as publication evidence.

```sh
"$PROOF" trial "$BIN" uncached-cargo pass "$E/control" test --kiri-units -p app --lib
"$PROOF" trial "$BIN" published pass "$E/writer" test --kiri-units -p app --lib
```

3. On the reader launch a fresh process. For this fixture require **one** AC
   lookup, **two** requested objects (manifest and executable), zero compiler
   invocations or probes, no unit reads or writes, and one fresh test pass.
   Compare the server's RPC classes (not internal chunk count) separately.

```sh
"$PROOF" trial "$BIN" hit pass "$E/reader" test --kiri-units -p app --lib
"$PROOF" trial "$BIN" hit list "$E/list" test --kiri-units -p app --lib -- --list --format terse
```

4. Only after independent retrieval copy the sanitized receipts to a trusted
   comparison runner; compare all three together. A differing recipe, manifest,
   inventory or test result is a failure, even if both commands were green.

```sh
"$PROOF" compare "$W/writer" "$R/reader" "$W/control"
```

5. Repeat with `fixture NEW_SOURCE leaf` on both hosts, **same** instance and
   synthetic stamps. Before publication require a miss on reader. Use new
   evidence directories and replace `pass` with `fail` for all three commands
   (not the listing). The leaf change must produce an actual failed assertion
   under stock Cargo and both Kiri invocations, not a stored verdict. Require
   a different recipe from base, two recompiles on writer and one unaffected
   library fetch. Repeat with `sibling` and require a miss before publication.

For broader workspace trials use the explicit native requests and trusted
workspace policy in [qualification](qualification.md). Do not use the learned
pure-library mode for unsupported scripts or proc macros. Compare cold wall,
verified output wall, compiler counts, selected payload and manifest bytes, RPC
attempts and fresh verdicts. `cas_upload_bytes` is confirmed logical object size,
not bytes on the wire (a racing writer may permit early completion). Network
bytes and server authorization must be measured independently. Never delete or
alter shared cache objects to force a fault.
