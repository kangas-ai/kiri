//! Opt-in learned Cargo graph for pure path and SDK-library test workspaces. Capture is
//! an actual Cargo run, not a reconstruction from package names. A distinct
//! recipe is used for replay in a narrower per-package namespace.
use crate::Remote;
use crate::{
    cargo::{self, Built, Launch, Request},
    policy::{self, Inventory, Policy},
};
use anyhow::{ensure, Context, Result};
use cargo_kiri::{safe, Action, Blob, Graph, Manifest, Need, Plan, Work};
use futures_util::{stream, StreamExt, TryStreamExt};
use serde::{Deserialize, Serialize};
mod pair;
use pair::Pair;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    path::{Path, PathBuf},
};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Unit {
    cwd: String,
    args: Vec<String>,
    env: BTreeMap<String, String>,
    package: String,
    deps: BTreeSet<String>,
}

impl Unit {
    // The recipe and rustc sandbox must see the same ordered package subtree.
    // SDK crates are bound by the blueprint shape, not by host source files.
    fn source_files<'a>(
        &self,
        source: &'a Inventory,
    ) -> Result<impl Iterator<Item = (&'a String, &'a (u32, Blob))>> {
        let prefix = if let Some(dir) = self.package.strip_prefix("/src/") {
            let prefix = format!("{dir}/");
            ensure!(
                source.contains_key(&format!("{prefix}Cargo.toml")),
                "missing package"
            );
            Some(prefix)
        } else {
            ensure!(
                source.contains_key("Cargo.lock"),
                "vendor requires workspace lock"
            );
            None
        };
        Ok(prefix.into_iter().flat_map(move |prefix| {
            source
                .range(prefix.clone()..)
                .take_while(move |(name, _)| name.starts_with(&prefix))
        }))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Blueprint {
    shape: Blob,
    units: BTreeMap<String, Unit>,
    pairs: BTreeMap<String, Pair>,
    launches: Vec<Launch>,
    inventory: BTreeSet<Blob>,
}

fn argument<'a>(argv: &'a [String], key: &str) -> Result<&'a str> {
    Ok(argv
        .windows(2)
        .find(|p| p[0] == key)
        .context("unsupported rustc command")?[1]
        .as_str())
}

fn parse(cwd: String, args: Vec<String>, env: BTreeMap<String, String>) -> Result<(String, Unit)> {
    ensure!(
        args.first().is_some_and(|s| s == "/opt/rust/bin/rustc"),
        "unexpected compiler"
    );
    let package = env
        .get("CARGO_MANIFEST_DIR")
        .context("no package directory")?
        .clone();
    safe(
        package
            .strip_prefix('/')
            .context("relative manifest directory")?,
    )?;
    if let Some(dir) = package.strip_prefix("/opt/vendor/") {
        // Cargo's directory source is a flat, read-only part of the attested SDK.
        ensure!(
            !dir.contains('/') && (cwd == "/src" || cwd == package),
            "unexpected vendor directory"
        );
    } else {
        ensure!(
            package.starts_with("/src/") && cwd == "/src",
            "unsupported dependency source"
        );
    }
    ensure!(
        !env.contains_key("OUT_DIR")
            && env
                .keys()
                .all(|k| cargo::allowed(k) && k != "CARGO_MAKEFLAGS"),
        "custom builds unsupported in unit mode"
    );
    let krate = argument(&args, "--crate-name")?;
    let dir = argument(&args, "--out-dir")?;
    ensure!(
        matches!(dir, "/target/debug/deps" | "/target/release/deps"),
        "unsupported target directory"
    );
    let suffix = args
        .iter()
        .find_map(|s| s.strip_prefix("extra-filename="))
        .context("rustc filename")?;
    ensure!(
        suffix.starts_with('-') && suffix[1..].bytes().all(|b| b.is_ascii_hexdigit()),
        "unexpected suffix"
    );
    let output = if args.iter().any(|a| a == "--test") {
        format!("{dir}/{krate}{suffix}")
    } else {
        ensure!(
            matches!(argument(&args, "--crate-type")?, "lib" | "rlib"),
            "non-library unit"
        );
        format!("{dir}/lib{krate}{suffix}.rlib")
    };
    safe(&output[1..])?;
    let mut deps = BTreeSet::new();
    for arg in &args {
        ensure!(
            !arg.contains("incremental=") && !arg.starts_with('@') && !arg.starts_with("--extern="),
            "unsupported compiler flag"
        );
    }
    for pair in args.windows(2).filter(|p| p[0] == "--extern") {
        let (_, path) = pair[1].split_once('=').context("unsupported extern")?;
        // Syntax only: capture and graph both require a verified producer for every .rmeta.
        if !path.starts_with(&format!("{dir}/"))
            || !(path.ends_with(".rlib") || path.ends_with(".rmeta"))
        {
            let reason = if !path.starts_with(&format!("{dir}/")) {
                "extern: outside output directory"
            } else if path.ends_with(".so") {
                "extern: shared library"
            } else {
                "extern: unsupported suffix"
            };
            return Err(anyhow::Error::msg(reason));
        }
        safe(&path[1..])?;
        deps.insert(path.to_string());
    }
    Ok((
        output,
        Unit {
            cwd,
            args,
            env,
            package,
            deps,
        },
    ))
}

