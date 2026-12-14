//! Host-trust disk reuse. A key selects a Cargo target, never a build or test verdict.
use anyhow::{ensure, Context, Result};
use cargo_kiri::Blob;
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    env, fs,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
};
use tokio::process::Command;

fn private(dir: &Path) -> Result<()> {
    let meta = dir.symlink_metadata()?;
    ensure!(
        dir.is_absolute()
            && dir.canonicalize()? == dir
            && meta.is_dir()
            && meta.uid() == unsafe { libc::geteuid() }
            && meta.mode() & 0o777 == 0o700,
        "use a private owned canonical 0700 cache directory"
    );
    Ok(())
}

fn absent(path: &Path) -> bool {
    matches!(path.symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}

// Wrappers and build-dir overrides can route host artifacts into other stores. Cargo
// discovers configuration above the invocation directory as well as in CARGO_HOME.
fn configuration(root: &Path) -> Result<()> {
    let home = env::var_os("HOME").context("local mode requires HOME")?;
    let cargo = env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(home).join(".cargo"));
    for dir in root.ancestors().map(|p| p.join(".cargo")).chain([cargo]) {
        ensure!(
            absent(&dir.join("config")) && absent(&dir.join("config.toml")),
            "Cargo configuration unsupported in local mode"
        );
    }
    for key in [
        "RUSTC_WRAPPER",
        "RUSTC_WORKSPACE_WRAPPER",
        "RUSTFLAGS",
        "CARGO_ENCODED_RUSTFLAGS",
        "RUSTC",
        "RUSTDOC",
        "RUSTDOCFLAGS",
        "CARGO_BUILD_RUSTC_WRAPPER",
        "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
    ] {
        ensure!(
            env::var_os(key).is_none_or(|v| v.is_empty()),
            "unsupported host compiler override"
        );
    }
    Ok(())
}

fn host_tool(name: &str) -> Command {
    let mut cmd = Command::new(name);
    cmd.kill_on_drop(true).env_clear();
    for key in [
        "PATH",
        "HOME",
        "CARGO_HOME",
        "RUSTUP_HOME",
        "RUSTUP_TOOLCHAIN",
    ] {
        if let Some(value) = env::var_os(key) {
            cmd.env(key, value);
        }
    }
    cmd
}

#[derive(Deserialize)]
struct Workspace {
    workspace_root: PathBuf,
    packages: Vec<Package>,
}
#[derive(Deserialize)]
struct Package {
    dependencies: Vec<serde::de::IgnoredAny>,
    targets: Vec<Target>,
}
#[derive(Deserialize)]
struct Target {
    kind: Vec<String>,
    src_path: PathBuf,
}

