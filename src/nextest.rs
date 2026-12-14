//! Stock nextest 0.9.152 binary-list metadata for Kiri's native Linux export.
//! No nextest or harness is invoked here. See docs/nextest-export.md for the
//! upstream wire contract and the separate consumer runtime obligations.
use crate::{
    cargo::{Request, TestProgram},
    policy::{sandbox, Policy},
};
use anyhow::{ensure, Context, Result};
use cargo_kiri::{safe, Blob};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{Seek, SeekFrom},
    path::Path,
};

const HOST: &str = "aarch64-unknown-linux-gnu";

pub(crate) fn check_request(req: &Request) -> Result<()> {
    ensure!(req.op == "test" && req.no_run && req.cwd == "/src" &&
        (req.flags == ["--workspace", "--tests"] || req.flags == ["--tests", "--workspace"]),
        "--kiri-nextest requires test --workspace --tests --no-run --kiri-out (native debug layout only)");
    Ok(())
}

/// Writer only, before compilation, in the same fixed SDK and source snapshot.
/// Nextest asks for a full resolve graph (not --no-deps). Bound memory even if
/// metadata includes a very large user-defined package.metadata value.
pub(crate) async fn capture(p: &Policy, work: &Path, req: &Request) -> Result<Value> {
    ensure!(
        req.git.is_none() && p.generated_dirs.is_empty(),
        "nextest export does not support Git dependencies or generated source directories"
    );
    // A native directory layout alone does not establish a Rust host triple.
    // Probe the pinned writer SDK, never the reader or its nextest executable.
    let version = sandbox(p, work, &req.cwd, false, &BTreeMap::new())?
        .args(["/opt/rust/bin/rustc", "-vV"])
        .output()
        .await?;
    ensure!(
        version.status.success()
            && std::str::from_utf8(&version.stdout)?
                .lines()
                .filter_map(|line| line.strip_prefix("host: "))
                .eq([HOST]),
        "unsupported nextest SDK host"
    );
    let mut command = sandbox(p, work, &req.cwd, false, &BTreeMap::new())?;
    let file = tempfile::tempfile_in(work)?;
    let status = command
        .args([
            "/opt/rust/bin/cargo",
            "metadata",
            "--format-version=1",
            "--locked",
            "--offline",
            "--all-features",
            "--filter-platform",
            HOST,
            "--config",
            "source.crates-io.replace-with=\"pilot-vendor\"",
            "--config",
            "source.pilot-vendor.directory=\"/opt/vendor\"",
        ])
        .stdout(file.try_clone()?)
        .status()
        .await?;
    ensure!(status.success(), "Cargo workspace metadata failed");
    ensure!(
        file.metadata()?.len() <= 16 << 20,
        "Cargo metadata exceeds nextest budget"
    );
    let mut file = file;
    file.seek(SeekFrom::Start(0))?;
    Ok(serde_json::from_reader(std::io::BufReader::new(file))?)
}

fn array<'a>(v: &'a Value, key: &str) -> Result<&'a [Value]> {
    Ok(v[key].as_array().context("missing Cargo metadata array")?)
}

/// Bind the two writer-side Cargo interfaces before reducing the artifact
/// message to a TestProgram. Neither a basename nor a path scan proves this.
pub(crate) fn check_artifact(meta: &Value, msg: &Value) -> Result<()> {
    let pkg = array(meta, "packages")?
        .iter()
        .find(|p| p["id"] == msg["package_id"])
        .context("Cargo artifact package missing from metadata")?;
    ensure!(
        pkg["manifest_path"] == msg["manifest_path"]
            && array(pkg, "targets")?.contains(&msg["target"]),
        "Cargo metadata target mismatch"
    );
    ensure!(
        msg["executable"].is_string() && array(msg, "filenames")?.contains(&msg["executable"]),
        "executable not among this Cargo artifact's outputs"
    );
    Ok(())
}

