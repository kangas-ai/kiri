//! Cargo owns resolution, flags, host tools, scripts, profiles and compile scheduling.
//! Record its actual test runner invocations; never cache the results of running tests.
use crate::policy::{self, sandbox, Policy};
use anyhow::{bail, ensure, Context, Result};
use cargo_kiri::{safe, Blob};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    path::{Path, PathBuf},
    process::Stdio,
};
use tokio::io::{AsyncBufReadExt, BufReader};

#[derive(Serialize)]
pub struct Request {
    pub op: String,
    pub cwd: String,
    pub flags: Vec<String>,
    #[serde(skip)] // also present in flags when explicit
    pub target: String,
    pub units: bool,
    pub no_run: bool,
    #[serde(skip)]
    pub no_fail_fast: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub nextest: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git: Option<crate::vendor::Git>,
    #[serde(skip)]
    pub filter: Vec<String>,
    #[serde(skip)]
    pub output: Option<PathBuf>,
    #[serde(skip)]
    pub warm: Option<crate::warm::Output>,
    #[serde(skip)]
    pub control: bool,
}

impl Request {
    pub fn parse(args: Vec<String>) -> Result<Self> {
        let mut it = args.into_iter().peekable();
        if it.peek().is_some_and(|s| s == "kiri") {
            it.next();
        }
        let op = it.next().context("cargo kiri build|check|test")?;
        ensure!(
            matches!(op.as_str(), "build" | "check" | "test"),
            "unsupported operation"
        );
        let mut out = Request {
            op,
            git: None,
            cwd: "/src".into(),
            flags: vec![],
            target: policy::NATIVE.into(),
            filter: vec![],
            output: None,
            warm: None,
            units: false,
            no_run: false,
            no_fail_fast: false,
            nextest: false,
            control: false,
        };
        while let Some(arg) = it.next() {
            match arg.as_str() {
                "--kiri-out" | "--kiri-retain-out" | "--kiri-reuse-out" => {
                    ensure!(
                        out.output.is_none() && out.warm.is_none(),
                        "choose one output mode"
                    );
                    let path = it.next().context("missing output directory")?.into();
                    match arg.as_str() {
                        "--kiri-out" => out.output = Some(path),
                        "--kiri-retain-out" => out.warm = Some(crate::warm::Output::Create(path)),
                        _ => {
                            let receipt = it.next().context("missing retain receipt")?;
                            Blob {
                                hash: receipt.clone(),
                                size: 0,
                            }
                            .validate()?;
                            out.warm = Some(crate::warm::Output::Reuse(path, receipt));
                        }
                    }
                }
                "--kiri-nextest" if !out.nextest => out.nextest = true,
                "--kiri-control" => out.control = true,
                "--kiri-units" => out.units = true,
                "--kiri-subdir" => {
                    let subdir = it.next().context("missing subdir")?;
                    safe(&subdir)?;
                    out.cwd = format!("/src/{subdir}");
                }
                "--no-fail-fast" if out.op == "test" && !out.no_fail_fast => {
                    out.no_fail_fast = true
                }
                "--no-run" if out.op == "test" && !out.no_run => out.no_run = true,
                "--" if out.op == "test" && !out.no_run => {
                    out.filter = it.collect();
                    break;
                }
                "--locked" | "--offline" | "--frozen" => (),
                "--workspace"
                | "--all-features"
                | "--no-default-features"
                | "--release"
                | "--lib"
                | "--bins"
                | "--tests"
                | "--examples" => out.flags.push(arg),
                "--all-targets" if out.op != "test" => out.flags.push(arg),
                "--features" | "-F" | "--profile" | "-p" | "--package" | "--exclude" | "--bin"
                | "--test" | "--example" | "--target" => {
                    let value = it.next().context("missing option argument")?;
                    ensure!(
                        !value.starts_with('-') && !value.is_empty(),
                        "invalid argument"
                    );
                    if arg == "--target" {
                        ensure!(value == policy::NATIVE, "cross-target not qualified");
                        out.target.clone_from(&value);
                    }
                    out.flags.extend([arg, value]);
                }
                _ => bail!("unsupported Cargo option; use uncached Cargo"),
            }
        }
        if out.nextest {
            crate::nextest::check_request(&out)?;
        }
        if out.no_run {
            ensure!(
                out.output.as_ref().is_some_and(|p| p.is_absolute()) && !out.units && !out.control,
                "test --no-run requires a fresh absolute --kiri-out and workspace compilation"
            );
        }
        if out.op == "test" && !out.no_run {
            ensure!(
                out.flags.iter().any(|a| matches!(
                    a.as_str(),
                    "--lib" | "--tests" | "--test" | "--bins" | "--bin"
                )),
                "select --tests or an explicit test target; doctests are unsupported"
            );
        }
        if out.warm.is_some() {
            ensure!(
                !out.control && !out.units && matches!(out.op.as_str(), "build" | "test"),
                "retention supports only workspace builds or tests"
            );
        }
        if out.op == "build" {
            ensure!(
                out.output.is_some() || out.warm.is_some(),
                "build needs an output directory"
            );
        }
        if out.units {
            ensure!(
                out.cwd == "/src"
                    && out.op == "test"
                    && out.flags.iter().any(|a| a == "--lib")
                    && out.flags.iter().all(|a| !a.starts_with('-')
                        || matches!(
                            a.as_str(),
                            "-p" | "--package" | "--lib" | "--workspace" | "--release"
                        )),
                "unit mode supports native pure library tests only"
            );
        }
        Ok(out)
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Launch {
    pub cwd: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
}

// bwrap uses exit 1 for setup failures. Only translate a verdict *inside*
// the admitted sandbox. Leave shell exec failures and signal-like statuses fatal.
const RUN_HARNESS: &str = r#""$@" && exit 0
status=$?
[ "$status" -lt 126 ] && exit 101
exit "$status"
"#;

impl Launch {
    pub fn validate(&self) -> Result<()> {
        let exe = self.args.first().context("missing executable")?;
        safe(exe.strip_prefix("/target/").context("bad target")?)?;
        ensure!(
            self.cwd == "/src" || self.cwd.starts_with("/src/"),
            "bad test working directory"
        );
        safe(&self.cwd[1..])?;
        ensure!(
            self.env.keys().all(|k| allowed(k)),
            "unexpected test environment"
        );
        Ok(())
    }
    pub async fn run(&self, policy: &Policy, work: &Path, request: &Request) -> Result<bool> {
        self.validate()?;
        let mut command = policy::test_sandbox(policy, work, &self.cwd, &self.env)?;
        if request.no_fail_fast {
            command.args(["/bin/sh", "-c", RUN_HARNESS, "kiri-harness"]);
        }
        let status = command
            .args(&self.args)
            .args(&request.filter)
            .status()
            .await?;
        if request.no_fail_fast {
            ensure!(
                matches!(status.code(), Some(0 | 101)),
                "harness launch interrupted or refused: {status}"
            );
        }
        Ok(status.success())
    }
}

pub fn allowed(key: &str) -> bool {
    // Never replay Cargo's jobserver or capture runner in an isolated unit or harness.
    if key == "CARGO_MAKEFLAGS" || key.ends_with("_RUNNER") {
        return false;
    }
    key.starts_with("CARGO_")
        || matches!(
            key,
            "LD_LIBRARY_PATH" | "OUT_DIR" | "RUST_BACKTRACE" | "RUSTC" | "RUSTDOC"
        )
}

// dash drops Cargo's CARGO_BIN_EXE_<hyphenated-name> before rustc sees it.
// Bash -p preserves the exec environment without sourcing BASH_ENV or importing functions.
const WATCH: &str = r#"#!/bin/bash -p
set -eu
first=0
if [ "${1:-}" = __kiri_locked_first ]; then first=1; shift; fi
kind=probe
for arg in "$@"; do
 case "$arg" in --emit|--emit=*) kind=compile;; esac
done
# Only the first compile can see a demonstrably empty dependency directory.
# Block competitors until its outputs are complete, not for the rest of Cargo.
if [ "$kind" = compile ] && [ -d /pilot/leaves ] && [ -x /usr/bin/flock ] && [ ! -f /tmp/trace/first-done ]; then
 if [ "$first" = 0 ]; then exec /usr/bin/flock --close /tmp/trace/first-lock /pilot/watch __kiri_locked_first "$@"; fi
 trap ': > /tmp/trace/first-done' EXIT
else
 first=0
fi
# Only the coordinator can create these markers in the read-only pilot mount.
leaf=/pilot/leaves${CARGO_MANIFEST_DIR:-/none}
if [ "$first" = 1 ] && [ -S "$leaf/socket" ] && [ -x /usr/bin/python3 ] && [ -x /usr/bin/sort ] && [ -x /usr/bin/sha256sum ] && [ -z "${OUT_DIR+x}" ]; then
 case " $* " in *' --crate-type lib '*)
  entry=$(/usr/bin/mktemp -d /tmp/trace/leaf.XXXXXXXX)
  printf '%s\0' "$PWD" "$@" > "$entry/argv"
  /usr/bin/env -0 > "$entry/env"
  LC_ALL=C /usr/bin/sort -z "$entry/env" > "$entry/sorted"
  sig=$(/usr/bin/sha256sum < "$entry/argv"); envsig=$(/usr/bin/sha256sum < "$entry/sorted")
  printf '%s\n%s\n' "$sig" "$envsig" > "$entry/signature"
  rc=0; replay=0
  if /usr/bin/python3 -I /pilot/leaf "$leaf/socket" "$entry"; then
   replay=1; printf 'restored\n' >> /tmp/trace/rustc
  else
   status=$?; case "$status" in 3) :;; 4) replay=2;; *) exit "$status";; esac
   printf 'compile\n' >> /tmp/trace/rustc
   "$@" > "$entry/stdout" 2> "$entry/stderr" || rc=$?
  fi
  /usr/bin/cat "$entry/stdout"; /usr/bin/cat "$entry/stderr" >&2
  if [ "$rc" = 0 ] && [ "$replay" = 0 ]; then printf '%s\n' "${entry##*/}" >> /tmp/trace/leaves; fi
  exit "$rc";;
 esac
