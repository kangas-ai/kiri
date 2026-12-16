//! Offline, fixed-layout SDK assembly. No subprocess, package manager or policy credentials.
use anyhow::{bail, ensure, Context, Result};
use cargo_kiri::{safe, Blob};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::BTreeMap,
    ffi::CString,
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::unix::{
        ffi::OsStrExt,
        fs::{symlink, MetadataExt, OpenOptionsExt},
    },
    path::Path,
};

mod checkout;

const RECIPE: &str = "linux-aarch64-gnu-rust-v1";
const EPOCH: u64 = 1_700_000_000;
const LIMIT: u64 = 32 << 30;

#[derive(Serialize, Deserialize, PartialEq, Debug)]
#[serde(deny_unknown_fields)]
struct Lock {
    recipe: String,
    linux: String,
    rust: String,
    root: String,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
enum Node {
    Dir,
    File(u32, Blob),
    Link(String),
}
type Tree = BTreeMap<String, Node>;

fn digest(tree: &Tree) -> Result<String> {
    Ok(Blob::of(&(RECIPE, EPOCH, tree))?.hash)
}

fn regular(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    ensure!(file.metadata()?.is_file(), "not a regular input");
    Ok(file)
}

fn canonical_dir(path: &Path) -> Result<()> {
    ensure!(
        path.is_absolute() && path.canonicalize()? == path && path.is_dir(),
        "expected canonical absolute directory"
    );
    Ok(())
}

fn scan(root: &Path, sealed: bool) -> Result<Tree> {
    canonical_dir(root)?;
    let mut pending = vec![root.to_owned()];
    let mut tree = Tree::new();
    let mut bytes = 0;
    let device = root.metadata()?.dev();
    while let Some(path) = pending.pop() {
        let meta = path.symlink_metadata()?;
        ensure!(
            meta.dev() == device && meta.mode() & 0o6000 == 0,
            "mount or privileged input"
        );
        let mode = if meta.is_dir() || meta.mode() & 0o111 != 0 {
            0o755
        } else {
            0o644
        };
        if sealed {
            ensure!(
                meta.mtime() == EPOCH as i64
                    && meta.mtime_nsec() == 0
                    && (meta.is_symlink() || meta.mode() & 0o7777 == mode),
                "SDK metadata changed"
            );
        }
        let name = path
            .strip_prefix(root)?
            .to_str()
            .context("non-UTF8 SDK path")?;
        if !name.is_empty() {
            safe(name)?;
            ensure!(
                !name
                    .split('/')
                    .any(|s| matches!(s, ".git" | ".cargo" | ".ssh" | ".gnupg")),
                "private input directory"
            );
        }
        let node = if meta.is_dir() {
            for entry in fs::read_dir(&path)? {
                ensure!(tree.len() + pending.len() < 300_000, "SDK file count bound");
                pending.push(entry?.path());
            }
            if name.is_empty() {
                continue;
            }
            Node::Dir
        } else if meta.is_symlink() {
            // Never descend a link. Require the complete chain to resolve in
            // this component, both before assembly and in the finished tree.
            let target = fs::read_link(&path)?;
            ensure!(target.is_relative(), "absolute SDK link");
            let mut cursor = path.parent().context("missing link parent")?.to_owned();
            for part in target.components() {
                cursor = cursor.join(part).canonicalize()?;
                ensure!(cursor.starts_with(root), "external SDK link");
            }
            Node::Link(target.to_str().context("non-UTF8 link")?.to_owned())
        } else {
            ensure!(
                meta.is_file() && meta.len() <= LIMIT - bytes,
                "special or oversized SDK input"
            );
            bytes += meta.len();
            let blob = Blob::read(regular(&path)?.take(meta.len() + 1))?;
            ensure!(blob.size == meta.len(), "SDK input changed during scan");
            Node::File(mode, blob)
        };
        tree.insert(name.to_owned(), node);
    }
    Ok(tree)
}

fn executable(root: &Path, name: &str) -> Result<()> {
    let path = root.join(name).canonicalize()?;
    ensure!(path.starts_with(root), "external tool");
    let mut file = regular(&path)?;
    let mut h = [0; 20];
    file.read_exact(&mut h)?;
    ensure!(
        file.metadata()?.mode() & 0o111 != 0
            && &h[..6] == b"\x7fELF\x02\x01"
            && matches!(u16::from_le_bytes([h[16], h[17]]), 2 | 3)
            && h[18..] == [183, 0],
        "expected ARM64 Linux executable"
    );
    Ok(())
}

fn plan(inputs: &Path) -> Result<(Lock, Tree)> {
    canonical_dir(inputs)?;
    let linux = inputs.join("linux");
    let rust = inputs.join("rust");
    let mut tree = scan(&linux, false)?;
    let tools = scan(&rust, false)?;
    for tool in [
        "bin/sh",
        "bin/bash",
        "usr/bin/cc",
        "usr/bin/ld",
        "usr/bin/ar",
        "usr/bin/env",
        "usr/bin/date",
        "usr/bin/mktemp",
        "lib/ld-linux-aarch64.so.1",
    ] {
        executable(&linux, tool).context("missing or incompatible Linux tool")?;
    }
    for tool in ["bin/rustc", "bin/rustdoc", "bin/cargo"] {
        executable(&rust, tool).context("missing or incompatible Rust tool")?;
    }
    ensure!(
        tools.iter().any(|(name, node)| name
            .starts_with("lib/rustlib/aarch64-unknown-linux-gnu/lib/libstd-")
            && name.ends_with(".rlib")
            && matches!(node,Node::File(_,b) if b.size > 0)),
        "missing target standard library"
    );
    let linux_id = digest(&tree)?;
    let rust_id = digest(&tools)?;
    for dir in ["opt", "tmp", "dev", "proc", "src", "target", "pilot"] {
        ensure!(
            *tree.entry(dir.into()).or_insert(Node::Dir) == Node::Dir,
            "reserved mount path"
        );
    }
    for dir in [
        "opt/rust",
        "opt/vendor",
        "opt/kiri-git",
        "tmp",
        "dev",
        "proc",
        "src",
        "target",
        "pilot",
    ] {
        let prefix = format!("{dir}/");
        ensure!(
            !tree.keys().any(|k| k.starts_with(&prefix))
                && (!dir.starts_with("opt/") || !tree.contains_key(dir)),
            "reserved SDK subtree is not empty"
        );
    }
    ensure!(
        tree.len() + tools.len() < 300_000,
        "combined SDK entry limit"
    );
    let total: u64 = tree
        .values()
        .chain(tools.values())
        .filter_map(|node| match node {
            Node::File(_, b) => Some(b.size),
            _ => None,
        })
        .sum();
    ensure!(total <= LIMIT, "combined SDK size limit");
    tree.insert("opt/rust".into(), Node::Dir);
    for (name, node) in tools {
        tree.insert(format!("opt/rust/{name}"), node);
    }
    let lock = Lock {
        recipe: RECIPE.into(),
        linux: linux_id,
        rust: rust_id,
        root: digest(&tree)?,
    };
    Ok((lock, tree))
}

fn cpath(path: &Path) -> Result<CString> {
    Ok(CString::new(path.as_os_str().as_bytes())?)
}

fn build(inputs: &Path, output: &Path, approved: &Lock) -> Result<()> {
    let parent = output.parent().context("missing output parent")?;
    canonical_dir(parent)?;
    ensure!(
        output.file_name().is_some() && !parent.starts_with(inputs) && !output.try_exists()?,
        "fresh separate SDK destination required"
    );
    let (actual, tree) = plan(inputs)?;
    ensure!(
        &actual == approved,
        "input or recipe does not match SDK lock"
    );
    let tmp = tempfile::Builder::new()
        .prefix(".sdk-")
        .tempdir_in(parent)?;
    let root = tmp.path().join("root");
    fs::create_dir(&root)?;
    // Parents precede children; no link ever has descendants in the plan.
    for (name, node) in &tree {
        let dest = root.join(name);
        match node {
            Node::Dir => fs::create_dir(dest)?,
            Node::File(mode, blob) => {
                let from = match name.strip_prefix("opt/rust/") {
                    Some(rel) => inputs.join("rust").join(rel),
                    None => inputs.join("linux").join(name),
                };
                let mut src = regular(&from)?.take(blob.size + 1);
                let mut out = File::create_new(&dest)?;
                ensure!(
                    io::copy(&mut src, &mut out)? == blob.size,
                    "input size changed"
                );
                crate::policy::stamp(&dest, *mode, EPOCH)?;
            }
            Node::Link(target) => {
                symlink(target, &dest)?;
                let ts = [libc::timespec {
                    tv_sec: EPOCH as _,
                    tv_nsec: 0,
                }; 2];
                let rc = unsafe {
                    libc::utimensat(
                        libc::AT_FDCWD,
                        cpath(&dest)?.as_ptr(),
                        ts.as_ptr(),
                        libc::AT_SYMLINK_NOFOLLOW,
                    )
                };
                if rc != 0 {
                    return Err(io::Error::last_os_error().into());
                }
            }
        }
    }
    for (name, node) in tree.iter().rev() {
        if matches!(node, Node::Dir) {
            crate::policy::stamp(&root.join(name), 0o755, EPOCH)?;
        }
    }
    crate::policy::stamp(&root, 0o755, EPOCH)?;
    verify(&root, approved)?;
    #[cfg(target_os = "linux")]
    crate::publish::rename_new(&root, output)?;
    #[cfg(not(target_os = "linux"))]
    bail!("Linux required");
    Ok(())
}

fn verify(root: &Path, lock: &Lock) -> Result<()> {
    ensure!(
        digest(&scan(root, true)?)? == lock.root,
        "SDK tree differs from lock"
    );
    Ok(())
}

fn approved(path: &str, hash: &str) -> Result<Lock> {
    let mut raw = Vec::new();
    regular(Path::new(path))?.take(4097).read_to_end(&mut raw)?;
    ensure!(
        raw.len() <= 4096 && Blob::bytes(&raw).hash == hash,
        "wrong SDK lock digest"
    );
    let lock: Lock = serde_json::from_slice(&raw)?;
    ensure!(lock.recipe == RECIPE, "unsupported SDK recipe");
    for id in [&lock.linux, &lock.rust, &lock.root] {
        Blob {
            hash: id.clone(),
            size: 0,
        }
        .validate()?;
    }
    Ok(lock)
}

pub fn run(args: &[String]) -> Result<bool> {
    let native = cfg!(all(target_os = "linux", target_arch = "aarch64"));
    let unprivileged = unsafe { libc::geteuid() } != 0;
    if args.first().is_some_and(|op| op.starts_with("checkout")) {
        ensure!(
            unprivileged,
            "use an unprivileged account for SDK preflight"
        );
        return checkout::run(args);
    }
    if args.len() == 1 && args[0] == "doctor" {
        println!(
            "{}",
            json!({"recipe":RECIPE,"linux_arm64":native,"unprivileged":unprivileged,
            "bwrap_present":Path::new("/usr/bin/bwrap").is_file(),"sandbox_qualified":false})
        );
        ensure!(
            native && unprivileged,
            "SDK assembly requires unprivileged Linux ARM64"
        );
        return Ok(true);
    }
    ensure!(
        native && unprivileged,
        "SDK assembly requires unprivileged Linux ARM64"
    );
    match args {
        [op,inputs] if op == "doctor" => {
            let (lock,tree) = plan(Path::new(inputs))?;
            println!("{}",json!({"recipe":RECIPE,"linux_arm64":native,"unprivileged":unprivileged,
                "input_layout_ok":true,"entries":tree.len(),"root_sha256":lock.root,
                "bwrap_present":Path::new("/usr/bin/bwrap").is_file(),"sandbox_qualified":false}));
        }
        [op,inputs] if op == "lock" => {
            let (lock,_) = plan(Path::new(inputs))?;
            println!("{}",serde_json::to_string(&lock)?);
        }
        [op,path,pin,inputs,out] if op == "build" => {
            let lock = approved(path,pin)?;
            build(Path::new(inputs),Path::new(out),&lock)?;
            println!("{}",json!({"recipe":RECIPE,"root_sha256":lock.root,"lock_sha256":pin}));
        }
        [op,path,pin,root] if op == "verify" => {
            let lock = approved(path,pin)?;
            verify(Path::new(root),&lock)?;
            println!("{}",json!({"verified":true,"root_sha256":lock.root}));
        }
        _ => bail!("sdk doctor [INPUTS] | lock INPUTS | build LOCK LOCK_SHA256 INPUTS NEW_ROOT | verify LOCK LOCK_SHA256 ROOT"),
    }
    Ok(true)
}