fn read_unit(work: &Path, entry: &str) -> Result<(String, Vec<String>, BTreeMap<String, String>)> {
    safe(entry)?;
    let args = cargo::trace(work, &format!("{entry}/argv"))?;
    let mut words = args.split_terminator('\0').map(ToOwned::to_owned);
    let cwd = words.next().context("missing working directory")?;
    let mut env = BTreeMap::new();
    for pair in cargo::trace(work, &format!("{entry}/env"))?.split_terminator('\0') {
        let (key, value) = pair.split_once('=').context("bad capture")?;
        if cargo::allowed(key) && key != "CARGO_MAKEFLAGS" {
            env.insert(key.to_owned(), value.to_owned());
        }
    }
    Ok((cwd, words.collect(), env))
}

fn capture(work: &Path, shape: &Blob, built: Built) -> Result<Blueprint> {
    let mut units = BTreeMap::new();
    for entry in cargo::trace(work, "units")?.lines() {
        let (cwd, args, env) = read_unit(work, entry)?;
        let (output, unit) = parse(cwd, args, env)?;
        ensure!(
            units.insert(output, unit).is_none(),
            "duplicate compiler unit"
        );
    }
    let vendors: BTreeSet<_> = units
        .values()
        .filter(|u| u.package.starts_with("/opt/vendor/"))
        .map(|u| format!("{}/Cargo.toml", u.package))
        .collect();
    ensure!(
        vendors == built.vendor_manifests,
        "vendor trace differs from Cargo resolution"
    );
    ensure!(
        units.len() == built.compiles && !built.launch.is_empty(),
        "incomplete Cargo trace"
    );
    let mut pairs = BTreeMap::new();
    for id in paired_producers(&units)? {
        let manifest = format!("{}/Cargo.toml", units[&id].package);
        ensure!(
            built.vendor_archives.contains(&(manifest, id.clone())),
            "extern: metadata, unreported vendor archive"
        );
        let (proof, _) = Pair::capture(work, &id)?;
        pairs.insert(id, proof);
    }
    for output in units.keys() {
        cargo::confined(work, &output[1..])?;
    }
    Ok(Blueprint {
        shape: shape.clone(),
        units,
        pairs,
        launches: built.launch,
        inventory: built.inventory,
    })
}

fn archive_for_metadata(path: &str) -> Option<String> {
    path.strip_suffix(".rmeta")
        .map(|stem| format!("{stem}.rlib"))
}

// A pipelined rlib can take metadata directly; a final link cannot. Only accept
// the observed default-output form, never redirected, repeated or implicit emits.
fn paired_library(unit: &Unit) -> bool {
    let args = &unit.args;
    if args.iter().any(|a| {
        a == "--test"
            || a.starts_with("-o")
            || a.starts_with("--out-dir=")
            || a.starts_with("--crate-name=")
            || a.starts_with("--crate-type=")
    }) {
        return false;
    }
    for key in ["--crate-name", "--crate-type", "--out-dir"] {
        if args.iter().filter(|a| *a == key).count() != 1 {
            return false;
        }
    }
    let suffixes: Vec<_> = args
        .iter()
        .enumerate()
        .filter(|(_, s)| s.contains("extra-filename="))
        .collect();
    if !matches!(suffixes.as_slice(), [(i, s)] if *i > 0 && args[*i-1] == "-C" && s.starts_with("extra-filename="))
    {
        return false;
    }
    emissions(args).is_some_and(|kinds| kinds.contains("metadata") && kinds.contains("link"))
}

