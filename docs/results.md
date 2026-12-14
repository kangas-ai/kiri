# Kiri qualification results

[How to reproduce the fixture](qualification.md) · [How to read timings](performance.md) · [Architecture](architecture.md)

## 2026-12-14 — ripgrep: matched local edits

On Linux ARM64, Kiri `4e59f958`, ripgrep `3e85c6c1`, Rust 1.100.1, 16 jobs, default features and the dev profile, `local --cargo-owned` matched plain Cargo on all 603 named outcomes (386 integration and 217 library tests). The original config and lockfile stayed in place. Each edit arm had its own parent-primed target; setup is excluded from edit wall. One observation per case, not a timing distribution.

| Input | Kiri local | Retained Cargo | Clean Cargo | Compiler calls: Kiri / retained / clean |
|---|---:|---:|---:|---|
| No edit | 1.4 s | 0.9 s | — | 0 / 0 / — |
| CLI edit, expected failure | 3.0 s | 2.3 s | 14.0 s | 2 / 2 / 64 |
| CLI edit and updated expectation | 2.9 s | 2.5 s | 13.8 s | 2 / 2 / 64 |
| Library edit | 3.9 s | 3.5 s | 13.8 s | 4 / 4 / 64 |

Only `feature::f1404_nothing_searched_warning` failed in the deliberate red case. The observed CLI behavior also matched. Kiri did not remove work relative to retained Cargo; it added 0.4–0.7 s on these edits. This is host-local Cargo freshness, not shared artifact reuse or remote execution.

## 2026-12-14 — NativeLink: identical restore versus changed revision

Kiri `f3f06c8`, NativeLink `f22e642`, Linux ARM64, Rust 1.97.1, 16 jobs, `smol` profile. Compilation was local; NativeLink supplied storage only. A writer published 1.52 GB after 717 compiler calls in 211.9 s. An independent empty-target reader restored the same revision in **9.3 s, zero compiles**. Stock nextest 0.9.152 then ran **2,042 tests successfully, 11 skipped, in 43.9 s**, with no Cargo or compiler invocation. This run used an adapter derived from native Cargo metadata, matching runtime libraries, source paths and writable working directories; it was not a standalone nextest export. Kiri's own sandboxed launcher did not complete that suite: a MongoDB fixture attempted a network download.

With only the parent seeded, an application comment edit **missed the entire final-result entry: 717 compiles, 209.0 s to build, 253.4 s through the fresh verdict**. This pin did not reuse intermediate dependencies in this workflow. The 9.3 s identical restore is not a changed-build speedup.

For context, Bazel 9.3.1 with NativeLink storage took 351.9 s to seed `build //...` and 66.5 s to restore it (3,022 cache-served actions). Its fresh test run passed all 2,027 cases shared with the Cargo control; three Cargo-only programs accounted for the other 15 passing cases. Bazel built different products with different profile and lint settings. Its edited builds retained a local output base. **These are not paired speed ratios.**

## 2026-12-14 — Parent reuse on a small fixture

Experimental PR #16 pin `8793c284`, isolated ARM64 SDK with Rust 1.94.0: after an app comment edit, the parent-seeded workspace compiled three units and restored one verified library; clean Cargo compiled four. Changing the library itself restored none and compiled four. Exported payloads and fresh verdicts matched, including the deliberate failed test. The seeded app edit took **9.75 s versus 8.5 s clean**. One avoided compile did not amortize setup on this fixture. This is not a NativeLink result; at that pin the targeted fixture passed but strict Clippy did not.

## 2026-12-14 — Live remote execution on ARM64

Using the experimental `kiri-rustc-re` driver (`f3f06c8`) and NativeLink (`f22e642`), one uncached compiler action produced a 1,064-byte object matching the independently built control. The warm lookup returned the same object with no submission and no worker start. On the fixed six-action graph, worker starts were **6 cold, 0 warm and 4 after a leaf edit**; the two unaffected actions hit. See the [control and worker evidence requirements](rustc-execution.md). This qualifies the fixed workloads, not general remote Cargo builds. On NativeLink's real `error_tests` harness the initial Kiri trial stopped before execution on unmodeled native archive inputs; there is no Kiri-versus-Bazel RE timing for that target here.

## 2026-12-14 — Planner and Cargo correctness

