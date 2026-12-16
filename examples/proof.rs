//! Runner-only trial driver: never provisions policy, SDK, credentials or runners.
use anyhow::{bail, ensure, Context, Result};
use cargo_kiri::Blob;
use serde_json::{json, Value};
use std::{
    fs,
    path::Path,
    process::{Command, Stdio},
};

#[path = "../tests/common/fixture.rs"]
mod common;
use common::fixture;

#[cfg(unix)]
#[path = "proof/workspace_harness.rs"]
mod workspace_harness;

fn trial(bin: &Path, expected: &str, verdict: &str, args: &[String], file: &Path) -> Result<()> {
    ensure!(
        bin.is_absolute() && bin.canonicalize()? == bin,
        "trusted executable required"
    );
    ensure!(
        matches!(expected, "published" | "hit" | "uncached-cargo" | "failed"),
        "unknown outcome"
    );
    let mut cmd = Command::new(bin);
    let (op, flags) = args.split_first().context("missing Cargo operation")?;
    cmd.current_dir("/")
        .env_clear()
        .stdin(Stdio::null())
        .arg("kiri")
        .arg(op);
    #[cfg(feature = "offline-proof")]
    for key in [
        "KIRI_PROOF_SOURCE",
        "KIRI_PROOF_CACHE",
        "KIRI_PROOF_SDK",
        "KIRI_PROOF_ROLE",
        "KIRI_PROOF_POLICY",
    ] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    if expected == "uncached-cargo" {
        cmd.arg("--kiri-control");
    }
    cmd.args(flags);
    let result = cmd.output()?;
    let stderr = String::from_utf8_lossy(&result.stderr);
    let raw = stderr
        .lines()
        .rev()
        .find_map(|s| s.strip_prefix("KIRI "))
        .context("missing Kiri receipt")?;
    let metrics: Value = serde_json::from_str(raw)?;
    ensure!(metrics["outcome"] == expected, "wrong cache outcome");
    let stdout = String::from_utf8_lossy(&result.stdout);
    let mut tests: Vec<&str> = stdout
        .lines()
        .filter(|s| (s.starts_with("test ") && s.contains(" ... ")) || s.ends_with(": test"))
        .collect();
    tests.sort();
    match verdict {
        "list" => ensure!(
            result.status.success() && tests.iter().any(|s| s.ends_with(": test")),
            "empty inventory"
        ),
        "pass" => ensure!(
            result.status.success() && tests.iter().any(|s| s.ends_with(" ... ok")),
            "no passed tests"
        ),
        "fail" => ensure!(
            result.status.code() == Some(101) && tests.iter().any(|s| s.ends_with(" ... FAILED")),
            "no fresh failure"
        ),
        "success" => ensure!(result.status.success(), "expected successful build"),
        "miss" => ensure!(
            expected == "failed"
                && result.status.code() == Some(1)
                && tests.is_empty()
                && metrics["reason"] == "reader-cache-miss",
            "not an authenticated reader miss"
        ),
        "refuse" => ensure!(
            expected == "failed" && !result.status.success() && tests.is_empty(),
            "false cache success"
        ),
        _ => bail!("unknown verdict"),
    }
    if expected == "hit" {
        // Gate the exception on the requested command, never on a self-reported zero-byte hit.
        let reuse = op == "build" && flags.iter().any(|f| f == "--kiri-reuse-out");
        let objects = metrics["payload_objects"]
            .as_u64()
            .context("missing object count")?;
        ensure!(
            metrics["warm_io"].is_object() == reuse
                && metrics["role"] == "reader"
                && metrics["storage"]["lookup_attempts"] == 1
                && metrics["storage"]["read_attempts"] == if reuse { 1 } else { 1 + objects },
            "expected independent reader, one lookup and only selected payloads"
        );
        #[cfg(not(feature = "offline-proof"))]
        ensure!(
            metrics["storage"]["write_attempts"] == 0 && metrics["storage"]["ac_updates"] == 0,
            "reader attempted a write"
        );
        ensure!(
            metrics["compiles"] == 0
                && metrics["probes"] == 0
                && metrics["unit_reads"] == 0
                && metrics["storage"]["cas_upload_bytes"] == 0,
            "unexpected hit work"
        );
        let bytes = |k: &str| metrics[k].as_u64().context("missing byte count");
        let payload = bytes("payload_bytes")?;
        let requested = if reuse { 0 } else { payload };
        ensure!(
            metrics["requested_bytes"] == requested
                && metrics["storage"]["cas_download_bytes"] == bytes("manifest_bytes")? + requested,
            "additional bytes on hit"
        );
        if reuse {
            ensure!(
                payload > 0
                    && metrics["warm_io"]["cas_payload_bytes_avoided"] == payload
                    && metrics["warm_io"]["payload_verified_bytes"]
                        .as_u64()
                        .is_some_and(|n| n >= payload),
                "missing warm verification"
            );
        }
    }
    if matches!(expected, "published" | "hit") && matches!(verdict, "pass" | "list" | "fail") {
        let launched = metrics["launched"]
            .as_u64()
            .context("missing launch evidence")?;
        ensure!(
            launched > 0 && (verdict == "fail" || metrics["harnesses"] == launched),
            "incomplete fresh test launch"
        );
    }
    #[cfg(feature = "offline-proof")]
    if expected == "published" {
        ensure!(
            metrics["storage"]["cas_upload_bytes"].as_u64().unwrap_or(0) > 0,
            "missing local upload"
        );
    }
    #[cfg(not(feature = "offline-proof"))]
    if expected == "published" {
        ensure!(
            metrics["role"] == "writer"
                && metrics["storage"]["ac_updates"].as_u64().unwrap_or(0) > 0,
            "missing confirmed publication"
        );
    }
    let mut evidence = json!({"metrics":metrics, "test_count":tests.len(), "test_results":Blob::of(&tests)?, "verdict":verdict});
    use std::os::unix::fs::OpenOptionsExt;
    serde_json::to_writer(
        fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(file)?,
        &evidence,
    )?;
    evidence["metrics"]
        .as_object_mut()
        .context("missing metrics")?
        .remove("retain_receipt");
    println!("{evidence}");
    Ok(())
}

