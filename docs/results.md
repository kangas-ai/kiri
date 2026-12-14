# Kiri benchmarks

On NativeLink, Kiri restored an identical revision’s test programs to an empty target in **9.3 s**, with no compilation. Running the tests took **another 43.9 s**. Change one line in the application, though, and the same Kiri build recompiled **717 of 717 units**. On ripgrep, where a local target was already warm, plain Cargo was faster than Kiri. The starting state matters as much as the tool.

## Changed builds: time to a fresh test verdict

### ripgrep: an already-warm local target

Each edit started with its own checkout and parent-primed target. Kiri used `local --cargo-owned`: Cargo still decided which units were fresh. Times include running the tests, not priming the target. One run per cell, Linux ARM64, 2026-12-14.

| Change | Kiri local | Retained Cargo | Clean Cargo | Compiler calls: Kiri / retained / clean |
|---|---:|---:|---:|---:|
| No edit | 1.4 s | 0.9 s | — | 0 / 0 / — |
| CLI edit, expected failure | 3.0 s | 2.3 s | 14.0 s | 2 / 2 / 64 |
| CLI edit and updated expectation | 2.9 s | 2.5 s | 13.8 s | 2 / 2 / 64 |
| Library edit | 3.9 s | 3.5 s | 13.8 s | 4 / 4 / 64 |

All 603 named outcomes matched plain Cargo. Only `feature::f1404_nothing_searched_warning` failed in the deliberate red case. The observed `rg` output matched in every arm. **Kiri added 0.4–0.7 s on edits and removed no compilations relative to retained Cargo.** The initial unedited builds took 14.5 s for Kiri and 13.4 s for Cargo (64 compiler calls each).

### Serde: does a proc-macro edit invalidate its consumers?

On Serde `0233d417` and Kiri `4e59f958`, Linux ARM64, Rust 1.100.1, the three arms used the same generated lockfile. Each edit had its own parent-primed target; the clean arm started empty. One run per cell, 2026-12-14. Times include fresh tests; parent priming (6.8–7.5 s) is separate.

| Edit | Kiri Cargo-owned | Retained Cargo | Clean Cargo | Compiler calls: Kiri / retained / clean |
|---|---:|---:|---:|---:|
| Change field `a` to serialize as `a_v2` in the derive | 3.2 s | 3.6 s | 7.5 s | 23 / 23 / 57 |
| Add a test expecting a new field name, without changing the derive | 0.4 s | 0.2 s | 7.2 s | 1 / 1 / 58 |
| Update the derive to satisfy that test | 3.1 s | 2.8 s | 7.2 s | 24 / 24 / 58 |

All three arms failed the same two existing cases on the first edit and the same new case on the second. Default Cargo fail-fast stopped those runs early. After the fix, all three reported 405 passed and one ignored. Kiri rebuilt the same units as retained Cargo: evidence of correct local Cargo freshness, not shared-cache acceleration.

### BLAKE3: a native C edit on ARM64

Kiri `bcd3f015` ran unmodified BLAKE3 `3d2992d47ca4` in Cargo-owned local mode with its WASI runner configuration intact (Rust 1.100.1, GCC 13.3.0, 16 jobs, 2026-12-14). Both Kiri and clean Cargo built the NEON C archive, confirmed by its `blake3_hash_many_neon` symbol. All 41 parent tests passed. Changing the rotation constants in `c/blake3_neon.c` produced the same five named failures in both arms. Reverting that file restored all 41 passes under Kiri.

The retained Kiri edit took 1.3 s with one rustc invocation; clean Cargo took 6.3 s with 63. These starting states differ: this is evidence of Cargo correctly tracking a native input, not a Kiri speedup over warm Cargo or a shared-cache hit. One run per case. The default local mode still refuses this configuration; the qualified command is `cargo kiri local --cargo-owned "$cache" test -p blake3 --lib --verbose`.

### NativeLink: a fresh target with only the parent cached

After a comment was appended to `src/bin/nativelink.rs`, the workspace’s final cache key missed. The compile-capable client spent **209.0 s building and publishing**, with 717 compiler calls and no intermediate reuse. Time through the fresh nextest verdict was **253.4 s**; all 2,042 cases passed, with 11 skipped. The parent seed cost 211.9 s separately. One observation, 2026-12-14. This is the workload to repeat when judging cross-revision improvements.