fi
if [ "$first" = 1 ]; then : > /tmp/trace/first-done; fi
printf '%s\n' "$kind" >> /tmp/trace/rustc
if [ "$kind" = compile ] && [ "${KIRI_CAPTURE:-}" = 1 ]; then
 entry=$(/usr/bin/mktemp -d /tmp/trace/unit.XXXXXXXX)
 printf '%s\0' "$PWD" "$@" > "$entry/argv"
 /usr/bin/env -0 > "$entry/env"
 printf '%s\n' "${entry##*/}" >> /tmp/trace/units
fi
exec "$@"
"#;
const RUNNER: &str = r#"#!/bin/sh
set -eu
entry=$(/usr/bin/mktemp -d /tmp/trace/test.XXXXXXXX)
printf '%s\0' "$PWD" "$@" > "$entry/argv"
/usr/bin/env -0 > "$entry/env"
printf '%s\n' "${entry##*/}" >> /tmp/trace/order
"#;
const DATE: &str = r#"#!/bin/sh
set -eu
if [ "$#" = 2 ] && [ "$1" = -u ] && [ "$2" = '+%Y-%m-%dT%H:%M:%SZ' ]; then
 exec /usr/bin/date -u -d "@$SOURCE_DATE_EPOCH" '+%Y-%m-%dT%H:%M:%SZ'