fn emissions(args: &[String]) -> Option<BTreeSet<&str>> {
    let mut emits = args.iter().enumerate().filter_map(|(i, a)| {
        if a == "--emit" {
            Some(args.get(i + 1).map(String::as_str).unwrap_or(""))
        } else {
            a.strip_prefix("--emit=")
        }
    });
    let emit = emits.next()?;
    let kinds: BTreeSet<_> = emit.split(',').collect();
    (emits.next().is_none()
        && emit.split(',').count() == kinds.len()
        && kinds
            .iter()
            .all(|k| matches!(*k, "metadata" | "link" | "dep-info")))
    .then_some(kinds)
}

fn paired_producers(units: &BTreeMap<String, Unit>) -> Result<BTreeSet<String>> {
    let mut producers = BTreeSet::new();
    for consumer in units.values() {
        for id in consumer
            .deps
            .iter()
            .filter_map(|path| archive_for_metadata(path))
        {
            let producer = units
                .get(&id)
                .context("extern: metadata, unknown producer")?;
            ensure!(
                producer.package.starts_with("/opt/vendor/")
                    && producer.deps.is_empty()
                    && paired_library(producer),
                "extern: metadata, pair without verified vendor emission"
            );
            ensure!(
                paired_library(consumer),
                "extern: metadata, vendor pair, emits metadata+link"
            );
            producers.insert(id);
        }
    }
    Ok(producers)
}

fn operands(unit: &Unit, units: &BTreeMap<String, Unit>) -> Result<Vec<Need>> {
    let linking_test = unit.args.iter().any(|a| a == "--test");
    let mut closure = BTreeSet::new();
    let mut visited = BTreeSet::new();
    let mut pending: Vec<_> = unit.deps.iter().map(|p| (p, true)).collect();
    while let Some((path, direct)) = pending.pop() {
        let need = if let Some(archive) = archive_for_metadata(path) {
            if linking_test && !direct {
                // The direct --extern belongs to an upstream rlib. This test's
                // linker discovers the verified archive via its captured -L.
                ensure!(
                    emissions(&unit.args).is_some_and(|kinds| kinds.contains("link")),
                    "unverified transitive link demand"
                );
                let (dir, _) = path.rsplit_once('/').context("metadata directory")?;
                ensure!(
                    unit.args
                        .windows(2)
                        .any(|p| p[0] == "-L" && p[1] == format!("dependency={dir}")),
                    "missing transitive library search directory"
                );
                Need::new(&archive, "artifact")
            } else {
                Need::new(&archive, "metadata")
            }
        } else {
            Need::new(path, "artifact")
        };
        let producer = units
            .get(&need.action)
            .context("unknown external library")?;
        if visited.insert(need.action.clone()) {
            pending.extend(producer.deps.iter().map(|p| (p, false)));
        }
        closure.insert(need);
    }
    Ok(closure.into_iter().collect())
}

fn operand_path(need: &Need) -> Result<String> {
    match need.output.as_str() {
        "metadata" => pair::metadata_path(&need.action),
        "artifact" => Ok(need.action.clone()),
        _ => anyhow::bail!("unknown compiler operand"),
    }
}

fn graph(bp: &Blueprint, source: &Inventory) -> Result<Plan> {
    let mut graph = Graph::new();
    ensure!(!bp.units.is_empty() && bp.units.len() <= 4096, "unit count");
    ensure!(
        paired_producers(&bp.units)? == bp.pairs.keys().cloned().collect(),
        "inconsistent registry pairs"
    );
    for pair in bp.pairs.values() {
        pair.validate()?;
    }
    for (name, unit) in &bp.units {
        let (parsed, validated) = parse(unit.cwd.clone(), unit.args.clone(), unit.env.clone())?;
        ensure!(
            parsed == *name && validated.deps == unit.deps && validated.package == unit.package,
            "inconsistent unit"
        );
        let files: Vec<_> = unit.source_files(source)?.collect();
        let inputs = Blob::of(&(
            "kiri/isolated-rustc/3",
            &bp.shape,
            unit,
            bp.pairs.get(name),
            files,
        ))?;
        let deps = operands(unit, &bp.units)?;
        graph.insert(name.clone(), Action { inputs, deps });
    }
    let mut roots = vec![];
    for item in &bp.launches {
        item.validate()?;
        roots.push(Need::new(&item.args[0], "artifact"));
    }
    Plan::new(graph, roots)
}