fn compare(files: &[String]) -> Result<()> {
    let rows = files
        .iter()
        .map(|p| -> Result<Value> {
            ensure!(fs::metadata(p)?.len() < 65536, "receipt bound");
            Ok(serde_json::from_slice(&fs::read(p)?)?)
        })
        .collect::<Result<Vec<_>>>()?;
    ensure!(
        rows.len() == 2 || rows.len() == 3,
        "writer, reader and optional control required"
    );
    let pair =
        rows[0]["metrics"]["outcome"] == "published" && rows[1]["metrics"]["outcome"] == "hit";
    let hit_control = rows.len() == 2
        && rows[0]["metrics"]["outcome"] == "hit"
        && rows[1]["metrics"]["outcome"] == "uncached-cargo";
    ensure!(
        pair || hit_control,
        "not a publication/restore or restore/control pair"
    );
    if pair {
        for key in [
            "recipe",
            "manifest",
            "inventory",
            "payload_bytes",
            "cargo_units",
            "harnesses",
            "launched",
            "passed",
        ] {
            let value = &rows[0]["metrics"][key];
            ensure!(
                !value.is_null() && value == &rows[1]["metrics"][key],
                "pair mismatch"
            );
        }
    }
    for r in &rows[1..] {
        ensure!(
            r["metrics"]["recipe"] == rows[0]["metrics"]["recipe"]
                && r["metrics"]["inventory"] == rows[0]["metrics"]["inventory"],
            "different inputs or Cargo artifact inventory"
        );
        ensure!(
            ["test_count", "test_results", "verdict"]
                .iter()
                .all(|k| r[*k] == rows[0][*k]),
            "observed test results differ"
        );
    }
    if rows.len() == 3 {
        ensure!(
            rows[2]["metrics"]["outcome"] == "uncached-cargo",
            "expected control"
        );
    }
    println!(
        "{}",
        json!({"equal":true,"test_count":rows[0]["test_count"],"with_control":rows.len()==3 || hit_control})
    );
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [op,path,variant] if op == "fixture" => fixture(Path::new(path),variant),
        [op,bin,outcome,verdict,file,rest @ ..] if op == "trial" => trial(Path::new(bin),outcome,verdict,rest,Path::new(file)),
        [op,rest @ ..] if op == "compare" => compare(rest),
        #[cfg(unix)]
        [op,scope,export,install,worker] if op == "workspace-harness" => {
            println!("{}", workspace_harness::compare(scope, export.as_ref(),install.as_ref(),worker.as_ref())?);
            Ok(())
        },
        _ => bail!("proof fixture NEW_DIR VARIANT | trial BIN OUTCOME VERDICT NEW_RECEIPT ARGS... | compare WRITER READER [CONTROL] | workspace-harness local-comparison EXPORT INSTALL WORKER"),
    }
}
