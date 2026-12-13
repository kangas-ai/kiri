//! Cargo-native local execution with storage-only REAPI. Experimental, no cutover.
mod cargo;
mod policy;
mod units;
#[cfg(feature="offline-proof")] mod disk;
#[cfg(feature="offline-proof")] use disk::Remote;
#[cfg(not(feature="offline-proof"))] use cargo_kiri::remote::Remote;

use anyhow::{bail, ensure, Context, Result};
use cargo::{Built, Launch, Request};
use cargo_kiri::{Action, Blob, Graph, Manifest, Need, Plan, Work};
use policy::Policy;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{collections::{BTreeMap, BTreeSet}, fs::{self, File}, os::unix::fs::MetadataExt,
          path::{Path, PathBuf}, time::Instant};

const META: &str = "kiri.inventory";
const ACTION: &str = "cargo";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Meta {
    launch: Vec<Launch>,
    diagnostics: Vec<String>,
    executable: BTreeSet<String>,
    cargo_units: usize,
    omitted_bytes: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document { manifest: Manifest, meta: Meta }

impl Document {
    fn validate(&self, request: &Request, recipe: &Blob, generated_dirs: &[String]) -> Result<()> {
        let outputs = &self.manifest.outputs;
        self.manifest.validate(recipe)?;
        let empty: Vec<(Need,Blob)> = Vec::new();
        ensure!(self.manifest.execution == Blob::of(&("kiri/execute/1",recipe,empty))?,
                "wrong final execution identity");
        ensure!(outputs.get(META) == Some(&Blob::of(&self.meta)?), "inventory mismatch");
        ensure!(self.meta.cargo_units > 0 && (request.op == "test") != self.meta.launch.is_empty(),
                "invalid target inventory");
        if request.op == "build" { ensure!(outputs.len() > 1, "missing build output"); }
        for path in outputs.keys() {
            ensure!(path == META || path.starts_with("target/") ||
                generated_dirs.iter().any(|d| path.starts_with(&format!("src/{d}/"))), "invalid output");
        }
        for exe in &self.meta.executable { ensure!(outputs.contains_key(exe), "missing executable"); }
        for item in &self.meta.launch {
            item.validate()?;
            ensure!(self.meta.executable.contains(&item.args[0][1..]), "test executable mismatch");
        }
        Ok(())
    }
    fn payloads(&self) -> impl Iterator<Item=(&String,&Blob)> {
        self.manifest.outputs.iter().filter(|(k,_)| k.as_str() != META)
    }
    fn destinations(&self, scratch: &Path) -> BTreeMap<Blob, PathBuf> {
        self.payloads().map(|(_,b)| (b.clone(), scratch.join(&b.hash))).collect()
    }
    fn materialize(&self, work: &Path, cached: &BTreeMap<Blob,PathBuf>, epoch: u64) -> Result<()> {
        for (name, blob) in self.payloads() {
            let dest = work.join(name);
            let parent = dest.parent().context("output parent")?;
            fs::create_dir_all(parent)?;
            ensure!(parent.canonicalize()? == parent && dest.symlink_metadata().is_err(), "unsafe destination");
            // Scratch and private view are on the same filesystem. The first
            // name consumes the verified blob without another full copy.
            let source = &cached[blob];
            if fs::hard_link(source, &dest).is_err() { fs::copy(source, &dest)?; }
            let mode = if self.meta.executable.contains(name) { 0o755 } else { 0o644 };
            if dest.metadata()?.nlink() > 2 && (dest.metadata()?.mode() & 0o777) != mode {
                fs::remove_file(&dest)?;
                fs::copy(source, &dest)?;
            }
            policy::stamp(&dest, mode, epoch)?;
        }
        Ok(())
    }
}

fn make_document(work: &Path, built: Built, recipe: Blob, execution: Blob) -> Result<Document> {
    let mut outputs = cargo::hash_outputs(work, &built.files)?;
    let mut executable = BTreeSet::new();
    for name in outputs.keys() {
        if work.join(name).metadata()?.mode() & 0o111 != 0 { executable.insert(name.clone()); }
    }
    let meta = Meta { launch: built.launch, diagnostics: built.diagnostics, executable,
        cargo_units: built.cargo_units, omitted_bytes: built.omitted_bytes };
    outputs.insert(META.into(), Blob::of(&meta)?);
    Ok(Document { manifest: Manifest { recipe, execution, outputs }, meta })
}

fn export(work: &Path, dest: &Path, document: &Document) -> Result<()> {
    ensure!(dest.is_absolute() && !dest.exists(), "destination must be a fresh absolute path");
    let parent = dest.parent().context("bad export parent")?;
    ensure!(parent.canonicalize()? == parent, "export path alias");
    let tmp = tempfile::Builder::new().prefix(".kiri-").tempdir_in(parent)?;
    for (name, _) in document.payloads() {
        let path = tmp.path().join(name);
        fs::create_dir_all(path.parent().context("output parent")?)?;
        let src = cargo::confined(work, name)?;
        if fs::hard_link(&src, &path).is_err() { fs::copy(src, path)?; }
    }
    fs::write(tmp.path().join("inventory.json"), serde_json::to_vec(document)?)?;
    #[cfg(target_os="linux")]
    {
        use std::{ffi::CString, os::unix::ffi::OsStrExt};
        let from = CString::new(tmp.path().as_os_str().as_bytes())?;
        let to = CString::new(dest.as_os_str().as_bytes())?;
        // Both names point into the same validated parent, no overwrite race.
        if unsafe { libc::renameat2(libc::AT_FDCWD, from.as_ptr(), libc::AT_FDCWD,
                                   to.as_ptr(), libc::RENAME_NOREPLACE) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    #[cfg(not(target_os="linux"))] bail!("Linux only");
    Ok(())
}

// Read exactly the operator-authorized comparison object. No digest or endpoint
// is accepted from a build invocation, no payload is executed or exported.
async fn compare(start: Instant) -> Result<bool> {
    let policy = Policy::load()?;
    ensure!(!policy.writer(), "comparison requires reader");
    let b = policy.comparison.as_ref().context("missing comparison pin")?;
    b.validate()?;
    let tmp = tempfile::tempdir_in("/var/tmp")?;
    let remote = policy.remote().await?;
    let begin = Instant::now();
    remote.fetch(&BTreeMap::from([(b.clone(),tmp.path().join("object"))])).await?;
    let ms = begin.elapsed().as_millis();
    eprintln!("KIRI {}", json!({"outcome":"comparison-only", "digest":b, "read_verify_ms":ms,
        "total_ms":start.elapsed().as_millis(), "storage":remote.stats()}));
    Ok(true)
}

async fn run(start: Instant) -> Result<bool> {
    let argv: Vec<_> = std::env::args().skip(1).collect();
    if argv == ["compare"] || argv == ["kiri", "compare"] { return compare(start).await; }
    let req = Request::parse(argv)?;
    let policy = Policy::load()?;
    let tmp = tempfile::Builder::new().prefix("kiri-").tempdir_in("/var/tmp")?;
    let work = tmp.path();
    let source = policy::snapshot(&policy, work)?;
    cargo::scripts(work)?;
    let driver = Blob::read(File::open(std::env::current_exe()?)?)?;
    let bwrap = Blob::read(File::open("/usr/bin/bwrap")?)?;
    let kernel = fs::read_to_string("/proc/sys/kernel/osrelease")?;
    let platform = Blob::of(&("kiri-cargo-v2", &policy.scope, &policy.sdk_sha256, &policy.commit,
            policy.epoch, policy.jobs, &policy.generated_dirs, &policy.commit_env, kernel, bwrap, driver))?;
    let input = Blob::of(&(&platform, &source, &req))?;
    let graph = Graph::from([(ACTION.into(), Action { inputs: input, deps: vec![] })]);
    let mut plan = Plan::new(graph, vec![Need::new(ACTION, META)])?;
    let recipe = plan.recipe(ACTION).clone();
    let prep_ms = start.elapsed().as_millis();
    if req.control {
        ensure!(policy.writer(), "reader refuses control compilation");
        let built = cargo::compile(&policy, work, &req).await?;
        let units = built.cargo_units;
        let passed = !built.control_failed;
        let compiles = built.compiles;
        let probes = built.probes;
        if let Some(dest) = req.output.as_ref() {
            let doc = make_document(work, built, recipe.clone(), recipe)?;
            export(work, dest, &doc)?;
        }
        eprintln!("KIRI {}", json!({"outcome":"uncached-cargo", "compiles":compiles, "probes":probes,
            "cargo_units":units, "passed":passed, "prep_ms":prep_ms, "total_ms":start.elapsed().as_millis()}));
        return Ok(passed);
    }
    let remote = policy.remote().await?;
    let lookup = Instant::now();
    let hit = remote.lookup(&recipe).await?;
    let lookup_ms = lookup.elapsed().as_millis();
    let manifest_file = work.join("metadata");
    let objects = work.join("objects");
    fs::create_dir(&objects)?;
    let mut unit_reads = 0;
    let mut unit_bytes = 0;
    let (doc, record, compiles, probes) = if let Some(ref digest) = hit {
        remote.fetch(&BTreeMap::from([(digest.clone(), manifest_file.clone())])).await?;
        let doc: Document = serde_json::from_slice(&fs::read(&manifest_file)?)?;
        doc.validate(&req, &recipe, &policy.generated_dirs)?;
        plan.observe(ACTION, Some(doc.manifest.clone()))?;
        ensure!(plan.ready(1)?.is_empty(), "unexpected work on hit");
        for message in &doc.meta.diagnostics { eprint!("{message}"); }
        let files = doc.destinations(&objects);
        remote.fetch(&files).await?;
        doc.materialize(work, &files, policy.epoch)?;
        (doc, digest.clone(), 0, 0)
    } else {
        ensure!(policy.writer(), "cache miss on read-only runner; no compilation");
        plan.observe(ACTION, None)?;
        let Some(Work::Build(_,execution)) = plan.ready(1)?.pop() else { bail!("expected Cargo work") };
        let built = if req.units {
            units::build(&remote, &policy, work, &req, &source, &platform).await?
        } else { cargo::compile(&policy, work, &req).await? };
        unit_reads = built.unit_reads;
        unit_bytes = built.unit_bytes;
        let compiles = built.compiles;
        let probes = built.probes;
        let doc = make_document(work, built, recipe.clone(), execution)?;
        doc.validate(&req, &recipe, &policy.generated_dirs)?;
        plan.observe(ACTION, Some(doc.manifest.clone()))?;
        let mut files: BTreeMap<_,_> = doc.payloads().map(|(n,b)| (b.clone(), work.join(n))).collect();
        let bytes = serde_json::to_vec(&doc)?;
        ensure!(bytes.len() <= 96 << 20, "metadata too large");
        let digest = Blob::bytes(&bytes);
        fs::write(&manifest_file, bytes)?;
        files.insert(digest.clone(), manifest_file.clone());
        remote.put(&files).await?;
        remote.publish(&recipe, &digest, &objects).await?;
        // Hide unexported intermediates and dirty temp files even on a miss.
        fs::rename(work.join("target"), work.join("cold"))?;
        fs::create_dir(work.join("target"))?;
        for (name, _) in doc.payloads().filter(|(name,_)| name.starts_with("target/")) {
            let dest = work.join(name);
            fs::create_dir_all(dest.parent().context("output parent")?)?;
            fs::hard_link(work.join("cold").join(&name[7..]), dest)?;
        }
        fs::rename(work.join("tmp"), work.join("cold-tmp"))?;
        for sub in ["tmp", "tmp/home", "tmp/cargo"] { fs::create_dir(work.join(sub))?; }
        (doc, digest, compiles, probes)
    };
    let usable_ms = start.elapsed().as_millis();
    let mut launched = 0;
    let mut success = true;
    for launch in &doc.meta.launch {
        launched += 1;
        if !launch.run(&policy, work).await? { success = false; break; }
    }
    if let Some(dest) = &req.output { export(work, dest, &doc)?; }
    let requested: u64 = doc.destinations(&objects).keys().map(|b| b.size).sum();
    eprintln!("KIRI {}", json!({"outcome":if hit.is_some() {"hit"} else {"published"},
        "recipe":recipe, "manifest":record, "compiles":compiles, "probes":probes,
        "cargo_units":doc.meta.cargo_units, "harnesses":doc.meta.launch.len(), "launched":launched,
        "passed":success, "prep_ms":prep_ms, "lookup_ms":lookup_ms, "usable_ms":usable_ms,
        "total_ms":start.elapsed().as_millis(), "payload_bytes":requested,
        "requested_bytes":if hit.is_some() { requested } else { 0 }, "manifest_bytes":record.size,
        "unit_reads":unit_reads,"unit_bytes":unit_bytes, "omitted_logical_bytes":doc.meta.omitted_bytes,"storage":remote.stats()}));
    Ok(success)
}

#[tokio::main(worker_threads=4)]
async fn main() -> std::process::ExitCode {
    let start = Instant::now();
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("signal");
    let result = tokio::select! {
        biased;
        _ = term.recv() => Err(anyhow::anyhow!("cancelled")),
        _ = tokio::signal::ctrl_c() => Err(anyhow::anyhow!("cancelled")),
        result = run(start) => result,
    };
    match result {
        Ok(true) => std::process::ExitCode::SUCCESS,
        Ok(false) => std::process::ExitCode::from(101),
        Err(error) => {
            // Never print server diagnostics, request metadata or private key paths.
            let reason = if let Some(status) = error.downcast_ref::<tonic::Status>() {
                format!("storage {:?}", status.code())
            } else if let Some(text) = error.downcast_ref::<&'static str>() {
                text.to_string()
            } else { "operation refused or failed".to_string() };
            eprintln!("KIRI {}", json!({"outcome":"failed", "reason":reason,
                                        "total_ms":start.elapsed().as_millis()}));
            std::process::ExitCode::FAILURE
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn final_manifest_binds_execution_inventory_and_output_scope() -> Result<()> {
        let request = Request::parse(vec!["check".into()])?;
        let graph = Graph::from([(ACTION.into(), Action { inputs: Blob::bytes(b"test input"), deps: vec![] })]);
        let mut plan = Plan::new(graph, vec![Need::new(ACTION, META)])?;
        let recipe = plan.recipe(ACTION).clone();
        plan.observe(ACTION,None)?;
        let Some(Work::Build(_,execution)) = plan.ready(1)?.pop() else { bail!("missing build") };
        let tmp = tempfile::tempdir()?;
        let mut built = Built::default();
        built.cargo_units = 1;
        let mut doc = make_document(tmp.path(),built,recipe.clone(),execution.clone())?;
        doc.validate(&request,&recipe,&[])?;
        doc.manifest.execution = Blob::bytes(b"different inputs");
        assert!(doc.validate(&request,&recipe,&[]).is_err());
        doc.manifest.execution = execution;
        doc.meta.diagnostics.push("switched".into());
        assert!(doc.validate(&request,&recipe,&[]).is_err());
        doc.meta.diagnostics.clear();
        for path in ["/absolute", "target/../redirect", "src/Cargo.toml", "target//ambiguous"] {
            doc.manifest.outputs.insert(path.to_string(),Blob::bytes(b"unexpected"));
            assert!(doc.validate(&request,&recipe,&[]).is_err());
            doc.manifest.outputs.remove(path);
        }
        Ok(())
    }
}
