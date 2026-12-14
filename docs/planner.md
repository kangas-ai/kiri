# The demand-driven planner

[Architecture](architecture.md) · [Planner source](../src/lib.rs) · [Unit adapter](../src/units.rs) · [Planner tests](../tests/demand.rs)

The planner distinguishes knowing **how an output would be made** from knowing **which bytes were produced**. The first is enough to ask a trusted cache a question. The second is needed when a compiler will actually consume the output.

## Run the planner

```sh
cargo test --locked --test demand trace_a_pruned_diamond -- --nocapture
```

Predict the downloads before looking at the output. `suite` needs `left/lib` and `right/lib`. Both libraries need `common/meta`. The suite misses and the right library hits in both runs.

- If the left library hits, download both libraries. `common` contributes to their recipe identities but receives no lookup.
- If the left library misses, fetch `common/meta` and `right/lib`. Build `left` locally. Downloading `left/lib` would be redundant.

Now restore the direct `suite → common/lib` edge removed by the test. Even with both libraries cached, `common` must be looked up. If `left` misses after `common` hits, its manifest must also contain `meta`. `Plan::observe` checks this **before** changing the plan. The independent diamond test checks all 16 hit patterns at three wave sizes in two reply orders.

## Check the prediction against Cargo

On an isolated offline Linux runner with `RUST_BIN` pointing to the native toolchain bin directory, run:

```sh
cargo test --locked --offline --test cargo_invalidation retention_matches_cold_cargo_products -- --ignored --exact --nocapture
```

The [fixture](../tests/cargo_invalidation.rs) predicts which products should survive an edit **before** it runs fresh Cargo. Creating an empty optional file changes a build script’s answer from missing to present. Editing only the left library then changes the application but should spare the script and the right library. A repeated cold build checks for unstable bytes. The oracle compares real output bytes, not Kiri’s hit counters. Agreement on this fixture does not establish that arbitrary build scripts have complete input coverage.

Follow the [unit adapter](../src/units.rs) from `capture` through `graph` to `build`. The [application edit test](../tests/offline.rs) changes an assertion so the new executable must fail. A stale hit would make the test pass for the wrong reason.

## Two identities

An `Action` has an input fingerprint and dependency edges. Each `Need` selects an output of a dependency. A `Blob` describes bytes by digest and size. Conceptually, omitting serialization and version tags:

```text
recipe(A)    = hash(A's name, input fingerprint,
                    dependency recipes and output selections)
execution(A) = hash(recipe(A), concrete input artifact references)
```

Changing a dependency recipe changes the consumer recipe even if recompiling would ultimately produce identical bytes. That conservative miss is intentional. A `Manifest` associates the identities with named output blobs. These are Kiri identities, not worker-executable REAPI actions.

Computing recipe identities can visit the whole graph. **Pruning saves cache queries, downloads and builds, not necessarily graph construction or hashing.**

## Walk a three-crate example

`app` has a library test that depends on `left` and `right`. Assume the learned command layout is still valid. The outer operation cache is checked before any of the following unit work.

| Situation | What happens |
| --- | --- |
| Final test executable is present | Fetch its manifest and executable and run the test. Neither library needs to be present in storage. |
| Final result is absent, but both libraries are cached | Resolve the libraries needed to build the missing program. Their own dependency subtrees need not be rebuilt. |
| Only `left` source changes | The `left` and `app` recipes change. A compatible `right` result can still supply the linker input. |
| The learned layout changes | The old blueprint can't authorize replay under the new layout. Learning commands again costs an extra Cargo build. |

The planner returns bounded waves of `Lookup` and `Build` work. It asks for a node before descending into that node's dependencies. A cache miss exposes those dependencies; a build becomes ready once their selected artifacts are known. Shared dependencies can still be demanded through another branch even when one parent hits.

## Where the model stops

The default CLI represents the Cargo operation as one planner action. Its execution identity has no explicit dependency operands; Cargo manages the internal graph. Only the opt-in unit adapter learns compiler invocations and constructs finer-grained work.

The unit experiment is for native `test --lib` with selected Rust library dependencies. Do not infer safety for arbitrary workspaces from a successful capture. For example, `include_str!("../../other/input.txt")` can make a crate depend on a sibling's files without a Cargo dependency edge. A build script can generate source, and a procedural macro can read files while the compiler runs. A package-tree fingerprint alone cannot prove those inputs are covered.

Use workspace mode rather than unit replay outside the documented subset. Generalizing replay requires either declaring and isolating every relevant input or declining reuse when the input set is uncertain.

## A test that would catch a false hit

The [offline fixture](../tests/offline.rs) changes the value returned by a leaf so that a previously passing assertion must fail. A stale test executable would incorrectly stay green. A separate pruned-store case removes the intermediate entries entirely. Together these distinguish avoiding unnecessary work from accidentally ignoring necessary inputs.