[Revision `7ddb387`](https://github.com/kschzt/kiri/tree/7ddb387f9ce6df06cfd912c69f2459e9182fa580) passed the Linux ARM64 all-targets suites in three configurations: default, `remote-execution` and `offline-proof`. Both release binaries (`cargo-kiri` and `kiri-rustc-wrapper`) built successfully.

All nine planner tests passed, including rejection of a cache hit with the right leaf recipe but the wrong execution identity. In the [Cargo exercise](learn.md), the old executable still passed after a source edit. Fresh Cargo rebuilt the program and it failed as expected. The distinction matters: running a test again is useful only if the executable reflects the current inputs.

The two sealed native-cache fixtures and four offline SDK fixtures also passed. The [four-arm comparison](performance.md) passed four tests on synthetic records. **These are correctness results, not measured speedups.** No remote worker was used, and Clippy was unavailable on this runner.

## 2026-12-13 — Local disk cache

**A fresh reader ran tests without compiling.** On a three-crate fixture, the reader didn't need the intermediate libraries at all. On a larger workspace, the reader reproduced the same failures as an uncached Cargo run. Neither experiment measured remote caching or remote execution.

### Three-crate fixture: passed

The tested source matches [the initial public snapshot](https://github.com/kschzt/kiri/tree/8c27ac4afb). On Linux ARM64 with Rust 1.94.0, the default all-targets tests passed 11/11. With `offline-proof`, 11 passed and one integration test was ignored by default. Running that test separately passed in 84 seconds, including setup and multiple scenarios.

The [integration test](../tests/offline.rs) left only the final action entry, manifest and executable in the store. A new reader made **one lookup and two object reads**, with no intermediate reads, compiler invocations or uploads. The test program ran and passed. Changing a leaf so the assertion should fail produced a fresh failure on restore, just as it did under Cargo. Missing and corrupt objects were rejected.

### Workspace: failure parity passed; full suite incomplete

This diagnostic used an unpublished development build, a private workspace and `test --workspace --tests`. Both runs used the same source, isolated Linux ARM64 SDK, Rust 1.94.0 and three Cargo jobs. The reader started with the local disk store but no retained build target. The control ran uncached Cargo through the proof harness, not a bare Cargo command.

| Observation | Uncached control | Local cache hit |
| --- | ---: | ---: |
| Wall time through failure | 1,886.9 s | 36.3 s |
| Compiler invocations | 330 | 0 |
| Test results compared | 1,812 | 1,812 |
| Failures | 21 | 21 |

The recipe, artifact inventory and test-result digests matched. The reader retrieved 2.18 GB of payload. A separate restore reported artifacts ready in 7.3 seconds, **before** running tests. That is not the wall time in the table.

The observed wall-time ratio was about **52× for this one partial run**. Other work overlapped the control. Both runs stopped early, and neither measured retained-target Cargo. This is evidence that the cached programs reproduced the failures, not an estimate of typical speedup.

The SDK lacked Git and could not resolve `localhost` despite working loopback. A separate test also reported `Text file busy`. The next check is to repeat the writer, fresh reader and control with the corrected SDK and require a passing suite. A separate library test run also stopped early (908 passed, 35 failed, 3 ignored); it is not included in the table.

### 2026-12-13 — Library follow-up: seven failures remain

With Git and local hostname resolution available in the sealed SDK, the same library test target went from 908 passing and 35 failing to **936 passing and 7 failing**, with 3 ignored in both runs. These are individual runs, not a timing comparison.

Five failures reported a missing process counter from `/proc/stat`, which the sandbox masks. Another test tried to create a nested user namespace, which the sandbox disables. The seventh reported an interrupted system call; the cause is unresolved. The restrictions remain in place. The initial run had no matched control.

### 2026-12-13 — Library follow-up: comparison failed

The automated comparison rejected the cache hit and uncached control: it counted 960 and 961 result lines respectively. The hit compiled nothing; the control made 107 compiler invocations. Both runs failed.

In two more pairs of runs, we compared individual test names and outcomes directly. Both controls and the first hit agreed on all 946 tests (936 passed, 7 failed, 3 ignored). The second hit had 934 passes, 9 failures and 3 ignored tests. The automated counts differ from the per-test counts, and the extra failures remain unexplained. We haven't established equivalence.

## 2026-12-13 — Remote execution prototype: offline tests passed

An unpublished development build passed 13 tests with default features and 31 with `remote-execution` enabled. Both release binaries built on Linux ARM64 with Rust 1.94.0, a fresh target directory and the locked dependencies. Each configuration ran once, without network access. No worker ran a compilation, so these results don't establish remote execution or live cache hits.

## 2026-12-13 — Workspace benchmark: first sample rejected

The local cache writer published its outputs, but the benchmark rejected an unexpected library. The harness counted nine explicit workspace members. `cargo metadata --no-deps` reported ten: an in-tree path dependency was also a workspace member. The corrected comparison must check that library in every build, not discard it. The rejected sample isn't a timing result.

## 2026-12-13 — Local application builds: five preliminary runs

We built one application at an unchanged revision on a Linux ARM64 host with three Cargo jobs. Each repetition used a new local store. A fresh reader process restored the writer's output into a new destination on the same host. We alternated whether Cargo or the unpublished Kiri build ran first.

| Operation | Median command time | Range |
| --- | ---: | ---: |
| Cargo, empty target | 75.102 s | 74.973–75.580 s |
| Cargo, retained target | 9.369 s | 9.335–9.382 s |
| Kiri, build and publish locally | 76.828 s | 76.504–79.883 s |
| Kiri, local restore | 0.946 s | 0.939–0.948 s |

Publishing took 2.3% longer than the empty-target Cargo command. The restore took less than a second **inside the harness**, but about six seconds including the source snapshot and preflight. The harness ran both Cargo commands in one invocation, so we don't have a separate end-to-end retained-target time.

All five repetitions matched on build inputs and projected target inventories across all four states. Each Kiri reader matched its writer's recipe, manifest and inventory, with zero compiler invocations, probes, intermediate unit reads or uploads. Retained-target Cargo rebuilt one of 402 units every time. **This wasn't a comparison against a Cargo no-op.**

A follow-up Cargo fingerprint trace showed why the application rebuilt. Its build script watched a generated permissions directory that it also updated. Cargo saw the directory as newer than the script output, reran the script and rebuilt the binary. The retained-target timing reflects this application behavior, not a general advantage over warm Cargo.

Across the five independent cold builds, all 86 output paths matched. Only `kiri.inventory` differed, and only in `omitted_bytes`, a count of bytes excluded from the published outputs. That changed the manifest digests. The binaries, libraries and other published build outputs were byte-identical across these runs.

## 2026-12-13 — Ten-member workspace: first verified local restore

After correcting the harness, we checked the ten workspace members against Cargo metadata and required the fixture library in the build output. In one Linux ARM64 run with three jobs, the unpublished Kiri build ran `build --workspace --all-targets` and published 107 payload objects totaling 4.84 GB to a fresh local store.

| Observation | Cold build and publication | Local restore |
| --- | ---: | ---: |
| Command time | 480.295 s | 32.073 s |
| Wall time including harness setup | ~488 s | ~40 s |
| Compiler invocations | 353 | 0 |
| Compiler probes | 5 | 0 |

The reader matched the writer's recipe, manifest and inventory. It read no intermediate units. This is one writer/reader pair, not a comparison with plain Cargo. Neither build experiment measured edits, test execution or a remote cache.

## 2026-12-13 — Five matched local runs on the ten-member workspace

**Keep a warm Cargo target when you have one.** On unchanged source, restoring 4.84 GB with an unpublished Kiri build was 13.4× faster than building from scratch, but took 81× as long as letting Cargo reuse its existing target.

| `build --workspace --all-targets` | Median command time | Range |
| --- | ---: | ---: |
| Cargo, empty target | 424.477 s | 422.138–431.184 s |
| Cargo, retained target | 0.392 s | 0.391–0.394 s |
| Kiri, cold build and local publication | 480.009 s | 473.038–491.655 s |
| Kiri, local restore into an empty destination | 31.691 s | 28.132–32.245 s |

We alternated order on one Linux ARM64 host with three build jobs. Each repetition used a new store. A separate reader process on the same host restored the outputs without compiler calls, probes or intermediate unit reads. Including harness setup, the restore took about 40 seconds. Cold publication added 13% over empty-target Cargo by command time.

All four output inventories matched in each repetition, and each reader matched its writer's manifest. Cargo reported all 341 units fresh on every retained-target run. This measures neither source edits nor remote caching.

## 2026-12-13 — Local SDK prototype: synthetic test passed

One offline regression test passed on Linux ARM64 with Rust 1.94.0. It checked that two builds from equivalent synthetic inputs produced the same SDK identity and that the prototype rejected tampering. The unpublished release binary built successfully. Its `sdk doctor` command detected bubblewrap and an unprivileged user but reported `sandbox_qualified: false`. No real SDK was installed or used to compile a project in this test.

## 2026-12-13 — Focused offline checks on Linux ARM64

We tested separate unpublished development builds with Rust 1.94.0, no network and a fresh target per revision. The initial failures below were assertion failures, not build or setup errors.

- **Planner:** Two new tests initially failed because an edit invalidated an unaffected unit. Both passed after the change, alongside seven demand tests. The edit comparisons used a model, not a real workspace build.
- **Local storage:** Five new tests failed before the change and passed afterward. They cover verification during transfer, corrupt objects, writable aliases, linked files and partial exports. The existing SDK-backed test covering cold builds, hits, a library edit and fresh failures also passed. We haven't remeasured workspace restore time with this change.
- **Ordinary checkout:** One unprivileged test passed for retained targets, dirty inputs and fallback on a simple package without a configured cache policy.
- **Remote execution:** All 34 tests with the feature enabled passed offline. No live worker was contacted.

## 2026-12-13 — An application edit reused both libraries

In a three-crate fixture, we changed only the application's test assertion to expect 8 instead of 7. A stale executable would have passed. An unpublished Kiri build ran offline on Linux ARM64 with Rust 1.94.0 and a local store.

| Operation | Compiler invocations | Test result |
| --- | ---: | --- |
| Initial Kiri calibration and publication | 6 | Passed |
| Edited application, fresh Cargo target | 3 | Failed as intended |
| Edited application, read-only lookup before publication | 0 | Miss, no test launched |
| Edited application, Kiri reusing both libraries | 1 | Failed as intended |
| Edited application, Kiri final hit | 0 | Failed as intended |
| Original application, Kiri final hit | 0 | Passed |

Both hits ran the test again. A separate comparison also passed: the planner's retention predictions matched byte comparisons of cold Cargo products across the fixture edits. These are correctness checks, not a timing comparison against retained Cargo or evidence of registry dependency reuse.

## 2026-12-13 — Cache publication against an in-memory REAPI peer

Five transport assertions failed on the baseline and passed on the updated development build. We ran both offline on Linux ARM64 with Rust 1.94.0 after correcting a missing dependency edge in the test lockfile. The initial locked runs stopped before executing any tests.

For a small publication (240 payload bytes), the peer saw one `FindMissingBlobs`, one `BatchUpdateBlobs` and one `UpdateActionResult`. When the peer acknowledged only part of the upload, Kiri sent no action-cache update. A read-only client attempting to publish made no calls. With 32 concurrent storage requests, the client peaked at eight in-flight calls.

The combined build also passed the Cargo output comparison and both SDK-backed edit fixtures. This measures protocol behavior, not network latency, live cache compatibility or remote execution performance.

## 2026-12-13 — Reusing a locked registry dependency after a library edit

A development build initially rejected a Cargo metadata input from a vendored registry crate. After adding separate verification of the crate's `.rmeta` and `.rlib` outputs, five unit tests and the unchanged integration fixture passed offline on Linux ARM64 with Rust 1.94.0.

With `itoa` 1.0.19 vendored, fresh Cargo compiled four units. Initial Kiri capture and replay took eight compiler invocations. After editing a local library, fresh Cargo again compiled four units; Kiri compiled two, reusing the registry dependency and the unchanged sibling library. The edit read two unit blobs (279,426 bytes), or five objects (287,635 bytes) including cache bookkeeping. Both revisions then restored without compilation.

A bad lockfile and missing inputs prevented publication. Separate dynamic build-script and procedural-macro examples delegated edits to Cargo with no intermediate unit reads. This is one local fixture, not a speed comparison or general registry support.

## 2026-12-13 — Native Cargo wrapper: pass-through only

An opt-in `RUSTC_WRAPPER` prototype built successfully in release mode. All three offline tests passed on Linux ARM64 with Rust 1.94.0. They checked raw OS arguments, compiler probes and errors, and ordinary `cargo test` behavior across cold builds, warm targets and edits. The same warm test executable produced a fresh failure when its runtime input changed.

Cargo still controlled recompilation. The wrapper did not read or publish cached artifacts, and these tests do not establish a speedup.

## 2026-12-13 — Reusing retained outputs without fetching them again

On Linux ARM64 with Rust 1.94.0, both new checks initially failed because the retain option was unsupported. The updated development build passed seven local storage tests and three SDK-backed integration tests, including nine expected refusals of invalid reuse attempts.

For a small workspace build, ordinary restoration read seven objects and copied 20,811 bytes. Each of two retained hits read only the 1,181-byte manifest from the cache, hashed all 20,811 bytes already on disk and wrote no payload bytes. Total times were 4.712 and 4.542 seconds versus 4.726 seconds for one ordinary restore. This demonstrates less copying, not a meaningful speedup.

The retained test executable still needed a private copy. Kiri verified and staged 6,384,360 bytes, launched the test again and reproduced the expected failure without fetching executable bytes from the cache.

## 2026-12-13 — SDK discovery on two real workspaces

An unpublished Rust prototype passed both offline SDK tests on Linux ARM64 with Rust 1.94.0, including reproducibility and tamper checks on synthetic supplies. We then ran `sdk checkout` against two real workspaces without executing their build scripts.

| Workspace | Local packages | Locked registry checksums | Local build scripts |
| --- | ---: | ---: | ---: |
| Root | 11 | 264 | 4 |
| Desktop application | 2 | 466 | 1 |

Discovery flagged four possible native requirements for the desktop application: GTK 3, JavaScriptCoreGTK 4.1, libsoup 3 and WebKitGTK 4.1. These are leads for verification, not a resolved list of dependencies. The doctor reported `sandbox_qualified: false`. Neither workspace was built or tested with a newly assembled SDK in this experiment.

## 2026-12-13 — Retained outputs on the ten-member workspace

**Reusing Kiri’s own outputs cut command time by 54%, but retained Cargo was still 34.6× faster.** We repeated `build --workspace --all-targets` on unchanged source with an unpublished development build, Linux ARM64, Rust 1.94.0 and three jobs. All 17 commands matched the normalized artifact inventory.

| Operation | Median external command time | Range |
| --- | ---: | ---: |
| Kiri, restore to a fresh destination | 30.034 s | 29.983–30.055 s |
| Kiri, verify retained outputs | 13.776 s | 13.766–13.793 s |
| Cargo, retained target | 0.398 s | 0.395–0.415 s |

One Kiri seed (478.378 s) supplied five pairs of fresh reader processes, alternating which operation ran first. A separate Cargo seed (418.397 s) preceded five retained commands, each with all 341 units fresh. Seeds are not in the medians. External command time includes process teardown but excludes shared setup and separate inventory validation (about 3 s per Kiri command and 6 ms per Cargo command).

Neither Kiri reader compiled anything. Ordinary restoration read 108 objects and copied 4.84 GB. Retained reuse fetched only the 54,039-byte manifest and wrote no payload, but still read and hashed all 4.84 GB locally. The scratch filesystem was RAM-backed and the page cache warm. These are not disk throughput, network or changed-source measurements.

## 2026-12-13 — Project-local Cargo integration

Five offline tests passed on Linux ARM64 with an unpublished wrapper build. A fixture enabled the wrapper, ran ordinary `cargo build` and `cargo test`, then disabled it. Conflicting configuration and user edits were preserved. The wrapper still delegates compilation to the original compiler without caching. No host configuration changed.

## 2026-12-13 — Vendor inventories for two real workspaces

Both exact dependency sets initially failed because upstream crates included package-root `.cargo/config.toml` or `.cargo/audit.toml`. A regression test reproduced the refusal. The updated development build passed all three SDK tests. It hashes these checksum-listed files as data without loading them as configuration.

The same unmodified copies then produced inventory proposals for 264 and 466 packages. Both workspaces rejected the combined directory and each other’s dependency set. These copies came from one source. Independent verification, SDK assembly and real builds remain unproved.

## Reading future entries

Each entry should identify the tested revision or development status, workload, cache state, timing boundary, sample count and correctness checks. Keep failed attempts alongside follow-ups. A remote result needs independent retrieval evidence; a speed comparison needs matched workloads and repeated runs.
