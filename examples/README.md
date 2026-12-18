# Examples

- [`compare.rs`](compare.rs) reads benchmark measurements as JSON from standard input and writes a comparison report to standard output. See the [performance guide](../docs/performance.md) for the input format and command.
- [`proof.rs`](proof.rs) creates small Cargo workspaces and checks build evidence. Start with the [local harness walkthrough](../docs/remote-execution.md) to try it without a remote worker. The [workspace harness](proof/workspace_harness.rs) is part of `proof`, not a separate example.
