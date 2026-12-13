//! Runner-only trial driver: never provisions policy, SDK, credentials or runners.
use anyhow::{bail, ensure, Context, Result};
use cargo_kiri::Blob;
use serde_json::{json, Value};
use std::{fs, path::Path, process::{Command, Stdio}};

#[path = "../tests/common/fixture.rs"] mod common;
use common::fixture;

fn trial(bin: &Path, expected: &str, verdict: &str, args: &[String], file: &Path) -> Result<()> {
    ensure!(bin.is_absolute() && bin.canonicalize()? == bin, "trusted executable required");
    ensure!(matches!(expected,"published"|"hit"|"uncached-cargo"|"failed"), "unknown outcome");
    let mut cmd = Command::new(bin);
    let (op, flags) = args.split_first().context("missing Cargo operation")?;
    cmd.current_dir("/").env_clear().stdin(Stdio::null()).arg("kiri").arg(op);
    if expected == "uncached-cargo" { cmd.arg("--kiri-control"); }
    cmd.args(flags);
    let result = cmd.output()?;
    let stderr = String::from_utf8_lossy(&result.stderr);
    let raw = stderr.lines().rev().find_map(|s|s.strip_prefix("KIRI ")).context("missing Kiri receipt")?;
    let metrics: Value = serde_json::from_str(raw)?;
    ensure!(metrics["outcome"] == expected, "wrong cache outcome");
    let stdout = String::from_utf8_lossy(&result.stdout);
    let mut tests: Vec<&str> = stdout.lines().filter(|s|
        (s.starts_with("test ") && s.contains(" ... ")) || s.ends_with(": test")).collect();
    tests.sort();
    match verdict {
        "pass" => ensure!(result.status.success() && tests.iter().any(|s| s.ends_with(" ... ok")), "no passed tests"),
        "fail" => ensure!(result.status.code()==Some(101) && tests.iter().any(|s|s.ends_with(" ... FAILED")), "no fresh failure"),
        "success" => ensure!(result.status.success(), "expected successful build"),
        "refuse" => ensure!(expected == "failed" && !result.status.success() && tests.is_empty(), "false cache success"),
        _ => bail!("unknown verdict"),
    }
    if expected == "hit" {
        ensure!(metrics["compiles"] == 0 && metrics["probes"] == 0 && metrics["unit_reads"] == 0 &&
                metrics["storage"]["cas_upload_bytes"] == 0, "unexpected hit work");
        let bytes = |k:&str| metrics[k].as_u64().context("missing byte count");
        ensure!(metrics["storage"]["cas_download_bytes"] == bytes("manifest_bytes")? + bytes("payload_bytes")?,
                "additional bytes on hit");
    }
    if expected == "published" { ensure!(metrics["storage"]["rpcs"].as_u64().unwrap_or(0)>0,"missing publication"); }
    let evidence = json!({"metrics":metrics, "test_count":tests.len(), "test_results":Blob::of(&tests)?, "verdict":verdict});
    serde_json::to_writer(fs::File::create_new(file)?,&evidence)?;
    println!("{evidence}");
    Ok(())
}

fn compare(files: &[String]) -> Result<()> {
    let rows = files.iter().map(|p| -> Result<Value> {
        ensure!(fs::metadata(p)?.len() < 65536,"receipt bound");
        Ok(serde_json::from_slice(&fs::read(p)?)?)
    }).collect::<Result<Vec<_>>>()?;
    ensure!(rows.len() == 2 || rows.len() == 3, "writer, reader and optional control required");
    ensure!(rows[0]["metrics"]["outcome"] == "published" && rows[1]["metrics"]["outcome"] == "hit", "not a pair");
    for key in ["recipe","manifest","payload_bytes","cargo_units","harnesses","launched","passed"] {
        let value = &rows[0]["metrics"][key];
        ensure!(!value.is_null() && value == &rows[1]["metrics"][key], "pair mismatch");
    }
    for r in &rows[1..] {
        ensure!(["test_count","test_results","verdict"].iter().all(|k| r[*k] == rows[0][*k]),
                "observed test results differ");
    }
    if rows.len()==3 { ensure!(rows[2]["metrics"]["outcome"] == "uncached-cargo", "expected control"); }
    println!("{}", json!({"equal":true,"test_count":rows[0]["test_count"],"with_control":rows.len()==3}));
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [op,path,variant] if op == "fixture" => fixture(Path::new(path),variant),
        [op,bin,outcome,verdict,file,rest @ ..] if op == "trial" => trial(Path::new(bin),outcome,verdict,rest,Path::new(file)),
        [op,rest @ ..] if op == "compare" => compare(rest),
        _ => bail!("proof fixture NEW_DIR VARIANT | trial BIN OUTCOME VERDICT NEW_RECEIPT ARGS... | compare WRITER READER [CONTROL]"),
    }
}