// Only fixed eligibility labels may reach the selection line. Other errors (I/O,
// deserialization, etc.) may carry private input and use a generic reason instead.
#[derive(Debug)]
struct Fallback(&'static str);

impl std::fmt::Display for Fallback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for Fallback {}

// Hash only the manifest, lock and ordinary Rust inputs, never a checkout archive,
// ignored credentials, raw environment or Cargo home. No Git/index dependency.
fn sources(root: &Path, dir: &Path, files: &mut BTreeMap<PathBuf, Blob>) -> Result<()> {
    for item in fs::read_dir(dir)? {
        let path = item?.path();
        let relative = path.strip_prefix(root)?;
        let meta = path.symlink_metadata()?;
        ensure!(
            relative.components().count() <= 32
                && files.len() < 4096
                && !path
                    .file_name()
                    .unwrap()
                    .as_encoded_bytes()
                    .starts_with(b"."),
            Fallback("nonstandard-source")
        );
        if meta.is_dir() {
            sources(root, &path, files)?;
        } else {
            ensure!(
                meta.is_file()
                    && meta.nlink() == 1
                    && path.extension().is_some_and(|s| s == "rs")
                    && meta.len() <= 4 << 20,
                Fallback("nonstandard-source")
            );
            let text = fs::read_to_string(path.as_path())?;
            // External compile-time inputs are Cargo's job, not inferred from dep-info.
            ensure!(
                !["include", "env!", "path", "macro_rules", "link_section"]
                    .iter()
                    .any(|token| text.contains(*token)),
                Fallback("external-input-marker")
            );
            files.insert(relative.to_owned(), Blob::bytes(text.as_bytes()));
        }
    }
    Ok(())
}

async fn identity(root: &Path) -> Result<String> {
    let manifest = root.join("Cargo.toml");
    ensure!(
        manifest.symlink_metadata()?.is_file(),
        Fallback("package-root")
    );
    let metadata = host_tool("cargo")
        .args(["metadata", "--offline", "--format-version=1", "--no-deps"])
        .output()
        .await?;
    ensure!(metadata.status.success(), Fallback("metadata-unavailable"));
    let workspace: Workspace = serde_json::from_slice(&metadata.stdout)?;
    ensure!(
        workspace.workspace_root == root && workspace.packages.len() == 1,
        Fallback("workspace-layout")
    );
    let package = &workspace.packages[0];
    ensure!(package.dependencies.is_empty(), Fallback("dependencies"));
    ensure!(
        !package
            .targets
            .iter()
            .any(|target| target.kind.iter().any(|kind| kind == "custom-build")),
        Fallback("build-script")
    );
    let src = root.join("src");
    ensure!(
        src.symlink_metadata()?.is_dir()
            && package.targets.iter().all(|t| t.src_path.starts_with(&src)
                && t.kind.iter().all(|k| matches!(k.as_str(), "bin" | "lib"))),
        Fallback("unsupported-target")
    );
    let mut files = BTreeMap::new();
    sources(root, &src, &mut files)?;
    ensure!(
        package.targets.iter().all(|t| t
            .src_path
            .strip_prefix(root)
            .is_ok_and(|path| files.contains_key(path))),
        Fallback("unsupported-target")
    );
    for name in ["Cargo.toml", "Cargo.lock"] {
        let path = root.join(name);
        if name == "Cargo.lock" && absent(&path) {
            // As with Cargo itself, allow first use in a newly-created crate.
            ensure!(
                host_tool("cargo")
                    .args(["generate-lockfile", "--offline"])
                    .output()
                    .await?
                    .status
                    .success(),
                Fallback("lock-unavailable")
            );
        }
        let meta = path.symlink_metadata()?;
        ensure!(
            meta.is_file() && meta.nlink() == 1,
            Fallback("aliased-package-input")
        );
        files.insert(PathBuf::from(name), Blob::read(fs::File::open(path)?)?);
    }
    let version = |name: &'static str| async move {
        let report = host_tool(name).arg("-Vv").output().await?;
        ensure!(
            report.status.success() && !report.stdout.is_empty(),
            "{name} version unavailable"
        );
        Ok::<_, anyhow::Error>(report.stdout)
    };
    let (cargo, rustc) = tokio::try_join!(version("cargo"), version("rustc"))?;
    Ok(Blob::of(&("kiri/host-target/2", root, files, cargo, rustc))?.hash)
}

pub async fn run(args: &[String]) -> Result<bool> {
    crate::policy::allow_checkout()?;
    let [directory, op, flags @ ..] = args else {
        anyhow::bail!("local /absolute/private/cache build|check|test [flags]");
    };
    ensure!(
        matches!(op.as_str(), "build" | "check" | "test")
            && flags.iter().all(|f| matches!(
                f.as_str(),
                "--release"
                    | "--workspace"
                    | "--all-targets"
                    | "--lib"
                    | "--bins"
                    | "--tests"
                    | "--all-features"
                    | "--no-default-features"
                    | "--verbose"
                    | "--message-format=json"
            )),
        "unsupported local operation or option"
    );
    let root = env::current_dir()?.canonicalize()?;
    let cache = Path::new(directory);
    private(cache)?;
    ensure!(
        !cache.starts_with(&root) && !root.starts_with(cache),
        "cache must be outside checkout"
    );
    configuration(&root)?;
    let mut scratch = None;
    let target = match identity(&root).await {
        Ok(id) => {
            let target = cache.join(format!("host-v2-{id}"));
            let mode = match fs::DirBuilder::new().mode(0o700).create(&target) {
                Ok(()) => "cold",
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => "retained",
                Err(e) => return Err(e.into()),
            };
            private(&target)?;
            eprintln!("KIRI local {mode} target={target:?}");
            target
        }
        Err(error) => {
            let reason = error
                .downcast_ref::<Fallback>()
                .map_or("identity-unavailable", |r| r.0);
            let dir = tempfile::Builder::new()
                .prefix("uncached-")
                .tempdir_in(cache)?;
            let path = dir.path().to_owned();
            scratch = Some(dir);
            eprintln!("KIRI local uncached reason={reason} target={path:?}");
            path
        }
    };
    // Always invoke Cargo, even for an existing target. Cargo validates fingerprints,
    // owns target locking and runs tests. A directory is not evidence of a hit.
    let status = host_tool("cargo")
        .arg(op)
        .arg("--offline")
        .arg("--target-dir")
        .arg(&target)
        .args(flags)
        .status()
        .await?;
    // A successful build must leave a usable artifact. Never select this directory again.
    if status.success() && op == "build" {
        if let Some(dir) = scratch {
            let _ = dir.keep();
        }
    }
    Ok(status.success())
}
