# Single-rustc remote execution trial

This standalone driver resolves fixed rustc fixtures and an opt-in [observed Cargo final link](#nativelink-cargo-final-link), not a Cargo build. Normal `cargo kiri` remains storage-only; there is no runtime switch, lookup miss or error that redirects its requests to a worker. `kiri-rustc-re` requires the `remote-execution` Cargo feature, separate operator policy and an explicit trial argument. An `offline-proof` build cannot run it live. No new crates or lock regeneration.

## Gates before a live trial

1. On a credential-free Linux ARM64 runner with Rust 1.94.0 and verified offline dependencies, run from the source root:

   ```sh
   cargo test --locked --offline --all-targets
   cargo test --locked --offline --features remote-execution --all-targets
   cargo build --locked --offline --release --features remote-execution --bin kiri-rustc-re
   sha256sum target/release/kiri-rustc-re Cargo.lock
   ```

   The feature tests use synthetic stream events, including disconnects and errors; these are not worker evidence. Install only the reviewed binary at a canonical operator-owned path on the dedicated unprivileged Linux ARM64 client. No build or checkout credentials on the client.

2. Require an **already authorized**, physically or logically isolated execution service with its **own TLS authority/endpoint**, instance and client identity. Do not point at or change permissions on any cache endpoint. Minimum client RPCs on the execution instance: read-only `GetActionResult` for warm modes, `FindMissingBlobs`, `BatchUpdateBlobs`, `BatchReadBlobs`, `Execute`, `WaitExecution`. No direct `UpdateActionResult`, admin, worker registration, cross-instance or general AC permission. Warm qualification requires service/worker AC publication in that instance; the client never writes action results. Do not assume the scheduler looks up AC during Execute. The old cache principals must still be denied Execute and access to this instance. Verify ACL evidence at the server; path suffixes and local role labels are not authorization. Keep mTLS identity, checkout, host mounts and network **out of the action sandbox**.

3. The endpoint must support SHA-256 REAPI v2.2 `Action.platform`, `Command.output_paths` and a sufficient batch size. For the existing OCI worker class described here, it must enforce `container-image` **exactly**. For a separately provisioned SDK route see [verified-SDK workers](#optional-verified-sdk-worker-class). Approve an immutable, single-platform ARM64 OCI manifest digest (not a tag or mutable worker label). Verify independently that the admitted image has `/opt/rust/bin/rustc` 1.94.0 and the `/opt/rust` sysroot with `core` for `aarch64-unknown-linux-gnu`. Record the manifest digest, compiler `-vV`, and the worker's enforced image, environment and sandbox policy outside Kiri. No alternate worker image on failure. The action does not need a shell, Cargo, dependency downloads, linker or network. The worker must provide a fresh writable execution root/temp, only immutable image files and declared inputs, no inherited client environment, no clock/path-dependent build configuration or ambient credentials. A platform property is a request, **not** remote attestation.

4. Establish the expected output **before contacting the endpoint**. In the independently verified same image/platform, mount the pinned package read-only at `$SRC`, with no network or credentials. From a new empty private writable directory copy the fixture, run the exact argv below, and retain the output and hash as control evidence:

   ```sh
   umask 077
   cp -R "$SRC/src/execution/fixture/src" ./src
   env -i /opt/rust/bin/rustc --sysroot=/opt/rust --edition=2021 --crate-name=kiri_fixture \
     --crate-type=lib --target=aarch64-unknown-linux-gnu -Cpanic=abort -Cdebuginfo=0 \
     -Copt-level=1 -Cmetadata=kiri_fixture_v1 --emit=obj src/lib.rs -o fixture.o
   sha256sum fixture.o
   wc -c <fixture.o
   ```

   Supply that SHA-256 and exact length, never a digest learned from an Execute reply. The service will get only the embedded two public-safe Rust files, their two Directory messages, compiler Command and Action. No local workspace walk. A change to the worker image or Merkle root changes the action digest; the trial/disposition does not.

5. Operator-controlled `/etc/kiri-rustc-re/{policy.json,ca.pem,client.pem,client.key}` on the client only. Canonical root-owned regular files and ancestors, no group/world writes, key readable only by root and the dedicated role group. Do **not** reuse cache certs. Example policy template (substitute approved values; size is illustrative):

   ```json
   {
     "endpoint": "https://exec.example:443",
     "domain": "exec.example",
     "instance": "trial/rustc-exec",
     "worker_image": "docker://registry.example/rustc@sha256:<64 lowercase hex>",
     "expected_object": { "hash": "<64 lowercase hex>", "size": 1234 }
   }
   ```

   Policy/credentials/endpoint cannot be supplied via the CLI, environment or checkout. Use a disposable dedicated instance or exclusive trial window, no unrelated work on this action. Do not delete cache entries or inject faults on a live service.

### Optional verified-SDK worker class

The existing OCI policy, `container-image` Action property, and `/rustc-exec` namespace remain unchanged. As an alternative, the operator may select a pre-qualified immutable SDK worker **only if the backend already has an exact-match routing contract**. This option does not register workers, grant access, check out an SDK, or enable an endpoint. Without independent provisioning evidence, do not use it.

* In `policy.json` omit `worker_image`, set `worker_sdk_sha256` to the independently measured lowercase SHA-256 of the immutable SDK artifact, and select a separate instance ending in `/rustc-sdk-exec`. Specify exactly one worker identity. Do not copy OCI control pins: generate controls with the matching verified SDK, runtime and sandbox. The same rustc path, sysroot, target, isolation and output verification requirements apply. The namespace must enforce distinct AC/CAS/worker routing and least-privilege ACLs, not merely have a different name.
* Separately root-install `/etc/kiri-rustc-re/sdk-route.json` from the backend operator's verified worker admission and route record, **not** from client policy or a worker's self-reported label. For example (substitute actual approved values):

  ```json
  {
    "endpoint": "https://exec.example:443", "domain": "exec.example",
    "instance": "trial/rustc-sdk-exec", "verified_sdk_sha256": "<64 lowercase hex>",
    "properties": [{"name":"kiri-sdk-sha256", "value":"<same 64 lowercase hex>"}]
  }
  ```

* Only use this record after independently verifying the read-only SDK bytes and the complete execution environment on **every** eligible ARM64 worker, fixing host/runtime inputs not inside the SDK, and establishing that the scheduler rejects absent, unknown or mismatched properties instead of using a default pool. Revalidate or withdraw the record on changes. Ordinary REAPI capabilities do not attest a worker mount or advertise enforcement of this custom property. The file is the operator's trusted prerequisite, not fresh remote attestation.
* Before any connection (including warm AC reads), the driver compares endpoint, TLS domain, instance, verified measurement and complete property list. Missing evidence, a malformed pin, cross-class instance, extra property or mismatch is a hard failure. Every fixed and graph Action embeds the selected property in REAPI `Action.platform`; both AC and Execute use **that exact digest**. No retry with a different property, identity or namespace. Receipts include `instance` and `action_platform`; use backend evidence to confirm the worker measurement and route. An AC hit is not worker evidence.

The existing locked offline test commands above cover policy rejection, property/key separation, and fixed/graph Action encoding. They do not prove a backend implements SDK routing. The qualification commands below require separate, independently approved runner capacity and values for the selected worker class.

## Prove execution, then distinguish a hit

Only on the authorized client, using a fresh private evidence directory `$E` and installed `$BIN`; retain stdout receipt and exit status separately. Stop on any nonzero exit; do not retry an ambiguous submission as part of the same proof.

```sh
set -eu
umask 077
env -i "$BIN" execute >"$E/execute.json"
env -i "$BIN" expect-cache-hit >"$E/hit.json"
jq -es 'length == 2 and
  (.[0].outcome == "reported-execution" and .[0].execute_calls == 1 and
   .[0].resolution.client_ac == "bypassed" and .[0].resolution.server_cached_result == false) and
  (.[1].outcome == "client-ac-hit" and .[1].execute_calls == 0 and .[1].cas.lookup_attempts == 1 and
   .[1].resolution.server_cached_result == null and .[1].resolution.operation_name_sha256 == null) and
  (.[0].action == .[1].action and .[0].verified_output == .[1].verified_output) and
  all(.[]; .output_path == "fixture.o" and .cas.ac_updates == 0)' "$E/execute.json" "$E/hit.json"
```

`execute` bypasses client AC and forces Execute. `warm` and `expect-cache-hit` first send authenticated GetActionResult keyed by the **actual Action digest**, not the storage recipe index. Validate successful compiler status, the exact single non-executable output file (no extras, directories or links), and its independent control digest/size. FindMissingBlobs must confirm CAS residency; for the fixed fixture the hit is also downloaded and hashed before returning. A verified hit needs no upload or Execute. A gRPC NOT_FOUND from Get permits one ordinary Execute; a valid AC result referencing a confirmed missing output permits one **forced** Execute. A mismatched digest/path, corrupt bytes, denied access, malformed response or timeout is not a miss. If the permitted submission itself returns an unusable result, fail rather than resubmit the fixed action. No local compile, AC write or activation.

`resolution.client_ac` is `bypassed`, `hit`, `miss`, or `evicted`. `resolution.server_cached_result` is **null when no Execute was sent**, otherwise the actual ExecuteResponse flag. A true flag is a `server-cache-hit`, not a client AC hit. A false flag is `reported-execution`, not proof of a physical compile. `warm` accepts any verified disposition. `expect-cache-hit` rejects a noncached execution even if output bytes match; it can submit work on a true miss/eviction. The recipe above requires specifically a client AC hit. Verify server logs: exact Get key on the second invocation, no Execute and no worker start; on the first, match the operation name hash, action digest, pinned worker start/finish and compiler exit. `physical_worker_starts` stays null in receipts: client RPCs cannot establish worker activity or rule out coalescing. Keep evidence private.

## Limits and failure semantics

* Only the embedded `no_std` library compiled to one native object (max 512 KiB). No replay of arbitrary rustc commands, full Cargo graph, proc macros, linker, executable testing, capability negotiation or general worker scheduling. A restricted service that ignores `Action.platform` does not qualify. Only the exact approved output is accepted, even if a different output might be semantically equivalent.
* Upload/download/connect phases each have a 30 s outer limit. Action time limit 30 s; execution session 120 s total including queueing, with 20 s stream idle/open limit. Loss of a known stream on EOF, `UNAVAILABLE` or `DEADLINE_EXCEEDED` may reconnect via `WaitExecution` **for the same operation** up to three times. No operation name, NotFound, denial, wrong operation, wrong result or expired budget: fail, no second Execute, local compile, cache recipe lookup or fallback. The server may continue or complete work after disconnect, client death or deadline; no cancel/admin permission requested. Investigate with operator evidence, not blind resubmission.
* Authorization, scheduling, worker isolation and real execution/cache behavior require server-side proof. This recipe and unit tests are not a benchmark, live interoperability result or qualification of other builds.

## Multi-crate graph qualification (separate opt-in)

Use only authorized spare runner capacity. Apply all the build, trust, single-platform image, endpoint and ACL gates above; do not modify an existing cache endpoint. Keep the approved single-action policy values and pin. The graph additionally requires an operator-owned `graph` control map. No additional service method beyond the single warm fixture, new dependency, credential, or change to normal Cargo unit execution. From the pinned standalone package use the same `run_cargo test --all-targets`, `run_cargo test --features remote-execution --all-targets` and release build commands above. Run those gates before any live qualification.

The fixture is six crates: `leaf → middle → left → answer`, and `shared → left` plus `shared → right → answer`. One producer per node; at most two actions in flight, ordered by longest downstream chain among ready nodes. This is a fixed fixture and an equal-cost critical-path heuristic, not general Cargo graph extraction or a performance claim. The worker receives direct `--extern`s and the full transitive `deps/` rlib directory via Merkle file nodes referencing prior action **results**. The client stages only sources, Directory, Command and Action bytes. It refuses inline artifact contents and will not fetch an rlib even to repair it.

**Independent controls first.** Inside the pinned, networkless worker SDK, as a non-root user, start in a fresh empty private execution root with the same stable sandbox path as the service. Put `$E` at a new absolute path outside that root and mount the reviewed package at `$SRC`. The script needs `/bin/sh`, coreutils, `jq` and the real Rust SDK. It drives rustc sequentially with explicit on-disk rlibs, without Kiri or service access. Repeat in another clean sandbox and compare `graph.json`; do not accept unstable rlibs, mismatched paths or a substituted toolchain.

```sh
G="$SRC/src/execution/graph"
env -i PATH=/usr/bin:/bin /bin/sh "$G/control.sh" "$G/fixture" "$E"
```

On an authorized credential-free native ARM64 control runner with a C linker, validate the **independently built** objects before accepting their pins. Never run a service-supplied object on the client.

```sh
printf '%s\n' 'extern unsigned kiri_graph_value(void);' \
  'int main(void) { return kiri_graph_value() != EXPECTED; }' >"$E/check.c"
cc -DEXPECTED=42 "$E/check.c" "$E/base/answer.o" -o "$E/check-base" && "$E/check-base"
cc -DEXPECTED=112 "$E/check.c" "$E/leaf/answer.o" -o "$E/check-leaf" && "$E/check-leaf"
```

Retain the control evidence. Set `policy.json`'s optional `graph` field to the **contents** of `$E/graph.json`, never pins from service results. It contains `{base:{leaf,middle,shared,left,right,answer},leaf:{...}}` where each value is a SHA-256/size pair. Both controls must match for shared/right and differ for all four leaf-dependent outputs. Each returned action output must match its respective control pin before a downstream action can use it. Only the final object's bytes are client-verified, by reading and hashing from CAS.

**Cold base, then fresh changed leaf.** Use a new dedicated execution instance with no pre-existing graph entries. In one exclusive window on the authorized client, start a new process and new scratch for each command; keep only the service CAS/AC and operator pins between runs. `$R` is a new private evidence directory. `graph-base` bypasses both client and server lookup for every node. `graph-warm` reuses the base input bytes and action digests, explicitly looking up each node before staging; it accepts and reports a verified miss/repair as well as a hit. `graph-leaf` changes only the embedded leaf, enables cache lookup on every node, and requires two hits and four actual misses. A previously populated changed-leaf graph is not a valid fresh trial. Neither mode silently accepts an unexpected disposition.

```sh
set -eu
umask 077
env -i "$BIN" graph-base >"$R/base.json"
env -i "$BIN" graph-warm >"$R/warm.json"
env -i "$BIN" graph-leaf >"$R/leaf.json"
jq -es '(.[0].schedule.jobs | INDEX(.unit)) as $base | .[0].verified_output == .[1].verified_output and
  (.[1] | .execute_calls == 0 and .client_ac_hits == 6 and .cas.lookup_attempts == 6 and
  .server_cache_hits == 0 and .reported_executions == 0 and .cas.read_attempts == 1 and
  .intermediate_download_bytes == 0 and all(.schedule.jobs[]; .action == $base[.unit].action and
    .resolution.client_ac == "hit" and .resolution.operation_name_sha256 == null))' "$R/base.json" "$R/warm.json"
jq -es '
  def units: .schedule.jobs | INDEX(.unit);
  (.[0]|units) as $b | (.[1]|units) as $l |
  length == 2 and .[0].variant == "base" and .[1].variant == "leaf" and
  .[0].execute_calls == 6 and .[0].cas.lookup_attempts == 0 and .[0].reported_executions == 6 and
  .[1].execute_calls == 4 and .[1].cas.lookup_attempts == 6 and .[1].client_ac_hits == 2 and .[1].reported_executions == 4 and
  all(.[]; .outcome == "graph-verified" and .server_cache_hits == 0 and
      (.schedule.jobs|length) == 6 and (.schedule.repairs|length) == 0 and
      .schedule.peak_in_flight == 2 and .intermediate_read_attempts == 0 and
      .intermediate_download_bytes == 0 and .cas.read_attempts == 1 and
      .cas.cas_download_bytes == .verified_output.size and .cas.ac_updates == 0) and
  ($b|length) == 6 and ($l|length) == 6 and
  all($b[]; .resolution.client_ac == "bypassed" and .resolution.skip_cache_lookup and .resolution.server_cached_result == false) and
  all("shared","right"; $l[.].resolution.client_ac == "hit" and $l[.].resolution.server_cached_result == null and $b[.].action == $l[.].action and $b[.].output == $l[.].output) and
  all("leaf","middle","left","answer"; $l[.].resolution.client_ac == "miss" and $l[.].resolution.server_cached_result == false and $b[.].action != $l[.].action and $b[.].output != $l[.].output) and
  .[0].verified_output != .[1].verified_output' "$R/base.json" "$R/leaf.json"
```

Require server evidence matching each operation name hash, action digest and time window: six worker starts on base (one shared); six AC reads and **zero** submissions/worker starts on warm; four changed-leaf starts and **no** shared/right submission/start on the changed-leaf run. Inspect start/end times for actual independent branch overlap; client frontier depth does not prove worker concurrency. Match the client identity's sole BatchRead to `answer.o` in each run, no ByteStream read, no intermediate download and no AC update. Worker-side operand reads are expected. Compare final SHA-256 **and size** to the independent controls. Client counters measure logical verified payloads, not network bytes or server behavior.

**Eviction, not fallback.** The client probes CAS for known prerequisite outputs before a consumer and for `answer.o` before retrieval. A submission rejected with structured REAPI `FAILED_PRECONDITION` can trigger repair only for `MISSING blobs/<hash>/<size>` entries in that action's own closure, all reconfirmed by `FindMissingBlobs`. A final per-item NotFound also requires confirmation. Local closure blobs are restaged; missing producer blobs cause forced producer execution and the original control digest is still required. Admission pauses, in-flight results are drained, and reports are combined before repair. A stale AC payload found during initial lookup is recorded as `client_ac=evicted` and permits only one forced submission in that resolution; this is separate from scheduler repair rounds. Maximum two scheduler repair rounds per graph, ten-minute overall budget, original per-RPC/action limits. Generic preconditions, loss of a known operation, integrity, authorization, transport ambiguity or repeat eviction beyond budget fail closed. An aborted graph may leave already submitted work running. A clean qualification receipt must have **no repairs**; qualify eviction separately with the credential-free synthetic regression tests, not by deleting live objects or changing endpoint permissions.

## NativeLink Cargo final link

**Qualification pending.** `cargo-final-plan` and `cargo-final-execute` target only the
`nativelink-error/tests/error_tests.rs` libtest executable. Dependencies are prebuilt. There is
no remote Cargo graph, remote test execution, or latency comparison here. This repository does
not ship an observed NativeLink command, externs, executable pin, or Bazel result. Do not
substitute the graph fixture, synthesize argv, or infer a Bazel label from the filename.

1. On the authorized native Linux/aarch64 runner, from the pinned Kiri checkout with its
   offline toolchain/deps, run `python3 -I scripts/test_cargo_observe.py`, then the two
   `cargo test` commands and release build at the top of this document. Keep `Cargo.lock`
   unchanged. Record the release binary digest; use its absolute path as `$BIN`.
2. In a separate credential-free, networkless sandbox, use the **same reviewed NativeLink
   revision and source SHA-256 as the Bazel arm**. Record revision, clean tree, lockfile and
   vendored dependency pins, profile/features, explicit target `aarch64-unknown-linux-gnu`,
   actual `cargo -Vv` and `rustc -vV`. Require the verified SDK+runtime to include matching
   std, loader, system libraries and default linker (unlike the object fixture). Both control
   and worker must support a no-environment rustc link at `/opt/rust/bin/rustc` with
   `--sysroot=/opt/rust`. Treat proc macros as executable code: review and pin their origin,
   bytes and runtime dependencies. No secrets, writable SDK, ambient config, nested wrappers,
   network or arbitrary checkout code on the execution client. The observer isn't a Cargo
   sandbox. Audit Cargo config/build scripts before even preparing local dependencies.
3. Prepare the real package's test dependencies with the approved SDK and **identical** Cargo
   settings. In disposable scratch retain the dependency/fingerprint state, making only the
   final test target stale. Use immutable, verified inputs. Establish the exact metadata probes
   your Cargo needs and compiler/cwd from the trusted local build. Write private `REVIEW.json`
   with the base fields `cwd`, `compiler`, `source` (canonical absolute paths), `source_sha256`,
   `sdk_sha256`, `deps` (absolute file path to lowercase SHA-256), `probes` (arrays of exact
   metadata-only arguments). Review *every* `-L dependency` entry, including transitives;
   `.d` and `.rmeta` siblings must also be explicitly pinned and approved for upload. Basenames
   must be unique. For a single dependency root use `deps/`; **never flatten host and target**.
   For the observed ring search shape add both fields described below. Other entries or build steps,
   hidden file/env inputs (`include!`, `env!`, macro reads), unmodeled native libraries or
   unsupported flags are stop conditions. Never edit a live dependency directory to pass.
4. From the approved NativeLink workspace, with the same explicit Cargo profile/features,
   `CARGO_TARGET_DIR`, `CARGO_HOME`, `CARGO_INCREMENTAL=0` and canonical `RUSTC` as preparation,
   run the following. `$WRAPPER` is the absolute installed `scripts/cargo_observe.py` from
   the pinned Kiri source, `$STATE` a new absolute private path outside the checkout. The
   example uses the default test profile/features; if those do not match Bazel, stop and
   reconcile the workload. Keep Cargo stderr private (it may print raw argv).

   ```sh
   umask 077
   "$WRAPPER" init "$STATE" "$REVIEW"
   KIRI_OBSERVE_STATE="$STATE" RUSTC_WRAPPER="$WRAPPER" cargo test \
     --locked --offline --no-run --target aarch64-unknown-linux-gnu \
     -p nativelink-error --test error_tests
   ```

   Cargo must **fail** because the wrapper returned 86 rather than compiling. After Cargo
   exits and all wrappers drain, require exactly one matching candidate and no refusal. Review
   candidate argv against the actual successful control build, exact externs, proc macros,
   SDK, and effective environment. If any assumption is unproved, discard the session.
   `"$WRAPPER" finish "$STATE" "$REVIEWED_CANDIDATE_SHA256"` publishes `observation.json`;
   that digest is the operator's reviewed candidate pin, not authorization to run. No final
   invocation (fresh target), other required compile, or unsupported probe means no capture.
5. Independently provision the verified SDK route, existing fixture control and mTLS role
   above. Root-install the approved private observation bytes as
   `/etc/kiri-rustc-re/cargo-observation.json` and source/dependency **regular copies**, each
   named by its lowercase SHA-256 in `/etc/kiri-rustc-re/cargo-blobs/`. Same ownership and
   no-write rules as policy; no symlinks/hardlinks to writable checkout files. Nothing scans
   a checkout at plan/execute time. Add `cargo_final` to `policy.json` with `observation`
   set to the exact observation `{ "hash": ..., "size": ... }` and `action`, `executable`
   omitted. As the unprivileged client, `env -i "$BIN" cargo-final-plan > "$E/plan.json"`
   must succeed without service access. Inspect the normalized **array** of arguments, root,
   command, SDK property and action digest. Only the single link output is requested, not
   Cargo diagnostics/dep-info; source, search and output paths are normalized. Never feed
   raw observed argv to a shell. Unsupported shape is a missing contract, not a local fallback.
6. In an independent credential-free control sandbox of the *exact* worker SDK/runtime, put
   just the reviewed source at `nativelink-error/tests/error_tests.rs` and each pinned file
   in its mapped directory (`deps/` for the single-root shape; see below for ring), verify
   hashes, and use that root as cwd. Replay the reviewed plan
   with an empty environment and no shell interpretation:

   ```sh
   python3 -I -c 'import json,os,sys; a=json.load(open(sys.argv[1]))["arguments"]; os.execve(a[0],a,{})' "$E/plan.json"
   sha256sum error_tests; stat -c %s error_tests
   ./error_tests --list; ./error_tests
   ```

   Repeat in a clean matching sandbox, including stable execroot mapping. Require reproducible
   executable hash+size and the same nonempty test names/outcomes as the original successful
   Cargo test harness. Record both. Root-install **only then** the reviewed `plan.action`
   digest in `cargo_final.action` and the independent binary hash+size in
   `cargo_final.executable`. Never learn the control pin from the RE response.
7. On the authorized client only, in the agreed service window, run once:

   ```sh
   env -i "$BIN" cargo-final-execute > "$E/receipt.json"
   jq -es '.[0] as $p | .[1] | .action==$p.action and .input_root==$p.input_root and
     .command==$p.command and .action_platform==$p.action_platform and .observation==$p.observation and
     .scope=="cargo-final-link-prebuilt-dependencies" and .output_path=="error_tests" and
     .execute_calls==1 and .resolution.client_ac=="bypassed" and .resolution.skip_cache_lookup==true and
     .resolution.server_cached_result==false' "$E/plan.json" "$E/receipt.json"
   ```

   Compare `verified_output` to the independent pin and correlate operation hash/action with
   **one actual SDK worker start**. The client downloads and hashes the executable in scratch;
   it does not run or export service-returned code. Separately require the Bazel RE run's
   *actual* label/action log, same pinned source, matching target/compiler/platform, reviewed
   features/dependencies and identical test inventory/outcomes; exclude local fallback and
   cache-only results. If Bazel or Cargo evidence is missing, report that arm unqualified.
   Even with both receipts this is a final compiler-action comparison, **not cold graph parity**.

### Ring 0.17.14: three reviewed roots

**Seeded recipe hold (ops `5986806`): do not start a build or RE trial.** The inventory
includes 25 host proc-macro `.so` files. They execute *inside rustc*, before linking. No
operator approval boolean, hash list, ELF class, `ldd`/`DT_NEEDED` listing or successful
control replay establishes their behavior. The observer and action planner refuse them;
the legacy single-root shape is not a workaround.

To lift this gate, a separate reviewed contract must bind each library's bytes to its actual
Cargo producer record (package/source, target kind `proc-macro`, features/profile, host
compiler/SDK and build inputs), and bind the transitive loader/runtime closure to immutable
paths and bytes. It must also bind an enforced worker **and control** sandbox: no network or
ambient mounts, credentials, config, environment, filesystem reads, helper processes or
nondeterministic observations outside the declared model. Trace evidence may identify needed
inputs but cannot replace enforcement. These requirements are not implemented or attested by
this pin. If any observation cannot be modelled and sealed, keep the target refused.

Only after the complete frozen recipe is representable should ops run **two fresh builds**
with the same policy and independently compare all dependency digests, the executable digest
and size, and the same 14 fresh test outcomes on each. A seeded recipe is not a result.
Authorize real RE separately after these checks; do not infer a warm or cold graph result.

Use this extension only for the observed two Rust dependency search paths and **one** ring
native search path. In the private review, add `roots` with keys `target`, `host`, `native`
whose values are canonical absolute, pairwise disjoint directories on immutable mounts.
In `native`, map the canonical absolute path of each of these files directly under the
native directory to its independently verified lowercase SHA-256:

- `libring_core_0_17_14_.a`
- `libring_core_0_17_14__test.a`

For the frozen seeded recipe, `native` must **also** pin all 24 loose object siblings by
canonical absolute path. Install their blobs exactly as for archives. Before planning, set
`policy.json` → `cargo_final.ring_objects` to the independently reviewed map of the 24 exact
basenames to lowercase SHA-256 from the frozen build inventory, not from the observation or
worker. The 24 names and pins must match in both directions. A missing catalogue does not
authorize even one loose object; an installed catalogue does not authorize an archives-only
observation. Each loose input must be a regular, nonempty AArch64 little-endian ELF64 ET_REL
object, at most 16 MiB. Keep it at `ring-native/<basename>` for controls. Preserving bytes as
inputs adds **no** object or library to the link command.

`deps` still pins every entry directly under each dependency root by **full path**. The
observer checks all three directories at capture and again at finish; the rooted observation
retains these absolute keys as private evidence. The RE action contains only `target-deps/`,
`host-deps/`, `ring-native/` and the package source. Preserve basenames and types; install both
archive blobs alongside the other digest-addressed inputs. The planner maps each `--extern`
by exact path and each typed `-L` once, in observed order. It does not inject `-l`: native
requests may be in rlib metadata. Explicit `-l` requests, if present, must name one of the two
static libraries. No other `-L`, user linker arguments or environment are forwarded.

**Resource admission is separate from semantic admission.** The 519 target + 158 host
entries fit the rooted count limits (576 and 192 respectively); the legacy limit stays at
512. Count the source, every dependency entry (even repeated content), archives and loose
objects toward one **512 MiB input budget**; no individual file may exceed 128 MiB (16 MiB
for a loose object). Independently measure the frozen inventory's actual file sizes and total:
a passing count is not evidence that the bytes fit. The private observation is capped at
1 MiB, and the total additional encoded CAS directory/command/action payload at 4 MiB.
The client admits each file read against its remaining byte allowance, stages at most
516 MiB of distinct CAS payload in private scratch, and releases those bytes before the
bounded CAS batch/stream uploader reads from disk. These are payload bounds, not a process
RSS promise. Account separately for the existing verified output (up to 256 MiB in scratch),
transport buffers, allocator overhead and worker/toolchain resources. Do not lift limits or
omit files to pass. If the measured closure exceeds a budget, retain the refusal and the
required bytes; any larger envelope or streaming implementation needs a separate review.

Linux code-only checks (no NativeLink build, no endpoint): `python3 -I scripts/test_cargo_observe.py`
and `cargo test --locked --offline --features remote-execution --lib`. These synthetic
checks do not unblock the seeded builds or establish the 14 outcomes.

For the independent control in step 6 use the same three directories and no others. Record
ring's locked source/version, build-script output, compiler/archiver/SDK provenance, names,
SHA-256 and size. Inspect member headers (`ar t` and `readelf -h` in the trusted SDK); only
self-contained GNU ar archives with little-endian ELF64 AArch64 relocatable objects qualify.
Compare the successful Cargo build's library resolution with the normalized control using
an operator-side file-access trace in the sandbox. Prove non-SDK link inputs come only from
these verified files, including implicit requests from rlib metadata. Bundled members are not
evidence that an external `.a` was read. The SDK's linker, startup objects and runtime must be
immutable on the qualified route, with no matching ring fallback installed. Unknown resolution,
an ambient library, or unstable executable bytes means **no action approval**.

**Stop conditions for this pin:** unlisted siblings (including any loose object outside the frozen catalogue), duplicate dependency basenames even with identical bytes, thin/non-object
archives, dynamic or untyped link requests, and *all* `.so` files in rooted observations.
An actual host proc macro needs a separate contract binding a Cargo `proc-macro` artifact
record, its bytes, SDK and runtime dependencies; a `.so` filename and hash alone aren't that
contract. Do not copy a subset of a directory and pretend it was the observed closure. If
refused, retain the first mismatching role/type and request a reviewed extension; do not
switch to the single-root schema or modify the observation. No plan, executable, paired
Bazel result, or cold-graph result has been established by adding this admission shape.