/// Reject known closure gaps. In particular linked-paths and OUT_DIR cannot
/// be reconstructed from executable names. This slice does not export either.
pub(crate) fn summary(meta: &Value, rows: &[TestProgram]) -> Result<Value> {
    ensure!(
        meta["version"] == 1
            && meta["workspace_root"] == "/src"
            && meta["target_directory"] == "/target"
            && (meta.get("build_directory").is_none_or(|v| v == "/target")),
        "unsupported Cargo workspace layout"
    );
    let members = array(meta, "workspace_members")?;
    let nodes = array(&meta["resolve"], "nodes")?;
    let mut packages = BTreeMap::new();
    for pkg in array(meta, "packages")? {
        let id = pkg["id"].as_str().context("package id")?;
        ensure!(
            packages.insert(id, pkg).is_none(),
            "duplicate Cargo package"
        );
        for target in array(pkg, "targets")? {
            let kinds = array(target, "kind")?;
            ensure!(
                kinds.len() == 1
                    && matches!(
                        kinds[0].as_str(),
                        Some("lib" | "rlib" | "bin" | "test" | "example" | "bench")
                    ),
                "unsupported runtime closure: Cargo target kind {kinds:?}"
            );
            let types = array(target, "crate_types")?;
            ensure!(
                !types.is_empty()
                    && types
                        .iter()
                        .all(|t| matches!(t.as_str(), Some("lib" | "rlib" | "bin"))),
                "unsupported runtime closure: Cargo crate types {types:?}"
            );
        }
    }
    let mut binaries = BTreeMap::new();
    let mut helpers: BTreeMap<&str, Vec<Value>> = BTreeMap::new();
    let mut paths = BTreeSet::new();
    for r in rows {
        let pkg = packages
            .get(r.package_id.as_str())
            .context("program not in Cargo metadata")?;
        ensure!(
            members.iter().any(|id| id == &r.package_id)
                && nodes.iter().any(|node| node["id"] == r.package_id),
            "program not in resolved workspace"
        );
        let manifest = pkg["manifest_path"]
            .as_str()
            .and_then(|s| s.strip_prefix("/src/"))
            .context("package outside workspace")?;
        safe(manifest)?;
        ensure!(
            Path::new(manifest)
                .file_name()
                .is_some_and(|s| s == "Cargo.toml"),
            "unsupported package manifest"
        );
        ensure!(
            r.kind.len() == 1
                && array(pkg, "targets")?
                    .iter()
                    .filter(|t| t["name"] == r.name && t["kind"] == json!(r.kind))
                    .count()
                    == 1,
            "Cargo executable not bound to a unique package target"
        );
        safe(&r.path)?;
        ensure!(paths.insert(&r.path), "duplicate Cargo executable");
        let package = pkg["name"].as_str().context("package name")?;
        let kind = r.kind[0].as_str();
        if r.test {
            let (stem, hash) = r
                .path
                .strip_prefix("target/debug/deps/")
                .and_then(|s| s.rsplit_once('-'))
                .context("unsupported harness path")?;
            ensure!(
                (stem == r.name || stem == r.name.replace('-', "_"))
                    && hash.len() == 16
                    && hash.bytes().all(|b| b.is_ascii_hexdigit()),
                "misbound harness executable"
            );
            let (kind, id) = match kind {
                "lib" | "rlib" => ("lib", package.to_owned()),
                "test" => (kind, format!("{package}::{}", r.name)),
                "bin" => (kind, format!("{package}::bin/{}", r.name)),
                _ => anyhow::bail!("unsupported harness kind {kind}"),
            };
            let binary = json!({"binary-id":id,"binary-name":r.name,"package-id":r.package_id,"kind":kind,"binary-path":format!("/{}",r.path),"build-platform":"target"});
            ensure!(
                binaries.insert(id, binary).is_none(),
                "duplicate nextest binary ID"
            );
        } else {
            ensure!(
                kind == "bin" && r.path == format!("target/debug/{}", r.name),
                "misbound supporting executable"
            );
            helpers.entry(&r.package_id).or_default().push(json!({"name":r.name,"kind":"bin-exe","path":&r.path[7..],"build-platform":"target"}));
        }
    }
    ensure!(!binaries.is_empty(), "no nextest harnesses");
    Ok(json!({"rust-binaries":binaries,"rust-build-meta":{
        "target-directory":"/target","base-output-directories":["debug"],"linked-paths":[],"non-test-binaries":helpers,
        "platforms":{"host":{"platform":{"triple":HOST,"target-features":"unknown"},"libdir":{"status":"unavailable","reason":"not-in-archive"}},"targets":[]}
    }}))
}

/// Called inside private staging only after verifying every installed executable.
pub(crate) fn install(root: &Path, workspace: &Value, rows: &[TestProgram]) -> Result<()> {
    let dir = root.join("nextest");
    fs::create_dir(&dir)?;
    let binaries = summary(workspace, rows)?;
    // A nextest input pair is not an attestation that arbitrary test code can
    // run. Keep that distinction machine-readable beside the stock inputs.
    let requirements = json!({
        "schema":"kiri.nextest-runtime/1", "runtime-closure":"not-verified",
        "package-working-directories":"consumer must supply matching workspace at --workspace-remap",
        "runtime-libraries":"not exported; consumer must provide compatible loader and libraries",
        "runtime-data":"not verified; consumer must declare and supply all test data",
        "services":"not verified; consumer must declare and provision required services"
    });
    for (name, value) in [
        ("cargo-metadata.json", workspace),
        ("binaries-metadata.json", &binaries),
        ("runtime-requirements.json", &requirements),
    ] {
        let bytes = serde_json::to_vec(value)?;
        let path = dir.join(name);
        fs::write(&path, &bytes)?;
        ensure!(
            Blob::read(File::open(path)?)? == Blob::bytes(&bytes),
            "nextest metadata installation mismatch"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests;
