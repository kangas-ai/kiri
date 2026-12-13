//! Opt-in learned Cargo graph for pure path-library test workspaces. Capture is
//! an actual Cargo run, not a reconstruction from package names. A distinct
//! recipe is used for replay in a narrower per-package namespace.
use crate::{cargo::{self, Built, Launch, Request}, policy::{self, Inventory, Policy}};
use anyhow::{ensure, Context, Result};
use crate::Remote;
use cargo_kiri::{safe, Action, Blob, Graph, Manifest, Need, Plan, Work};
use futures_util::{stream, StreamExt, TryStreamExt};
use serde::{Deserialize, Serialize};
use std::{collections::{BTreeMap, BTreeSet}, fs::{self, File}, path::{Path, PathBuf}};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Unit {
    cwd: String,
    args: Vec<String>,
    env: BTreeMap<String,String>,
    package: String,
    deps: BTreeSet<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Blueprint {
    shape: Blob,
    units: BTreeMap<String,Unit>,
    launches: Vec<Launch>,
}

fn argument<'a>(argv: &'a [String], key: &str) -> Result<&'a str> {
    Ok(argv.windows(2).find(|p| p[0] == key).context("unsupported rustc command")?[1].as_str())
}

fn parse(cwd: String, args: Vec<String>, env: BTreeMap<String,String>) -> Result<(String,Unit)> {
    ensure!(args.first().is_some_and(|s| s == "/opt/rust/bin/rustc") && cwd == "/src",
            "unit mode requires native workspace compiler");
    let package = env.get("CARGO_MANIFEST_DIR").context("no package directory")?
        .strip_prefix("/src/").context("only path dependencies in subdirectories")?.to_string();
    safe(&package)?;
    ensure!(!env.contains_key("OUT_DIR") && env.keys().all(|k| cargo::allowed(k) && k != "CARGO_MAKEFLAGS"),
            "custom builds unsupported in unit mode");
    let krate = argument(&args, "--crate-name")?;
    let dir = argument(&args, "--out-dir")?;
    ensure!(matches!(dir, "/target/debug/deps"|"/target/release/deps"), "unsupported target directory");
    let suffix = args.iter().find_map(|s| s.strip_prefix("extra-filename=")).context("rustc filename")?;
    ensure!(suffix.starts_with('-') && suffix[1..].bytes().all(|b| b.is_ascii_hexdigit()), "unexpected suffix");
    let output = if args.iter().any(|a| a == "--test") {
        format!("{dir}/{krate}{suffix}")
    } else {
        ensure!(matches!(argument(&args, "--crate-type")?, "lib" | "rlib"), "non-library unit");
        format!("{dir}/lib{krate}{suffix}.rlib")
    };
    safe(&output[1..])?;
    let mut deps = BTreeSet::new();
    for arg in &args {
        ensure!(!arg.contains("incremental=") && !arg.starts_with('@') && !arg.starts_with("--extern="),
                "unsupported compiler flag");
    }
    for pair in args.windows(2).filter(|p| p[0] == "--extern") {
        let (_, path) = pair[1].split_once('=').context("unsupported extern")?;
        ensure!(path.starts_with(&format!("{dir}/")) && path.ends_with(".rlib"), "non-library dependency");
        safe(&path[1..])?;
        deps.insert(path.to_string());
    }
    Ok((output, Unit { cwd, args, env, package, deps }))
}

fn capture(work: &Path, shape: &Blob, built: Built) -> Result<Blueprint> {
    let mut units = BTreeMap::new();
    for entry in cargo::trace(work,"units")?.lines() {
        safe(entry)?;
        let args = cargo::trace(work, &format!("{entry}/argv"))?;
        let mut words = args.split_terminator('\0').map(ToOwned::to_owned);
        let cwd = words.next().context("missing working directory")?;
        let mut env = BTreeMap::new();
        for pair in cargo::trace(work,&format!("{entry}/env"))?.split_terminator('\0') {
            let (key, value) = pair.split_once('=').context("bad capture")?;
            if cargo::allowed(key) && key != "CARGO_MAKEFLAGS" { env.insert(key.to_owned(),value.to_owned()); }
        }
        let (output, unit) = parse(cwd, words.collect(), env)?;
        cargo::confined(work, &output[1..])?;
        ensure!(units.insert(output,unit).is_none(), "duplicate compiler unit");
    }
    ensure!(units.len() == built.compiles && !built.launch.is_empty(), "incomplete Cargo trace");
    Ok(Blueprint { shape: shape.clone(), units, launches: built.launch })
}