## Identical-revision restores

### NativeLink: empty local target, populated storage server

| Stage | Wall | Work observed |
|---|---:|---|
| Seed the empty server | 211.9 s | 717 compilations; 1.52 GB published |
| Restore on an independent reader | 9.3 s | 0 compilations; 1.52 GB exported |
| Execute the restored programs with nextest | 43.9 s | 2,042 passed, 11 skipped; no Cargo or compiler invocation |

These are **stage times**, not a claim that the suite finished in 9.3 s. The reader used an adapter derived from native Cargo metadata, the matching SDK runtime libraries, and writable package working directories. Kiri’s own sandboxed launcher did **not** finish the suite at this revision: a test tried to download MongoDB. The results above cover the nextest suite, not Azurite setup, doctests or schema export.

**Bazel context, not a speed ratio:** Bazel 9.3.1 took 351.9 s to seed `build //...` and 66.5 s to restore it into a fresh output base (3,022 cache-served actions). Its fresh test run passed all 2,027 named cases shared with the Cargo control; three Cargo-only programs accounted for the other 15 passing cases. Bazel built a broader set of products with different profile and lint settings. Its edited builds kept a local output base. Both tools used NativeLink for storage, not remote execution.

### Local disk: restore versus leaving Cargo’s target alone

On an unchanged ten-member workspace, Kiri restored 4.84 GB substantially faster than rebuilding, but **a retained Cargo target was faster still**. Five alternating repetitions, Linux ARM64, three jobs, a new store per repetition, 2026-12-13. These are command times for a historical, unpublished build, not current-release test-suite timings.

| `build --workspace --all-targets` | Median | Range |
|---|---:|---:|
| Cargo, empty target | 424.477 s | 422.138–431.184 s |
| Cargo, retained target | 0.392 s | 0.391–0.394 s |
| Kiri, cold build and publication | 480.009 s | 473.038–491.655 s |
| Kiri, restore into empty destination | 31.691 s | 28.132–32.245 s |

The four output inventories matched in every repetition. These timings do not measure changed-source reuse, network transfer or fresh test execution.

## Reproduction notes

- **ripgrep:** [workload `3e85c6c1`](https://github.com/BurntSushi/ripgrep/tree/3e85c6c148fdce38a99ceeb9d2780dc7b03b4a4f), [Kiri `4e59f958`](https://github.com/kangas-ai/kiri/tree/4e59f958), Rust 1.100.1, Linux ARM64 `c8g.4xlarge`, 16 jobs, dev profile, default features, locked offline dependencies. Keep the original `.cargo/config.toml` and lock. Run `test -p ripgrep --test integration` and `test -p ignore --lib` (386 + 217 cases). For each edit, prime a separate target on the parent. Change the CLI warning alone for the red case; update its expectation for the green case. For the library edit, add `*.rs.in` to the Rust file type and verify `rg -t rust` matches `x.rs.in`. Compare named verdicts and CLI output, not merely exit status.
- **NativeLink:** [workload `f22e642`](https://github.com/TraceMachina/nativelink/tree/f22e642f2a416d091888955525edbabc9e8e4513), [Kiri `f3f06c8`](https://github.com/kangas-ai/kiri/tree/f3f06c8e9131e2643306c2799a24cb7dea36e884), Rust 1.97.1, Linux ARM64 `c8g.4xlarge`, 16 jobs, `smol` profile, `RUSTFLAGS=-Dwarnings`, stock nextest 0.9.152. Use an empty server for the writer’s `build --workspace --tests --profile smol --kiri-out`, then an empty target for the reader. For the edit, retain only the parent cache and append `// cross-arm benchmark application edit (comment only)` to the application source. Run nextest freshly with `--no-fail-fast`. This was a Linux adaptation of the upstream Windows Cargo workflow. The historical adapter and SDK are not packaged with this page; these are workload notes, not a one-command reproduction.

See [measurement methodology](performance.md) for what to hold constant in a comparison, [qualification](qualification.md) for correctness checks, and [remote execution](rustc-execution.md) for the separate worker trials. Cache hits, avoided compiler calls and elapsed time are different measures; we report a speedup only for matched work and the same finish line.
