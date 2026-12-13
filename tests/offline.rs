#![cfg(feature = "offline-proof")]
//! Every invocation is a fresh process. Only the private disk CAS and AC persist.
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::{fs, path::Path, process::{Command, Stdio}};
#[path = "common/fixture.rs"] mod fixture;

fn trial(root: &Path, case: &str, role: &str, expected: &str) -> Result<Value> {
    let input = tempfile::tempdir_in(root)?;
    let src = input.path().join("source");
    fixture::fixture(&src,case)?;
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_cargo-kiri"));
    cmd.current_dir("/").stdin(Stdio::null()).env_clear()
        .env("KIRI_PROOF_CACHE",root.join("store"))
        .env("KIRI_PROOF_SOURCE",src).env("KIRI_PROOF_ROLE",role)
        .env("KIRI_PROOF_SDK",std::env::var("KIRI_PROOF_SDK")?)
        .args(["kiri","test","--kiri-units","-p","app","--lib"]);
    if expected == "uncached-cargo" { cmd.arg("--kiri-control"); }
    let result = cmd.output()?;
    let stderr = String::from_utf8_lossy(&result.stderr);
    let last = stderr.lines().rev().find_map(|s|s.strip_prefix("KIRI ")).context("missing Kiri metrics")?;
    let stats: Value = serde_json::from_str(last)?;
    println!("{case} {role} {stats}");
    ensure!(stats["outcome"] == expected, "wrong cache outcome");
    let stdout = String::from_utf8_lossy(&result.stdout);
    if expected == "failed" {
        ensure!(result.status.code()==Some(1) && !stdout.contains("test sum ..."), "refusal executed a test");
    } else if matches!(case,"fail"|"leaf") {
        ensure!(result.status.code()==Some(101) && stdout.contains("test sum ... FAILED"), "no fresh failure");
    } else {
        ensure!(result.status.success() && stdout.contains("test sum ... ok"), "no fresh pass");
    }
    if expected == "hit" {
        ensure!(stats["compiles"] == 0 && stats["probes"] == 0 && stats["unit_reads"] == 0 &&
                stats["launched"] == 1 && stats["storage"]["lookup_attempts"] == 1 && stats["storage"]["read_attempts"] == 2 &&
                stats["storage"]["object_reads"] == 2 && stats["storage"]["cas_upload_bytes"] == 0,
                "hit was not a single final lookup, manifest and executable");
        ensure!(stats["storage"]["cas_download_bytes"] == stats["manifest_bytes"].as_u64().unwrap()
                + stats["payload_bytes"].as_u64().unwrap(), "wrong hit payload bytes");
    }
    Ok(stats)
}

#[test]
#[ignore = "requires isolated Linux ARM64 runner with the verified pilot SDK mounted"]
fn cold_hit_leaf_failure_and_integrity() -> Result<()> {
    let tmp = tempfile::tempdir_in("/var/tmp")?;
    let root = tmp.path();
    let store = root.join("store");
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(&store)?;
    trial(root,"base","writer","uncached-cargo")?;
    trial(root,"base","reader","failed")?;
    let cold = trial(root,"base","writer","published")?;
    ensure!(cold["compiles"].as_u64().unwrap() >= 3, "missing cold rustc evidence");
    let hit = trial(root,"base","reader","hit")?;
    ensure!(cold["manifest"] == hit["manifest"] && cold["recipe"] == hit["recipe"], "different keys");
    let manifest = store.join(hit["manifest"]["hash"].as_str().unwrap());
    let bytes = fs::read(&manifest)?;
    let doc: Value = serde_json::from_slice(&bytes)?;
    let path = doc["meta"]["launch"][0]["args"][0].as_str().context("missing executable")?;
    let payload = store.join(doc["manifest"]["outputs"][&path[1..]]["hash"].as_str().unwrap());
    // A completely separate cache containing just the final AC row, metadata
    // and executable. Not even the graph blueprint survives this transfer.
    let pruned = tempfile::tempdir_in(root)?;
    let only = pruned.path().join("store");
    fs::DirBuilder::new().mode(0o700).create(&only)?;
    let ac = store.join(format!("ac-{}",hit["recipe"]["hash"].as_str().unwrap()));
    for from in [&ac,&manifest,&payload] { fs::copy(from,only.join(from.file_name().unwrap()))?; }
    ensure!(fs::read_dir(&store)?.count() > 3 && fs::read_dir(&only)?.count() == 3, "not pruned");
    let final_only = trial(pruned.path(),"base","reader","hit")?;
    ensure!(final_only["manifest"] == cold["manifest"], "different final artifact");
    trial(root,"leaf","writer","uncached-cargo")?;
    trial(root,"leaf","reader","failed")?;
    let leaf = trial(root,"leaf","writer","published")?;
    ensure!(leaf["compiles"] == 2 && leaf["unit_reads"] == 1 && leaf["recipe"] != cold["recipe"],
            "leaf should rebuild itself and parent, fetching only the right library");
    trial(root,"leaf","reader","hit")?;
    trial(root,"sibling","reader","failed")?;
    let fail = trial(root,"fail","writer","published")?;
    ensure!(fail["manifest"] == trial(root,"fail","reader","hit")?["manifest"], "failure identity mismatch");
    let mut executable = fs::read(&payload)?;
    fs::remove_file(&payload)?;
    trial(root,"base","reader","failed")?;
    executable[0] ^= 1;
    fs::write(&payload,&executable)?;
    trial(root,"base","reader","failed")?;
    executable[0] ^= 1;
    fs::write(&payload,&executable)?;
    fs::remove_file(&manifest)?;
    trial(root,"base","reader","failed")?;
    let mut corrupt = bytes.clone();
    corrupt[0] ^= 1;
    fs::write(&manifest,corrupt)?;
    trial(root,"base","reader","failed")?;
    fs::write(&manifest,bytes)?;
    trial(root,"base","reader","hit")?;
    Ok(())
}