fi
exec /usr/bin/date "$@"
"#;

// Bump when a change to invocation construction, sandbox semantics, captured
// outputs, or manifest interpretation makes old compiler results incompatible.
// Client packaging, logging, and verified export I/O are not compiler inputs.
const BUILD_CONTRACT: &str = "kiri/configured-build/1";
const BUILD_SCRIPTS: [(&str, &str); 4] = [
    ("watch", WATCH),
    ("record", RUNNER),
    ("date", DATE),
    ("leaf", crate::leaves::CLIENT),
];

pub fn scripts(work: &Path) -> Result<Blob> {
    for (name, code) in BUILD_SCRIPTS {
        policy::install(work, name, code)?;
    }
    build_contract(BUILD_CONTRACT, &BUILD_SCRIPTS)
}

fn build_contract(version: &str, scripts: &[(&str, &str)]) -> Result<Blob> {
    Blob::of(&(version, scripts))
}

// Read only regular files in dedicated scratch. A workspace-controlled link must
// not be able to redirect a publisher to anything on the host.
pub fn confined(root: &Path, name: &str) -> Result<PathBuf> {
    safe(name)?;
    let path = root.join(name);
    ensure!(
        path.canonicalize()? == path && path.is_file(),
        "redirected artifact"
    );
    Ok(path)
}
pub fn trace(work: &Path, name: &str) -> Result<String> {
    let path = confined(work, &format!("tmp/trace/{name}"))?;
    ensure!(path.metadata()?.len() <= 16 << 20, "trace bound");
    Ok(fs::read_to_string(path)?)
}
fn launches(work: &Path, tests: &BTreeSet<String>) -> Result<Vec<Launch>> {
    let mut launch = vec![];
    let mut seen = BTreeSet::new();
    for entry in trace(work, "order")?.lines() {
        safe(entry)?;
        let args = trace(work, &format!("{entry}/argv"))?;
        let mut argv = args.split_terminator('\0').map(ToOwned::to_owned);
        let cwd = argv.next().context("test cwd")?;
        let mut env = BTreeMap::new();
        let vars = trace(work, &format!("{entry}/env"))?;
        for pair in vars.split_terminator('\0') {
            let (k, v) = pair.split_once('=').context("test env")?;
            if allowed(k) {
                env.insert(k.to_owned(), v.to_owned());
            }
        }
        let item = Launch {
            cwd,
            args: argv.collect(),
            env,
        };
        item.validate()?;
        ensure!(tests.contains(&item.args[0]), "unknown harness");
        seen.insert(item.args[0].clone());
        launch.push(item);
    }
    ensure!(
        !seen.is_empty() && &seen == tests,
        "incomplete Cargo test inventory"
    );
    Ok(launch)
}

