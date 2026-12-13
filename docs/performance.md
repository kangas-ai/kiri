# Measuring Kiri

[Results](results.md) · [Architecture](architecture.md) · [Qualification runbook](qualification.md)

Measure the time to the same usable result. A cache lookup, a restored binary, an exported workspace and a completed test run are four different finish lines.

## Read a receipt

Kiri emits a `KIRI` JSON record. Interpret the fields together:

| Field | What it tells you |
| --- | --- |
| `outcome` | Whether the operation hit, published, or ran as an uncached control. Publication does not imply passing tests. |
| `prep_ms`, `lookup_ms` | Preparation and lookup costs. A fast lookup can coexist with expensive source hashing. |
| `usable_ms` | Elapsed time to prepared artifacts, before final export or test execution. |
| `total_ms` | Elapsed time through the command's remaining work. Also time the process externally to capture startup and exit. |
| `compiles`, `probes`, `unit_reads` | Evidence about work performed on the restore path. Check these rather than inferring a hit from speed. |
| `payload_bytes`, `manifest_bytes`, `omitted_logical_bytes` | Artifact accounting. Omitted logical size is not measured network savings. |
| `passed` | The current invocation's outcome, not a verdict loaded from storage. |

Don't add elapsed milestones together. A final-only fixture hit should require one index lookup and two object reads (document and executable). That count is specific to the fixture, not a guarantee for every workspace or a count of network RPCs.

## Four useful comparisons

1. **Plain Cargo:** run once with an empty target and again with that target retained. Use no compiler wrapper. A retained target is the baseline for local no-op work.
2. **Cargo through reclient with remote storage:** specify the action boundary and exactly which files are restored. A whole-build archive is a different experiment from wrapping each compiler invocation.
3. **Kiri with remote storage:** use the same backend and placement as the other networked arm. Publish on a trusted writer, then require a hit on an independent reader with no local build state.
4. **Kiri with local disk storage:** keep the private store, discard build state and start a fresh process. This tests same-host reuse, not network throughput.

Disable remote execution in both networked arms. Pin the source, toolchain, target, features, profile, jobs, hardware and disk. Compare workspace members, target kinds, features, profiles and runnable outputs before ranking times. If one implementation also restores intermediates, report their cost as part of the end-to-end strategy, not as evidence of a slower transport.

## Workloads and reporting

- Separate first publication, identical restore, leaf edit and shared-dependency edit. Include calibration cost for learned units. A fresh client against a populated server isn't cold storage.
- For tests, compare discovered test names and fresh outcomes against Cargo. Include a deliberate failing change. An early failure can make a partial suite look deceptively fast.
- Rotate order, repeat matched restores at least five times, and report sample count, median, range and failures. Record preparation, transfer, validation, export and test boundaries. Mark unavailable counters unknown.
- To isolate transport, fetch the same blobs under comparable conditions and verify their digests. To compare workflows, divide baseline end-to-end wall by Kiri end-to-end wall for equivalent outputs. Label which question the number answers.

A useful negative result is that warm Cargo wins a local no-op. It tells you exactly where the extra preparation or materialization cost matters.
