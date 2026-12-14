/// Capture every named harness result (including duplicates), but not timings
/// or the order in which parallel tests finished. Ignore Cargo's JSON messages.
pub fn verdicts(stdout: &str) -> anyhow::Result<Vec<(&str, &str)>> {
    use anyhow::Context;
    let mut rows = Vec::new();
    for line in stdout.lines().filter_map(|s| s.strip_prefix("test ")) {
        if !line.starts_with("result: ") {
            rows.push(
                line.split_once(" ... ")
                    .context("malformed libtest verdict")?,
            );
        }
    }
    rows.sort_unstable();
    Ok(rows)
}