/// Workspace executables reported by Cargo, not a complete target tree or launch plan.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TestProgram {
    pub package_id: String,
    pub name: String,
    pub kind: Vec<String>,
    pub path: String,
    pub test: bool,
}

pub fn validate_programs(rows: &[TestProgram], executable: &BTreeSet<String>) -> Result<()> {
    let mut paths = BTreeSet::new();
    for row in rows {
        safe(
            row.path
                .strip_prefix("target/")
                .context("invalid program root")?,
        )?;
        ensure!(
            !row.package_id.is_empty()
                && !row.name.is_empty()
                && !row.kind.is_empty()
                && row.kind.iter().all(|k| !k.is_empty())
                && paths.insert(row.path.clone()),
            "invalid Cargo program"
        );
    }
    ensure!(
        &paths == executable && rows.iter().any(|r| r.test),
        "incomplete Cargo programs"
    );
    Ok(())
}

#[derive(Default)]
pub struct Built {
    pub files: BTreeSet<String>,
    pub launch: Vec<Launch>,
    pub diagnostics: Vec<String>,
    pub compiles: usize,
    pub leaf_hits: usize,
    pub leaf_graph_rejected: bool,
    pub control_failed: bool,
    pub cargo_boundary: bool,
    pub vendor_manifests: BTreeSet<String>,
    // Cargo's resolved manifest and reported archive, not a guessed crate name.
    pub vendor_archives: BTreeSet<(String, String)>,
    pub unit_reads: usize,
    pub unit_bytes: u64,
    pub probes: usize,
    pub cargo_units: usize,
    pub inventory: BTreeSet<Blob>,
    pub build_targets: Vec<Value>,
    pub nextest_workspace: Option<Value>,
    pub test_programs: Vec<TestProgram>,
    pub omitted_bytes: u64,
}

