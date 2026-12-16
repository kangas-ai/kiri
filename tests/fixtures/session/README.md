# Single-Cargo session controls (development fixture)

`accept.py` constructs a two-package, offline-only workspace in a new private temporary directory. A real build script generates a dependency constant under `OUT_DIR`; a relatively expensive const evaluation in `session-core` consumes it; one integration harness calls the library. Two ordered filters select the semantic check and the check that reads a fresh per-run challenge. An unselected third test would panic. This is a functional fixture, not a representative benchmark.

Run the clean controls first:

```sh
python3 -I tests/fixtures/session/accept.py \
  --cargo "$(rustup which cargo)" --rustc "$(rustup which rustc)"
```

On Linux, add `--trace` to independently observe the complete local process tree with `strace -ff`. It must be possible to trace every child; missing/ambiguous records do not establish a skip. Use **real** pinned native toolchain paths, not rustup shim paths. Do not compare traced timings with untraced controls.

To qualify a candidate, append `-- /absolute/path/to/fixture-adapter` (and optional fixed prefix arguments) after the options. The adapter receives the same `test --locked --offline ...` arguments as the control. It should exec the actual release client in the current workspace, configuring its real store/role from `SESSION_STORE` and `SESSION_PHASE`. It must route `SESSION_TEST_FILE` to the fresh harness as a runtime input, and keep Cargo's home and target in the supplied paths. Do not shell out to Cargo to precompute metadata. Do not simulate a restore, cache stdout, or pre-seed using child products. This adapter protocol is test-only; there is no corresponding public session command guaranteed on main today.

| Phase | Expected behavior |
| --- | --- |
| `parent` | Empty store/target; real library compile; both checks pass. This arm alone may seed the parent's namespace. |
| `edited` | Unrelated tracked-input analogue changes; empty home/target; fresh copy of the parent's store. One Cargo exec, no emitting `session_core` rustc, both checks pass. |
| `changed-core` | Change the compiled library's arithmetic result only. Rebuild the library; `first_value` must fail by name and `second_runtime` pass. |
| `changed-generator` | Change only the build script's input. A stale library would pass incorrectly; rebuild and report the same named failure as clean Cargo. |

Every arm has its own challenge, fresh checkout, new empty target and Cargo home, no injected compiler epoch, and pinned source mtimes. Absolute workspace paths are held constant and the clean controls run before candidate publication. Candidate arms get a fresh independent store copy, never another child's store. Use an isolated client configured for a local private store only; this fixture does not police arbitrary external services or serve as a sandbox.

The fixture checks the independent clean harness SHA-256, exact exit and both fresh named verdicts. Successful local `execve` events are counted, distinct from failed attempts and version/print probes. No `--trace` means launch counts are explicitly **unverified**. The report does **not** by itself prove which parent product was opened, network execution, or immutable custody: collect the candidate/store receipt and an actual downstream-open trace separately. The retained per-arm logs are fixture evidence only (the driver prints the directory). An arbitrary candidate fallback that just runs Cargo must fail the traced positive gate. A passing fixture is not a successful real-workload edit, production adoption, or speed claim.

## Installed client gates (Unix)

These are candidate gates, not claims about the released package. Use complete staged installs, a pinned native toolchain, and an isolated runner configured for a fresh local workspace. No remote services are configured by the script. `--tool-bin` goes on PATH ahead of system tools; installed clients are invoked by absolute path. `cancel` waits for a real harness and its sleeping child, signals **only the top-level client**, and fails if cancellation reports success or either child survives. The driver cleans up its own children on failure. `rollback` atomically selects two distinct, digest-pinned install directories in A → B → A order. Each arm uses the same workspace, retained target, command and entry point, with a new per-run challenge. This tests selection and fresh runtime behavior; it does not prove a cache hit, release provenance or production rollout.

```sh
python3 -I tests/fixtures/session/lifecycle.py --tool-bin "$RUST_BIN" cancel /absolute/install/bin/kiri
python3 -I tests/fixtures/session/lifecycle.py --tool-bin "$RUST_BIN" rollback \
  --bin-a /absolute/A/bin --sha-a "$SHA_A" --bin-b /absolute/B/bin --sha-b "$SHA_B"
```

On an eligible mounted-SDK Linux ARM64 runner, run `standalone_reader_refuses_partial_export` and `no_run_exports_test_programs_on_publish_and_hit` in `tests/offline.rs` with `--features offline-proof --test offline -- --ignored`. Both front doors must refuse a reader miss without running the harness and reject an evicted blob without installing a partial export, modifying the prior export, or filling the missing payload. Restoring the blob must permit a later read-only hit. Run the existing `reader_eviction_tests` network fixture separately for authenticated backend behavior. Do not treat skipped platform/SDK arms as passes.
