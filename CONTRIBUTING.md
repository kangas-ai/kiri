# Contributing to Kiri

A useful first report is a small example where Kiri and Cargo disagree: change one input so a test should fail, and show whether the restored executable still passes. Kiri hasn't selected a license yet; please start with a report or design discussion rather than submitting code until contribution terms are clear.

## Find the rule you're changing

| What must stay true | Where the decision is made | Test to start with |
| --- | --- | --- |
| A final hit requests only the named output, not its dependencies. A build key includes the actual dependency artifacts, not just their recipes. | [`Plan::observe`, `ready`, `execution` and `downloads`](src/lib.rs) | [`a_final_hit_only_reads_its_requested_output` and `execution_includes_concrete_dependency_outputs`](tests/demand.rs) |
| A changed input rules out its consumers too. A missing file and a present, empty file are different inputs. | [`CapturedInputs::basis` and `Plan::retained_from`](src/lib.rs) | [Cold Cargo comparison](tests/cargo_invalidation.rs) for actual products; [invalidation model](tests/invalidation.rs) for incomplete evidence. |
| A local target is a directory, not permission to skip Cargo. An ordinary wrapper call must preserve compiler behavior. | [`checkout::run`](src/checkout.rs) selects the target; the [wrapper entry point](src/bin/kiri-rustc-wrapper.rs) executes the next command. | [`checkout_dirty_retained_and_fallback`](tests/checkout.rs); [`probes_and_compiler_errors_match_direct_rustc`](tests/native_wrapper.rs). |
| Only a writer may publish. Don't advertise a result before its blobs are available. | [`Remote::publish_files`](src/remote.rs) | [`publication_has_one_missing_query_and_no_ac_after_partial_cas`](src/remote/transport_tests.rs) checks which requests actually reached the in-memory peer. |
| Never run missing or corrupt bytes. Even a valid final hit must launch the test rather than reuse a pass. | [Disk store](src/disk.rs) verifies bytes; [the request driver](src/main.rs) validates the manifest and launches the program. | [`cold_hit_leaf_failure_and_integrity`](tests/offline.rs) removes intermediates, changes a leaf, then removes or damages final objects. |

## Run the checks that fit your change

Use Linux ARM64 and the [pinned development toolchain](rust-toolchain.toml). The minimum supported Rust version stays at 1.94. From the repository root with rustup:

```sh
rustup show active-toolchain
cargo fetch --locked
cargo test --locked --offline --all-targets
cargo test --locked --offline --all-targets --features offline-proof
```

Only setup needs network access if the toolchain or crates aren't already available. These suites **skip ignored tests**. For a host-target change, use the [checkout test](docs/checkout.md#qualification); for a restore or native-cache change, use the [corresponding sandbox gate](docs/qualification.md). A passing planner test is not a storage or compiler integration result.

## Send a reproducible report

In a [public issue](https://github.com/kschzt/kiri/issues), include the revision, OS/architecture, toolchain, sanitized command, changed input, expected result and actual result. Say what persisted between processes: a Cargo target, a local artifact store or a shared cache. For a reuse change, include a case that must **not** hit and compare the verdict with uncached Cargo. For a speed claim, count the work removed and compare with retained-target Cargo as well as an empty target; see [timing boundaries](docs/performance.md).

Use synthetic inputs. Don't post raw logs, environment dumps, private source, paths or credentials, or details of an exploitable vulnerability in a public issue.

## Updating Rust

Track releases of stable Rust, including patches. Compare `pkg.rustc.version` in the [official stable manifest](https://static.rust-lang.org/dist/channel-rust-stable.toml) to the exact channel in `rust-toolchain.toml`. Open one change per newer release, never switch the pin to a floating channel. Keep the minimum in `Cargo.toml` and the benchmark baseline independent.

Require both compatibility jobs on both architectures, strict linting on the new pin, and the compiler-switch check. That check keeps Cargo fixed while changing rustc, then switches back. Each compiler must build once and reuse only its own target. This checks local checkout partitioning, not SDK cache safety. Before promoting a new SDK, independently rebuild it, check the digest changed, and verify that an old publication misses under the new SDK. Keep the old SDK available for rollback and matched benchmarks.