async fn read_json<T: serde::de::DeserializeOwned>(
    remote: &Remote,
    digest: Blob,
    root: &Path,
) -> Result<T> {
    let tmp = tempfile::tempdir_in(root)?;
    let path = tmp.path().join("record");
    Ok(serde_json::from_slice(
        &crate::record(remote, &digest, &path).await?,
    )?)
}

async fn publish(
    remote: &Remote,
    root: &Path,
    recipe: &Blob,
    value: &impl Serialize,
    mut files: BTreeMap<Blob, PathBuf>,
) -> Result<()> {
    let tmp = tempfile::tempdir_in(root)?;
    let bytes = serde_json::to_vec(value)?;
    ensure!(bytes.len() <= 96 << 20, "record bound");
    let digest = Blob::bytes(&bytes);
    let path = tmp.path().join("record");
    fs::write(&path, bytes)?;
    files.insert(digest.clone(), path);
    remote
        .publish_files(recipe, &digest, files, tmp.path())
        .await
}

// Both cache hits and freshly built objects go through the same last check.
// Copy to a private view (never a writable hardlink) and hash the bytes that
// rustc or the test runner will actually open, not just a CAS filename.
fn copy_operand(objects: &Path, blob: &Blob, dest: &Path) -> Result<()> {
    blob.validate()?;
    let source = cargo::confined(objects, &blob.hash)?;
    ensure!(
        source.metadata()?.len() == blob.size,
        "operand size mismatch"
    );
    fs::copy(source, dest)?;
    ensure!(
        Blob::read(File::open(dest)?)? == *blob,
        "operand digest mismatch"
    );
    Ok(())
}

async fn rustc(
    policy: &Policy,
    work: &Path,
    source: &Inventory,
    blueprint: &Blueprint,
    output: &str,
    inputs: &[(String, Blob)],
    objects: &Path,
) -> Result<(BTreeMap<String, Blob>, BTreeMap<Blob, PathBuf>)> {
    let unit = blueprint
        .units
        .get(output)
        .context("missing compiler unit")?;
    let pair = blueprint.pairs.get(output);
    let sandbox = tempfile::tempdir_in(work)?;
    let root = sandbox.path();
    for dir in ["src", "target", "pilot", "tmp", "tmp/home", "tmp/cargo"] {
        fs::create_dir(root.join(dir))?;
    }
    cargo::scripts(root)?;
    for (name, (mode, _)) in unit.source_files(source)? {
        let dest = root.join("src").join(name);
        if *mode == 0o40755 {
            fs::create_dir_all(dest)?;
            continue;
        }
        fs::create_dir_all(dest.parent().context("package parent")?)?;
        fs::hard_link(work.join("src").join(name), dest)?;
    }
    for (name, blob) in inputs {
        let dest = root.join(&name[1..]);
        fs::create_dir_all(dest.parent().context("dependency parent")?)?;
        // /target is writable. Never expose mutable aliases to the content store.
        copy_operand(objects, blob, &dest)?;
    }
    let result = root.join(&output[1..]);
    fs::create_dir_all(result.parent().context("target parent")?)?;
    let mut command = policy::sandbox(policy, root, &unit.cwd, true, &unit.env)?;
    let ok = command.args(&unit.args).status().await?;
    ensure!(ok.success(), "isolated rustc failed");
    if let Some(pair) = pair {
        return Ok((pair.outputs(), pair.store_replay(root, output, objects)?));
    }
    let file = cargo::confined(root, &output[1..])?;
    let digest = Blob::read(File::open(&file)?)?;
    let dest = objects.join(&digest.hash);
    // Only the coordinator writes this invocation-private directory; no await between checking and placing.
    match dest.symlink_metadata() {
        Ok(_) => ensure!(
            Blob::read(crate::local::regular(&dest)?)? == digest,
            "object collision"
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            crate::local::place(
                &file,
                &dest,
                &digest,
                true,
                false,
                &mut crate::local::Io::default(),
            )?;
        }
        Err(e) => return Err(e.into()),
    }
    Ok((
        BTreeMap::from([("artifact".into(), digest.clone())]),
        BTreeMap::from([(digest, dest)]),
    ))
}