pub async fn compile(p: &Policy, work: &Path, request: &Request) -> Result<Built> {
    let mut env = BTreeMap::from([("RUSTC_WRAPPER".to_string(), "/pilot/watch".to_string())]);
    if request.units {
        env.insert("KIRI_CAPTURE".into(), "1".into());
    }
    if request.op == "test" && !request.control && !request.no_run {
        env.insert(
            "CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUNNER".into(),
            "/pilot/record".into(),
        );
    }
    let nextest_workspace = if request.nextest {
        Some(crate::nextest::capture(p, work, request).await?)
    } else {
        None
    };
    let mut command = sandbox(p, work, &request.cwd, true, &env)?;
    command
        .args(["/opt/rust/bin/cargo", &request.op])
        .args(&request.flags)
        .args([
            "--locked",
            "--offline",
            "--message-format=json",
            "--config",
            "source.crates-io.replace-with=\"pilot-vendor\"",
            "--config",
            "source.pilot-vendor.directory=\"/opt/vendor\"",
        ]);
    if request.control && request.no_fail_fast {
        command.arg("--no-fail-fast");
    }
    if request.no_run {
        command.arg("--no-run");
    }
    if let Some(git) = &request.git {
        ensure!(!request.units, "Git source in unit mode");
        for setting in &git.config {
            command.arg("--config").arg(setting);
        }
    }
    if request.control && !request.filter.is_empty() {
        command.arg("--").args(&request.filter);
    }
    let mut child = command.stdout(Stdio::piped()).spawn()?;
    let mut pipe = BufReader::new(child.stdout.take().context("Cargo stdout")?).lines();
    let mut built = Built {
        nextest_workspace,
        ..Built::default()
    };
    let mut tests = BTreeSet::new();
    let mut finished = false;
    let mut diagnostic_bytes = 0;
    while let Some(line) = pipe.next_line().await? {
        ensure!(line.len() < 16 << 20, "Cargo message too large");
        let msg = match serde_json::from_str::<Value>(&line) {
            Ok(v) => v,
            Err(_) if request.control && request.op == "test" => {
                println!("{line}");
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        match msg["reason"].as_str() {
            Some("compiler-message") => {
                if let Some(text) = msg["message"]["rendered"].as_str() {
                    diagnostic_bytes += text.len();
                    ensure!(diagnostic_bytes <= 16 << 20, "diagnostic budget");
                    eprint!("{text}");
                    built.diagnostics.push(text.to_string());
                }
            }
            Some("build-script-executed") => built.cargo_boundary = true,
            Some("compiler-artifact") => {
                // Only learn parent leaf records from a graph without executable
                // build-time code or custom output types (including dependencies).
                if !msg["target"]["kind"]
                    .as_array()
                    .is_some_and(|k| k.len() == 1 && matches!(k[0].as_str(), Some("lib" | "rlib")))
                    || !msg["target"]["crate_types"].as_array().is_some_and(|k| {
                        k.len() == 1 && matches!(k[0].as_str(), Some("lib" | "rlib"))
                    })
                {
                    built.leaf_graph_rejected = true;
                }
                // Inspect dependencies too, before filtering workspace artifacts.
                // Never learn individual actions from a dynamic Cargo graph.
                if request.units {
                    let manifest = msg["manifest_path"]
                        .as_str()
                        .context("missing Cargo manifest")?;
                    if manifest.starts_with("/opt/vendor/") {
                        built.vendor_manifests.insert(manifest.to_owned());
                        for file in msg["filenames"]
                            .as_array()
                            .context("missing Cargo filenames")?
                        {
                            let path = file.as_str().context("invalid Cargo filename")?;
                            if path.ends_with(".rlib") {
                                built
                                    .vendor_archives
                                    .insert((manifest.to_owned(), path.to_owned()));
                            }
                        }
                    } else if !manifest.starts_with("/src/") {
                        built.cargo_boundary = true;
                    }
                    let kinds = msg["target"]["kind"]
                        .as_array()
                        .context("missing Cargo kind")?;
                    if kinds.is_empty()
                        || kinds
                            .iter()
                            .any(|k| !matches!(k.as_str(), Some("lib" | "rlib")))
                    {
                        built.cargo_boundary = true;
                    }
                }
                built.cargo_units += 1;
                if !msg["manifest_path"]
                    .as_str()
                    .is_some_and(|m| m.starts_with("/src/"))
                    || msg["target"]["kind"][0] == "custom-build"
                {
                    continue;
                }
                built.inventory.insert(Blob::of(&(
                    &msg["manifest_path"],
                    &msg["target"],
                    &msg["features"],
                    &msg["profile"],
                    &msg["filenames"],
                    &msg["executable"],
                ))?);
                if let Some(exe) = msg["executable"].as_str() {
                    ensure!(exe.starts_with("/target/"), "unexpected executable path");
                    if let Some(workspace) = &built.nextest_workspace {
                        crate::nextest::check_artifact(workspace, &msg)?;
                    }
                    if request.no_run {
                        built.test_programs.push(TestProgram {
                            package_id: msg["package_id"]
                                .as_str()
                                .context("missing package id")?
                                .into(),
                            name: msg["target"]["name"]
                                .as_str()
                                .context("missing target name")?
                                .into(),
                            kind: serde_json::from_value(msg["target"]["kind"].clone())?,
                            test: msg["profile"]["test"]
                                .as_bool()
                                .context("missing test profile")?,
                            path: exe[1..].into(),
                        });
                    }
                    if msg["profile"]["test"] == true {
                        tests.insert(exe.to_owned());
                    }
                    if request.op == "test" {
                        built.files.insert(exe[1..].into());
                    }
                }
                if request.op == "build" {
                    // Preserve Cargo's full role, feature set and effective profile,
                    // not the opaque digest of our internal per-unit identity.
                    built.build_targets.push(serde_json::json!({
                        "manifest":msg["manifest_path"], "name":msg["target"]["name"],
                        "kind":msg["target"]["kind"], "crate_types":msg["target"]["crate_types"],
                        "features":msg["features"], "profile":msg["profile"],
                        "files":msg["filenames"], "exe":msg["executable"],
                    }));
                    for raw in msg["filenames"].as_array().context("Cargo filenames")? {
                        let path = raw.as_str().context("Cargo output")?;
                        ensure!(path.starts_with("/target/"), "unexpected build output");
                        built.files.insert(path[1..].into());
                    }
                }
            }
            Some("build-finished") => finished = msg["success"] == true,
            _ => (),
        }
    }
    let exit = child.wait().await?;
    if request.no_run && exit.code() == Some(101) {
        return Err(anyhow::anyhow!("Cargo failed; no publication").context(exit));
    }
    built.control_failed =
        request.control && request.op == "test" && exit.code() == Some(101) && finished;
    ensure!(
        (exit.success() || built.control_failed) && finished,
        "Cargo failed; no publication"
    );
    if request.op == "test" && !request.control && !request.no_run {
        built.launch = launches(work, &tests)?;
    }
    for event in trace(work, "rustc")?.lines() {
        match event {
            "compile" => built.compiles += 1,
            "probe" => built.probes += 1,
            "restored" => built.leaf_hits += 1,
            _ => bail!("invalid rustc trace"),
        }
    }
    ensure!(
        built.cargo_units > 0 && built.compiles + built.leaf_hits > 0,
        "no compiler evidence"
    );
    if request.op == "build" {
        ensure!(!built.files.is_empty(), "no workspace artifact");
    }
    let mut dirs = vec!["target".to_string()];
    for sub in &p.generated_dirs {
        let name = format!("src/{sub}");
        if work.join(&name).is_dir() {
            dirs.push(name);
        }
    }
    while let Some(dir) = dirs.pop() {
        ensure!(
            work.join(&dir).canonicalize()? == work.join(&dir),
            "redirected directory"
        );
        for e in fs::read_dir(work.join(&dir))? {
            let e = e?;
            let name = format!("{dir}/{}", e.file_name().to_str().context("output name")?);
            let kind = e.file_type()?;
            if kind.is_dir() {
                dirs.push(name);
                continue;
            }
            if !kind.is_file() {
                ensure!(dir.starts_with("target/"), "unsupported generated link");
                continue;
            }
            if name.starts_with("src/") && request.op != "check" && !request.no_run {
                built.files.insert(name);
            } else if !built.files.contains(&name) {
                built.omitted_bytes += e.metadata()?.len();
            }
        }
    }
    Ok(built)
}

pub fn hash_outputs(work: &Path, names: &BTreeSet<String>) -> Result<BTreeMap<String, Blob>> {
    names
        .iter()
        .map(|name| {
            Ok((
                name.clone(),
                Blob::read(File::open(confined(work, name)?)?)?,
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_contract_binds_version_and_each_installed_script() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        fs::create_dir(tmp.path().join("pilot"))?;
        let actual = scripts(tmp.path())?;
        assert_eq!(actual, build_contract(BUILD_CONTRACT, &BUILD_SCRIPTS)?);
        assert_ne!(actual.hash, build_contract(&format!("{BUILD_CONTRACT}.next"), &BUILD_SCRIPTS)?.hash);
        for (i, (name, code)) in BUILD_SCRIPTS.into_iter().enumerate() {
            assert_eq!(fs::read(tmp.path().join("pilot").join(name))?, code.as_bytes());
            let mut changed = BUILD_SCRIPTS;
            let renamed = format!("{name}-renamed");
            changed[i] = (&renamed, code);
            assert_ne!(actual.hash, build_contract(BUILD_CONTRACT, &changed)?.hash, "name of {name}");
            let edited = format!("{code}\n");
            changed[i] = (name, &edited);
            assert_ne!(actual.hash, build_contract(BUILD_CONTRACT, &changed)?.hash, "contents of {name}");
        }
        Ok(())
    }

    #[test]
    fn listing_and_running_share_the_compilation_but_not_runtime_arguments() -> Result<()> {
        let tests = parse("test --workspace --tests")?;
        let list = parse("test --workspace --tests -- --list --format terse")?;
        assert_eq!(Blob::of(&tests)?, Blob::of(&list)?);
        assert_ne!(tests.filter, list.filter);
        assert!(!allowed("CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUNNER"));
        assert!(!allowed("CARGO_MAKEFLAGS"));
        assert!(allowed("CARGO_BIN_EXE_example"));
        Ok(())
    }
    #[test]
    fn no_fail_fast_is_not_a_compile_flag_or_harness_argument() -> Result<()> {
        let req = parse("test --no-fail-fast --tests -- --exact foo")?;
        let base = parse("test --tests -- --exact foo")?;
        assert!(req.no_fail_fast && !base.no_fail_fast);
        assert_eq!(req.filter, base.filter);
        assert_eq!(Blob::of(&req)?, Blob::of(&base)?);
        assert!(!parse("test --tests -- --no-fail-fast")?.no_fail_fast);
        assert!(parse("check --no-fail-fast").is_err());
        Ok(())
    }

    #[test]
    fn no_run_requires_a_fresh_export_and_a_separate_recipe() -> Result<()> {
        let build = parse("test --tests --no-run --kiri-out /one")?;
        assert_eq!(
            Blob::of(&build)?,
            Blob::of(&parse("test --no-run --tests --kiri-out /two")?)?
        );
        parse("test --workspace --no-run --kiri-out /one")?;
        assert_ne!(
            Blob::of(&build)?,
            Blob::of(&parse("test --tests -- --list")?)?
        );
        for args in [
            "test --tests --no-run",
            "test --tests --no-run --kiri-retain-out /one",
            "test --lib --kiri-units --no-run --kiri-out /one",
            "test --no-run --kiri-out relative",
            "test --tests --no-run --kiri-out /one -- --list",
            "build --no-run --kiri-out /one",
            "test --tests --no-run --kiri-out /one --message-format=json",
            "test --tests --no-run --kiri-control --kiri-out /one",
        ] {
            assert!(parse(args).is_err(), "{args}");
        }
        Ok(())
    }
    fn parse(line: &str) -> Result<Request> {
        Request::parse(line.split_whitespace().map(str::to_string).collect())
    }
    #[test]
    fn reject_unknown_execution_and_doctest_policy() {
        for cmd in [
            "test",
            "test --doc",
            "check --config x",
            "check --manifest-path /tmp/X",
            "check --target wasm32-unknown-unknown",
            "check --kiri-subdir ../src",
            "build",
        ] {
            assert!(parse(cmd).is_err(), "{cmd}");
        }
        assert!(parse("kiri test --workspace --tests -- --exact foo").is_ok());
        assert!(parse("build --all-targets --kiri-out /var/tmp/out").is_ok());
    }
}
