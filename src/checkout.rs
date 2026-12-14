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
fn configuration(root: &Path, cargo_owned: bool) -> Result<Option<Blob>> {
    let home = env::var_os("HOME").context("local mode requires HOME")?;
    let cargo = env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(home).join(".cargo"));
    for dir in root
        .ancestors()
        .skip(1)
        .map(|p| p.join(".cargo"))
        .chain([cargo])
    {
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
    let dir = root.join(".cargo");
    let config = dir.join("config.toml");
    ensure!(
        absent(&dir.join("config")),
        "Cargo configuration unsupported in local mode"
    );
    if cargo_owned {
        for (key, value) in env::vars_os() {
            let k = key.as_encoded_bytes();
            ensure!(
                !k.starts_with(b"CARGO_")
                    || k == b"CARGO_HOME"
                    || (k == b"CARGO_NET_OFFLINE" && value == "true"),
                "unsupported Cargo environment override"
            );
        }
    }
    if absent(&config) {
        return Ok(None);
    }
    ensure!(
        cargo_owned && dir.symlink_metadata()?.is_dir(),
        "Cargo configuration unsupported in local mode"
    );
    let meta = config.symlink_metadata()?;
    ensure!(
        meta.is_file() && meta.nlink() == 1 && meta.len() <= 65536,
        "unsupported root Cargo config"
    );
    let text = fs::read_to_string(config)?;
    let table = text
        .parse::<toml::Table>()
        .map_err(|_| anyhow::anyhow!("unsupported root Cargo config"))?;
    let valid = table.len() == 1
        && table
            .get("target")
            .and_then(toml::Value::as_table)
            .is_some_and(|targets| {
                !targets.is_empty()
                    && targets.iter().all(|(selector, options)| {
                        matches!(
                            selector.as_str(),
                            r#"cfg(all(target_os = "windows", target_env = "msvc"))"#
                                | "x86_64-unknown-linux-musl"
                        ) && options.as_table().is_some_and(|t| {
                            t.len() == 1
                                && t.get("rustflags")
                                    .and_then(toml::Value::as_array)
                                    .is_some_and(|flags| flags.iter().all(toml::Value::is_str))
                        })
                    })
            });
    ensure!(valid, "unsupported root Cargo config");
    Ok(Some(Blob::bytes(text.as_bytes())))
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

// A separate namespace and explicit CLI contract: Cargo, not an inferred
// closure of script/FFI inputs, decides whether each unit is fresh.
async fn cargo_owned_id(root: &Path, config: Option<Blob>, flags: &[String]) -> Result<String> {
    const HOST: &str = "aarch64-unknown-linux-gnu";
    let tool = |name: &'static str| async move {
        let output = host_tool(name).arg("-Vv").output().await?;
        let report = std::str::from_utf8(&output.stdout)?;
        ensure!(
            output.status.success()
                && report
                    .lines()
                    .any(|l| l.strip_prefix("host: ") == Some(HOST))
                && report.lines().any(|l| l == "release: 1.100.1"),
            "cargo-owned requires pinned native ARM64 GNU tools"
        );
        Ok::<_, anyhow::Error>(output.stdout)
    };
    let (cargo, rustc) = tokio::try_join!(tool("cargo"), tool("rustc"))?;
    // Use a direct installation, not PATH wrappers/proxies. Version reports
    // identify releases, not necessarily the bytes of a patched frontend.
    let query = host_tool("rustc")
        .args(["--print", "sysroot"])
        .output()
        .await?;
    ensure!(query.status.success(), "sysroot unavailable");
    let bin = Path::new(std::str::from_utf8(&query.stdout)?.trim())
        .join("bin")
        .canonicalize()?;
    let path = env::var_os("PATH").context("missing tool PATH")?;
    ensure!(
        env::split_paths(&path)
            .next()
            .is_some_and(|p| p.is_absolute() && p.canonicalize().ok().as_ref() == Some(&bin)),
        "put the direct pinned toolchain bin first on PATH"
    );
    let mut tools = BTreeMap::new();
    for name in ["cargo", "rustc", "rustdoc"] {
        let exe = bin.join(name);
        ensure!(
            exe.symlink_metadata()?.is_file() && exe.metadata()?.mode() & 0o111 != 0,
            "expected direct toolchain executables"
        );
        tools.insert(name, Blob::read(fs::File::open(exe)?)?);
    }
    let lock = root.join("Cargo.lock");
    ensure!(
        lock.symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.nlink() == 1),
        "cargo-owned requires regular Cargo.lock"
    );
    let out = host_tool("cargo")
        .args([
            "metadata",
            "--locked",
            "--offline",
            "--format-version=1",
            "--filter-platform",
            HOST,
        ])
        .args(
            flags
                .iter()
                .filter(|s| matches!(s.as_str(), "--all-features" | "--no-default-features")),
        )
        .output()
        .await?;
    ensure!(
        out.status.success(),
        "locked offline workspace metadata unavailable"
    );
    #[derive(Deserialize)]
    struct Graph {
        workspace_root: PathBuf,
        packages: Vec<Member>,
    }
    #[derive(Deserialize)]
    struct Member {
        manifest_path: PathBuf,
        source: Option<String>,
    }
    let graph: Graph = serde_json::from_slice(&out.stdout)?;
    ensure!(
        graph.workspace_root == root,
        "invoke from the workspace root"
    );
    let mut manifests = BTreeMap::new();
    let manifest = root.join("Cargo.toml");
    ensure!(
        manifest.symlink_metadata()?.is_file(),
        "expected regular workspace manifest"
    );
    manifests.insert(manifest.clone(), Blob::read(fs::File::open(manifest)?)?);
    for member in graph.packages {
        match member.source.as_deref() {
            None => {
                let p = member.manifest_path;
                ensure!(
                    p.starts_with(root) && p.canonicalize()? == p,
                    "external or aliased workspace input"
                );
                let digest = Blob::read(fs::File::open(&p)?)?;
                manifests.insert(p, digest);
            }
            Some("registry+https://github.com/rust-lang/crates.io-index") => (),
            _ => anyhow::bail!("unsupported dependency source"),
        }
    }
    let meta = root.metadata()?;
    Ok(Blob::of(&(
        "kiri/cargo-owned/1",
        root,
        meta.dev(),
        meta.ino(),
        Blob::read(fs::File::open(lock)?)?,
        config,
        manifests,
        bin,
        tools,
        cargo,
        rustc,
    ))?
    .hash)
}

pub async fn run(args: &[String]) -> Result<bool> {
    crate::policy::allow_checkout()?;
    let cargo_owned = args.first().is_some_and(|s| s == "--cargo-owned");
    let [directory, op, flags @ ..] = &args[usize::from(cargo_owned)..] else {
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
    let config = configuration(&root, cargo_owned)?;
    let mut scratch = None;
    let (namespace, label, selection) = if cargo_owned {
        (
            "cargo-owned-v1",
            "cargo-owned ",
            Ok(cargo_owned_id(&root, config, flags).await?),
        )
    } else {
        ("host-v2", "", identity(&root).await)
    };
    let target = match selection {
        Ok(id) => {
            let target = cache.join(format!("{namespace}-{id}"));
            let mode = match fs::DirBuilder::new().mode(0o700).create(&target) {
                Ok(()) => "cold",
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => "retained",
                Err(e) => return Err(e.into()),
            };
            private(&target)?;
            eprintln!("KIRI local {label}{mode} target={target:?}");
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
        .args(cargo_owned.then_some("--locked"))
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