fn graph(bp: &Blueprint, source: &Inventory) -> Result<Plan> {
    let mut graph = Graph::new();
    ensure!(!bp.units.is_empty() && bp.units.len() <= 4096, "unit count");
    for (name,unit) in &bp.units {
        let (parsed, validated) = parse(unit.cwd.clone(), unit.args.clone(), unit.env.clone())?;
        ensure!(parsed == *name && validated.deps == unit.deps && validated.package == unit.package,
                "inconsistent unit");
        let prefix = format!("{}/", unit.package);
        let files: Vec<_> = source.iter().filter(|(k,_)| k.starts_with(&prefix)).collect();
        ensure!(!files.is_empty(), "missing package");
        let inputs = Blob::of(&("kiri/isolated-rustc/1", &bp.shape, unit, files))?;
        // Rustc reads transitive libraries via -L dependency even if absent
        // from the direct --extern list. Declare the full transitive closure.
        let mut closure = BTreeSet::new();
        let mut pending: Vec<_> = unit.deps.iter().collect();
        while let Some(dep) = pending.pop() {
            if closure.insert(dep) {
                pending.extend(&bp.units.get(dep).context("unknown external library")?.deps);
            }
        }
        let deps = closure.into_iter().map(|n| Need::new(n,"artifact")).collect();
        graph.insert(name.clone(),Action { inputs, deps });
    }
    let mut roots = vec![];
    for item in &bp.launches {
        item.validate()?;
        roots.push(Need::new(&item.args[0], "artifact"));
    }
    Plan::new(graph,roots)
}

