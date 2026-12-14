# Study one source edit

Change `left::value()` from `3` to `6`. The application still checks that `left + right == 7`, and `right` still returns `4`. Which compiler products could you keep? What would happen if you kept the old executable too?

Run the two tests below from the repository root with Rust 1.94 or later and the locked dependencies already available offline. Neither needs a Kiri server or a mounted SDK. The first uses the planner without a compiler fixture; the second needs an isolated Linux runner with a native Rust toolchain and linker.

## 1. Predict what the planner will ask for

```sh
cargo test --locked --offline --test demand trace_a_pruned_diamond -- --exact --nocapture
```

In [the trace](../tests/demand.rs), `suite` needs two libraries, and both libraries need `common/meta`. There is no direct edge from `suite` to `common`. The test **supplies** the cache replies: `suite` misses and `right` hits. Before reading the `lookup`, `build` and `cached inputs` lines, predict what flipping just the `left` reply does.

- If `left` hits, only `left/lib` and `right/lib` are needed. There should be no lookup for `common`.
- If `left` misses, building it needs `common/meta` alongside the cached `right/lib` for `suite`. The planner does not request `left/lib` from storage.

This explains how a hit could prune work. Nothing was downloaded. Now put cache availability aside and ask a different question: **which old products are even candidates after an edit?**

## 2. Compare the prediction with cold Cargo

On the Linux runner, point `RUST_BIN` at the directory containing the verified native `cargo` and `rustc` binaries (not rustup's proxy directory). For example, if the active toolchain is that toolchain:

```sh
export RUST_BIN="$(rustc --print sysroot)/bin"
cargo test --locked --offline --test cargo_invalidation retention_matches_cold_cargo_products -- --ignored --exact --nocapture
```

Look for **one test executed**; on non-Linux this target has no tests. Start reading [the test](../tests/cargo_invalidation.rs) at `retention_matches_cold_cargo_products`. It creates a temporary workspace and makes the edits for you. The four products are `script` (the generated text, not the build-script executable), `left` and `right` (rlibs), and `app` (the linked executable).

For each revision, `Differential::revision` first prints the candidates from `Plan::retained_from`, using the previous producer's read record and the current source snapshot. Only then does `cold_build` start Cargo in an empty target at the same path. It requires `fresh: false` on Cargo's compiler-artifact messages, reads the actual product files and prints their SHA-256, size and relation to the previous run. Identical bytes are evidence for the prediction, **not cache hits**: Cargo produced those bytes again.

Pause before each change and cover the last two columns. These are expectations checked by the test, not a recorded run:

| Revision | Change since previous build | Expected identical products | Expected fresh stdout / exit |
| --- | --- | --- | --- |
| `baseline` | First build; no previous record | No comparison | `3:4:missing` / 0 |
| `cold-repeat` | Nothing, except a fresh target | All four | `3:4:missing` / 0 |
| `create-empty` | Create zero-byte `app/optional.txt` | `left`, `right` | `3:4:present:` / 0 |
| `edit-left` | Edit only `left/src/lib.rs`: return `6` | `script`, `right` | `6:4:present:` / 1 |
| `remove-empty` | Remove `app/optional.txt` | `left`, `right` | `6:4:missing` / 1 |

**Why does creating an empty file matter?** The script records what `fs::read` actually returned. Not found is a witnessed absence; a successful read of zero bytes is present. The script generates `missing` for one and `present:` for the other. The application embeds that text, so both products change even though no Rust source changed. If `cold-repeat` differs, stop there: unstable output bytes would confound this comparison.

**Where is the verdict?** Watch the two `edit-left` launches. After writing the new source, the test deliberately runs the previous executable once. That stale control should print `3:4:present:` and exit **0**. It still has the old `left` linked in. The newly built executable should print `6:4:present:` and exit **1**: ten is not seven. The enclosing test passes only if it sees both outcomes. A successful build, a digest match on a sibling library, or yesterday's passing exit status cannot answer today's assertion.

**Try your own edit.** In the test, change `fixture::left_source(6)` to `fixture::left_source(5)` and rerun the same command. Should the candidate set change? The product comparisons should still agree; the first mismatch should be the `edit-left` stdout check, because the new executable should print `5:4:present:`. Update the two fresh stdout expectations for `edit-left` and `remove-empty` and rerun. Leave the stale control alone: changing today's source cannot change yesterday's executable.

## What would count as an actual hit?

Neither test above measures one. For a separate local-store experiment, see [Testing Kiri](qualification.md#run-the-local-cache-experiment) for the extra Linux ARM64 sandbox and verified SDK requirements. On that prepared runner with `KIRI_PROOF_SDK` set, run:

```sh
cargo test --locked --offline --features offline-proof --test offline app_only_edit_reuses_both_libraries -- --ignored --exact --nocapture
```

This time only the **application assertion** changes. Look for the edited writer's two `unit_reads` and one compile, then the edited reader's `outcome: hit`, zero compiles and one launch. The integration test requires the linked test to fail again on the hit. That is evidence of reuse and a fresh verdict; matching cold products alone is not. Neither fixture proves input coverage for an arbitrary build script or a speedup for another workspace. See [the planner](planner.md#two-identities) for the distinction between recipe identity and concrete operands.