// Unit-specific output contracts supplement (never replace) planner admission.
// Do not expose even one operand to a later compiler until the entire record passes.
fn observe_unit(
    plan: &mut Plan,
    available: &mut BTreeMap<Need, Blob>,
    id: &str,
    record: Option<Manifest>,
    pair: Option<&Pair>,
) -> Result<()> {
    let Some(item) = record else {
        return plan.observe(id, None);
    };
    if let Some(pair) = pair {
        ensure!(
            item.outputs == pair.outputs(),
            "registry result does not match captured pair"
        );
    } else {
        ensure!(
            item.outputs.len() == 1 && item.outputs.contains_key("artifact"),
            "unexpected unit results"
        );
    }
    let outputs = item.outputs.clone();
    plan.observe(id, Some(item))?;
    available.extend(
        outputs
            .into_iter()
            .map(|(name, blob)| (Need::new(id, &name), blob)),
    );
    Ok(())
}

pub async fn build(
    remote: &Remote,
    p: &Policy,
    work: &Path,
    request: &Request,
    source: &Inventory,
    platform: &Blob,
) -> Result<Built> {
    if !p.generated_dirs.is_empty() {
        let mut built = cargo::compile(p, work, request).await?;
        built.cargo_boundary = true;
        return Ok(built);
    }
    let layout: Vec<_> = source
        .iter()
        .map(|(name, (mode, b))| (name, mode, (!name.ends_with(".rs")).then_some(b)))
        .collect();
    let shape = Blob::of(&("kiri/blueprint/3", platform, layout, request))?;
    let mut built = Built::default();
    let (bp, learned) = if let Some(record) = remote.lookup(&shape).await? {
        let bp: Blueprint = read_json(remote, record, work).await?;
        ensure!(bp.shape == shape, "blueprint mismatch");
        (bp, false)
    } else {
        let cold = cargo::compile(p, work, request).await?;
        if cold.cargo_boundary {
            // Use this very Cargo result. No second compilation, no blueprint
            // or unit publication, no assumptions about rerun-if-changed.
            return Ok(cold);
        }
        built.compiles = cold.compiles;
        built.probes = cold.probes;
        built.omitted_bytes = cold.omitted_bytes;
        let bp = capture(work, &shape, cold)?;
        fs::rename(work.join("target"), work.join("capture"))?;
        fs::create_dir(work.join("target"))?;
        (bp, true)
    };
    let mut plan = graph(&bp, source)?;
    let objects = work.join("units");
    fs::create_dir(&objects)?;
    let mut available = BTreeMap::<Need, Blob>::new();
    let mut reads = 0;
    let mut read_bytes = 0;
    let mut lookups = 0;
    let mut executed = 0;
    loop {
        let wave = plan.ready(p.jobs)?;
        if wave.is_empty() || wave.iter().any(|w| matches!(w, Work::Build(..))) {
            let (count, bytes) =
                pair::download(remote, &objects, &plan.downloads()?, &bp.pairs).await?;
            reads += count;
            read_bytes += bytes;
        }
        if wave.is_empty() {
            break;
        }
        let mut actions = Vec::new();
        for item in wave {
            let (id, exec) = match item {
                Work::Lookup(n) => {
                    lookups += 1;
                    (n, None)
                }
                Work::Build(n, e) => {
                    executed += 1;
                    (n, Some(e))
                }
            };
            let inputs = if exec.is_some() {
                plan.operands(&id)
                    .iter()
                    .map(|need| {
                        Ok((
                            operand_path(need)?,
                            available.get(need).context("missing operand")?.clone(),
                        ))
                    })
                    .collect::<Result<Vec<_>>>()?
            } else {
                vec![]
            };
            actions.push((plan.recipe(&id).clone(), id, exec, inputs));
        }
        let items: Vec<_> = stream::iter(actions)
            .map(|(recipe, id, exec, inputs)| {
                let objects = &objects;
                let blueprint = &bp;
                async move {
                    let record = if let Some(execution) = exec {
                        let (outputs, files) =
                            rustc(p, work, source, blueprint, &id, &inputs, objects).await?;
                        let result = Manifest {
                            recipe: recipe.clone(),
                            execution,
                            outputs,
                        };
                        publish(remote, work, &recipe, &result, files).await?;
                        Some(result)
                    } else if let Some(record) = remote.lookup(&recipe).await? {
                        Some(read_json::<Manifest>(remote, record, work).await?)
                    } else {
                        None
                    };
                    Ok::<_, anyhow::Error>((id, record))
                }
            })
            .buffer_unordered(p.jobs.min(8))
            .try_collect()
            .await?;
        for (id, record) in items {
            observe_unit(&mut plan, &mut available, &id, record, bp.pairs.get(&id))?;
        }
    }
    for launch in &bp.launches {
        let name = &launch.args[0];
        let artifact = available
            .get(&Need::new(name, "artifact"))
            .context("missing final program")?;
        let dest = work.join(&name[1..]);
        fs::create_dir_all(dest.parent().context("output parent")?)?;
        copy_operand(&objects, artifact, &dest)?;
        policy::stamp(&dest, 0o755, p.epoch)?;
        built.files.insert(name[1..].to_string());
    }
    // A failed isolated replay must not advertise a new blueprint.
    if learned {
        publish(remote, work, &shape, &bp, BTreeMap::new()).await?;
    }
    built.compiles += executed;
    built.cargo_units = bp.units.len();
    built.launch = bp.launches;
    built.inventory = bp.inventory;
    built.unit_reads = reads;
    built.unit_bytes = read_bytes;
    eprintln!(
        "KIRI_UNITS {}",
        serde_json::json!({"unit_lookups":lookups,"unit_compiles":executed,
        "capture_compiles":built.compiles-executed,"unit_blob_reads":reads,"unit_bytes":read_bytes})
    );
    Ok(built)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejected_registry_edge_is_redacted_and_never_rewritten() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let work = tmp.path();
        let trace = work.join("tmp/trace");
        let deps = work.join("target/debug/deps");
        fs::create_dir_all(&deps)?;
        fs::create_dir_all(trace.join("producer"))?;
        fs::create_dir_all(trace.join("consumer"))?;
        fs::create_dir_all(trace.join("app"))?;
        // Cargo can start the consumer before the producer finishes writing its archive.
        fs::write(trace.join("units"), "app\nconsumer\nproducer\n")?;
        fs::write(
            trace.join("producer/env"),
            "CARGO_MANIFEST_DIR=/opt/vendor/private-1\0",
        )?;
        fs::write(
            trace.join("consumer/env"),
            "CARGO_MANIFEST_DIR=/src/consumer\0",
        )?;
        fs::write(trace.join("app/env"), "CARGO_MANIFEST_DIR=/src/app\0")?;
        let manifest = "/opt/vendor/private-1/Cargo.toml";
        let archive = "/target/debug/deps/libprivate-abcd.rlib";
        let meta = "/target/debug/deps/libprivate-abcd.rmeta";
        let consumer = "/target/debug/deps/libconsumer-bbbb.rlib";
        let app = "/target/debug/deps/app-cccc";
        let emit = "--emit=dep-info,metadata,link";
        let producer = [
            "/src",
            "/opt/rust/bin/rustc",
            "--crate-name",
            "private",
            "--crate-type",
            "lib",
            "--out-dir",
            "/target/debug/deps",
            "-C",
            "extra-filename=-abcd",
            emit,
        ];
        fs::write(trace.join("producer/argv"), producer.join("\0"))?;
        let test_args = [
            "/src",
            "/opt/rust/bin/rustc",
            "--crate-name",
            "app",
            "--test",
            "--emit=link",
            "--out-dir",
            "/target/debug/deps",
            "-C",
            "extra-filename=-cccc",
            "-L",
            "dependency=/target/debug/deps",
            "--extern",
            "consumer=/target/debug/deps/libconsumer-bbbb.rlib",
        ];
        fs::write(trace.join("app/argv"), test_args.join("\0"))?;
        fs::write(work.join(&consumer[1..]), "consumer")?;
        fs::write(work.join(&app[1..]), "app")?;
        let learn = |path: &str, demand: &str, reported: &str| -> Result<Blueprint> {
            let edge = format!("alias={path}");
            let args = [
                "/src",
                "/opt/rust/bin/rustc",
                "--crate-name",
                "consumer",
                "--crate-type",
                "lib",
                "--out-dir",
                "/target/debug/deps",
                "-C",
                "extra-filename=-bbbb",
                demand,
                "--extern",
                &edge,
            ];
            fs::write(trace.join("consumer/argv"), args.join("\0"))?;
            let built = Built {
                vendor_manifests: BTreeSet::from([manifest.into()]),
                vendor_archives: BTreeSet::from([(manifest.into(), reported.into())]),
                compiles: 3,
                launch: vec![Launch {
                    cwd: "/src".into(),
                    args: vec![app.into()],
                    env: BTreeMap::new(),
                }],
                ..Built::default()
            };
            capture(work, &Blob::bytes(b"shape"), built)
        };
        let reason = |path: &str| learn(path, emit, archive).err().unwrap().to_string();
        assert_eq!(
            reason("/elsewhere/private.rlib"),
            "extern: outside output directory"
        );
        assert_eq!(
            reason("/target/debug/deps/private.so"),
            "extern: shared library"
        );
        assert_eq!(reason(meta), "extern: metadata, missing captured pair");
        fs::write(work.join(&archive[1..]), "archive")?;
        assert_eq!(reason(meta), "extern: metadata, missing captured pair");
        fs::write(work.join(&meta[1..]), "metadata")?;
        // A proven producer is NOT enough if this consumer's demand is unsupported.
        assert_eq!(
            learn(meta, "--emit=metadata", archive)
                .err()
                .unwrap()
                .to_string(),
            "extern: metadata, vendor pair, emits metadata+link"
        );
        let bp = learn(meta, emit, archive)?;
        assert_eq!(
            bp.units[consumer].args.last().unwrap(),
            &format!("alias={meta}")
        );
        assert_eq!(
            bp.pairs[archive].outputs(),
            BTreeMap::from([
                ("metadata".into(), Blob::bytes(b"metadata")),
                ("artifact".into(), Blob::bytes(b"archive"))
            ])
        );
        let source = ["Cargo.lock", "consumer/Cargo.toml", "app/Cargo.toml"]
            .into_iter()
            .map(|name| (name.into(), (0o100644, Blob::bytes(b"fixture"))))
            .collect();
        let mut plan = graph(&bp, &source)?;
        assert_eq!(plan.operands(consumer), [Need::new(archive, "metadata")]);
        assert_eq!(operand_path(&plan.operands(consumer)[0])?, meta);
        assert_eq!(
            plan.operands(app),
            [
                Need::new(consumer, "artifact"),
                Need::new(archive, "artifact")
            ]
        );
        let proof = &bp.pairs[archive];
        let good = Manifest {
            recipe: plan.recipe(archive).clone(),
            execution: plan.execution(archive)?.unwrap(),
            outputs: proof.outputs(),
        };
        plan.observe(app, None)?;
        let mut available = BTreeMap::new();
        let mut admit =
            |item| observe_unit(&mut plan, &mut available, archive, Some(item), Some(proof));
        let mut bad = good.clone();
        bad.outputs.remove("artifact");
        assert!(admit(bad.clone()).is_err());
        bad.outputs
            .insert("artifact".into(), good.outputs["metadata"].clone());
        bad.outputs
            .insert("metadata".into(), good.outputs["artifact"].clone());
        assert!(admit(bad).is_err());
        let mut wrong_execution = good.clone();
        wrong_execution.execution = Blob::bytes(b"other execution");
        assert!(admit(wrong_execution).is_err());
        admit(good)?;
        let mut missing = bp;
        missing
            .units
            .get_mut(app)
            .unwrap()
            .args
            .retain(|a| a != "-L" && a != "dependency=/target/debug/deps");
        assert_eq!(
            graph(&missing, &source).err().unwrap().to_string(),
            "missing transitive library search directory"
        );
        missing.pairs.clear();
        assert_eq!(
            graph(&missing, &source).err().unwrap().to_string(),
            "inconsistent registry pairs"
        );
        assert_eq!(
            reason("/target/debug/deps/libprivate-adcb.rmeta"),
            "extern: metadata, unknown producer"
        );
        assert_eq!(
            learn(meta, emit, "other").err().unwrap().to_string(),
            "extern: metadata, unreported vendor archive"
        );
        fs::write(trace.join("producer/argv"), producer[..10].join("\0"))?;
        assert_eq!(
            reason(meta),
            "extern: metadata, pair without verified vendor emission"
        );
        fs::write(
            trace.join("producer/argv"),
            format!("{}\0--emit=metadata", producer.join("\0")),
        )?;
        assert_eq!(
            reason(meta),
            "extern: metadata, pair without verified vendor emission"
        );
        fs::write(trace.join("producer/argv"), producer.join("\0"))?;
        fs::remove_file(work.join(&meta[1..]))?;
        std::os::unix::fs::symlink(work.join(&archive[1..]), work.join(&meta[1..]))?;
        assert_eq!(reason(meta), "extern: metadata, missing captured pair");
        Ok(())
    }

    #[test]
    fn package_view_is_ordered_and_excludes_prefix_neighbors() -> Result<()> {
        let mut unit = Unit {
            cwd: "/src".into(),
            args: vec![],
            env: BTreeMap::new(),
            package: "/src/app".into(),
            deps: BTreeSet::new(),
        };
        let mut source = Inventory::new();
        for path in [
            "app/src/lib.rs",
            "app2/x",
            "app/Cargo.toml",
            "app-old/x",
            "app",
        ] {
            source.insert(path.into(), (0o100644, Blob::bytes(b"")));
        }
        let names: Vec<_> = unit
            .source_files(&source)?
            .map(|(p, _)| p.as_str())
            .collect();
        assert_eq!(names, ["app/Cargo.toml", "app/src/lib.rs"]);
        source.remove("app/Cargo.toml");
        assert!(unit.source_files(&source).is_err());

        unit.package = "/opt/vendor/app".into();
        assert!(unit.source_files(&source).is_err());
        source.insert("Cargo.lock".into(), (0o100644, Blob::bytes(b"")));
        assert_eq!(unit.source_files(&source)?.count(), 0);
        Ok(())
    }

    #[test]
    fn restrict_vendor_to_flat_sdk_packages() {
        let args = [
            "/opt/rust/bin/rustc",
            "--crate-name",
            "demo",
            "--out-dir",
            "/target/debug/deps",
            "-C",
            "extra-filename=-abcd",
            "--crate-type",
            "lib",
        ]
        .map(str::to_string)
        .to_vec();
        for (dir, valid) in [
            ("/opt/vendor/demo-1", true),
            ("/opt/vendor/demo", true),
            ("/opt/vendor/../other", false),
            ("/opt/vendor/a/b", false),
            ("/tmp/vendor/a", false),
        ] {
            let env = BTreeMap::from([("CARGO_MANIFEST_DIR".to_string(), dir.to_string())]);
            assert_eq!(parse(dir.into(), args.clone(), env).is_ok(), valid);
        }
    }

    #[test]
    fn refuse_custom_script_and_proc_macro_commands() {
        let args = [
            "/opt/rust/bin/rustc",
            "--crate-name",
            "derive_me",
            "--out-dir",
            "/target/debug/deps",
            "-C",
            "extra-filename=-abcd",
            "--crate-type",
            "proc-macro",
        ]
        .map(str::to_string)
        .to_vec();
        let env = BTreeMap::from([("CARGO_MANIFEST_DIR".to_string(), "/src/macro".to_string())]);
        assert!(parse("/src".into(), args.clone(), env.clone()).is_err());
        let mut direct = args;
        *direct.last_mut().unwrap() = "lib".into();
        assert!(parse("/src".into(), direct.clone(), env.clone()).is_ok());
        let mut custom = env;
        custom.insert("OUT_DIR".into(), "/target/build/out".into());
        assert!(parse("/src".into(), direct, custom).is_err());
    }
}