async fn read_json<T: serde::de::DeserializeOwned>(remote: &Remote, digest: Blob, root: &Path) -> Result<T> {
    let tmp = tempfile::tempdir_in(root)?;
    let path = tmp.path().join("record");
    remote.fetch(&BTreeMap::from([(digest,path.clone())])).await?;
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

async fn publish(remote: &Remote, root: &Path, recipe: &Blob, value: &impl Serialize,
                 mut files: BTreeMap<Blob, PathBuf>) -> Result<()> {
    let tmp = tempfile::tempdir_in(root)?;
    let bytes = serde_json::to_vec(value)?;
    ensure!(bytes.len() <= 96 << 20, "record bound");
    let digest = Blob::bytes(&bytes);
    let path = tmp.path().join("record");
    fs::write(&path, bytes)?;
    files.insert(digest.clone(), path);
    remote.put(&files).await?;
    remote.publish(recipe, &digest, tmp.path()).await
}

async fn rustc(policy: &Policy, work: &Path, source: &Inventory, unit: &Unit, output: &str,
               inputs: &[(String,Blob)], objects: &Path) -> Result<(Blob,PathBuf)> {
    let sandbox = tempfile::tempdir_in(work)?;
    let root = sandbox.path();
    for dir in ["src", "target", "pilot", "tmp", "tmp/home", "tmp/cargo"] {
        fs::create_dir(root.join(dir))?;
    }
    cargo::scripts(root)?;
    let prefix = format!("{}/",unit.package);
    for (name,(mode,_)) in source.iter().filter(|(k,_)| k.starts_with(&prefix)) {
        let dest = root.join("src").join(name);
        if *mode == 0o40755 { fs::create_dir_all(dest)?; continue; }
        fs::create_dir_all(dest.parent().context("package parent")?)?;
        fs::hard_link(work.join("src").join(name),dest)?;
    }
    for (name,blob) in inputs {
        let dest = root.join(&name[1..]);
        fs::create_dir_all(dest.parent().context("dependency parent")?)?;
        // /target is writable. Never expose mutable aliases to the content store.
        fs::copy(objects.join(&blob.hash),dest)?;
    }
    let result = root.join(&output[1..]);
    fs::create_dir_all(result.parent().context("target parent")?)?;
    let mut command = policy::sandbox(policy,root,&unit.cwd,true,&unit.env)?;
    let ok = command.args(&unit.args).status().await?;
    ensure!(ok.success(), "isolated rustc failed");
    let file = cargo::confined(root, &output[1..])?;
    let digest = Blob::read(File::open(&file)?)?;
    let dest = objects.join(&digest.hash);
    if let Err(e) = fs::hard_link(file,&dest) {
        ensure!(e.kind() == std::io::ErrorKind::AlreadyExists && Blob::read(File::open(&dest)?)? == digest,
                "object collision");
    }
    Ok((digest,dest))
}

pub async fn build(remote: &Remote, p: &Policy, work: &Path, request: &Request,
                   source: &Inventory, platform: &Blob) -> Result<Built> {
    let layout: Vec<_> = source.iter().map(|(name,(mode,b))| (name,mode,(!name.ends_with(".rs")).then_some(b))).collect();
    let shape = Blob::of(&("kiri/blueprint/1",platform,layout,request))?;
    let mut built = Built::default();
    let bp = if let Some(record) = remote.lookup(&shape).await? {
        let bp: Blueprint = read_json(remote,record,work).await?;
        ensure!(bp.shape == shape, "blueprint mismatch");
        bp
    } else {
        let cold = cargo::compile(p,work,request).await?;
        built.compiles = cold.compiles;
        built.probes = cold.probes;
        built.omitted_bytes = cold.omitted_bytes;
        let bp = capture(work,&shape,cold)?;
        let _ = graph(&bp,source)?;
        publish(remote,work,&shape,&bp,BTreeMap::new()).await?;
        fs::rename(work.join("target"),work.join("capture"))?;
        fs::create_dir(work.join("target"))?;
        bp
    };
    let mut plan = graph(&bp,source)?;
    let objects = work.join("units");
    fs::create_dir(&objects)?;
    let mut available = BTreeMap::<String,Blob>::new();
    let mut reads = 0;
    let mut read_bytes = 0;
    let mut lookups = 0;
    let mut executed = 0;
    loop {
        let wave = plan.ready(p.jobs)?;
        let mut needed = BTreeMap::new();
        for (edge,b) in plan.downloads()? {
            let path = objects.join(&b.hash);
            if !path.exists() {
                needed.insert(b.clone(),path);
            }
            available.insert(edge.action,b);
        }
        reads += needed.len();
        read_bytes += needed.keys().map(|b|b.size).sum::<u64>();
        remote.fetch(&needed).await?;
        if wave.is_empty() { break; }
        let mut actions = Vec::new();
        for item in wave {
            let (id,exec) = match item {
                Work::Lookup(n) => { lookups += 1; (n,None) },
                Work::Build(n,e) => { executed += 1; (n,Some(e)) },
            };
            let inputs = if exec.is_some() {
                let mut closure = BTreeSet::new();
                let mut pending: Vec<_> = bp.units[&id].deps.iter().collect();
                while let Some(dep) = pending.pop() {
                    if closure.insert(dep) { pending.extend(&bp.units[dep].deps); }
                }
                closure.into_iter().map(|name| Ok((name.clone(),available.get(name).context("missing operand")?.clone())))
                    .collect::<Result<Vec<_>>>()?
            } else { vec![] };
            actions.push((plan.recipe(&id).clone(), id,exec,inputs));
        }
        let items: Vec<_> = stream::iter(actions).map(|(recipe,id,exec,inputs)| {
            let objects = &objects;
            let units = &bp.units;
            async move {
                let record = if let Some(execution) = exec {
                    let (artifact,path) = rustc(p,work,source,&units[&id],&id,&inputs,objects).await?;
                    let result = Manifest { recipe: recipe.clone(), execution,
                        outputs: BTreeMap::from([("artifact".into(),artifact.clone())]) };
                    publish(remote,work,&recipe,&result,BTreeMap::from([(artifact,path)])).await?;
                    Some(result)
                } else if let Some(record) = remote.lookup(&recipe).await? {
                    Some(read_json::<Manifest>(remote,record,work).await?)
                } else { None };
                Ok::<_,anyhow::Error>((id,record))
            }
        }).buffer_unordered(p.jobs.min(8)).try_collect().await?;
        for (id,record) in items {
            if let Some(item) = &record {
                ensure!(item.outputs.len() == 1, "unexpected unit results");
                available.insert(id.clone(),item.outputs.get("artifact").context("missing unit")?.clone());
            }
            plan.observe(&id,record)?;
        }
    }
    for launch in &bp.launches {
        let name = &launch.args[0];
        let artifact = available.get(name).context("missing final program")?;
        let dest = work.join(&name[1..]);
        fs::create_dir_all(dest.parent().context("output parent")?)?;
        fs::copy(objects.join(&artifact.hash), &dest)?;
        policy::stamp(&dest,0o755,p.epoch)?;
        built.files.insert(name[1..].to_string());
    }
    built.compiles += executed;
    built.cargo_units = bp.units.len();
    built.launch = bp.launches;
    built.unit_reads = reads;
    built.unit_bytes = read_bytes;
    eprintln!("KIRI_UNITS {}", serde_json::json!({"unit_lookups":lookups,"unit_compiles":executed,
        "capture_compiles":built.compiles-executed,"unit_blob_reads":reads,"unit_bytes":read_bytes}));
    Ok(built)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refuse_custom_script_and_proc_macro_commands() {
        let args = ["/opt/rust/bin/rustc","--crate-name","derive_me","--out-dir","/target/debug/deps",
            "-C","extra-filename=-abcd","--crate-type","proc-macro"].map(str::to_string).to_vec();
        let env = BTreeMap::from([("CARGO_MANIFEST_DIR".to_string(),"/src/macro".to_string())]);
        assert!(parse("/src".into(),args.clone(),env.clone()).is_err());
        let mut direct = args;
        *direct.last_mut().unwrap() = "lib".into();
        assert!(parse("/src".into(),direct.clone(),env.clone()).is_ok());
        let mut custom = env;
        custom.insert("OUT_DIR".into(),"/target/build/out".into());
        assert!(parse("/src".into(),direct,custom).is_err());
    }
}
