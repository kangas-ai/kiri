//! Opt-in retained *final outputs*, not a Cargo target or an authority for recipes.
//! Trusted dedicated uid, stable private parent; as with export, no concurrent host writers.
//! A receipt identifies our export, not its contents. Always verify against the current AC record.
use crate::{local, policy, Document};
use anyhow::{ensure, Context, Result};
use cargo_kiri::Blob;
use serde::Serialize;
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::Read,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};

const SEAL: &str = ".kiri-retained-v1";
const INVENTORY: &str = "inventory.json";
pub enum Output {
    Create(PathBuf),
    Reuse(PathBuf, String),
}

fn private(dir: &Path) -> Result<()> {
    let m = dir.symlink_metadata()?;
    ensure!(
        dir.is_absolute()
            && dir.canonicalize()? == dir
            && m.is_dir()
            && m.uid() == unsafe { libc::geteuid() }
            && m.mode() & 0o7777 == 0o700,
        "retained output needs a private owned canonical 0700 directory"
    );
    Ok(())
}

impl Output {
    pub fn check(&self, source: &Path) -> Result<()> {
        let path = match self {
            Self::Create(p) | Self::Reuse(p, _) => p,
        };
        let parent = path.parent().context("missing output parent")?;
        private(parent)?;
        ensure!(
            path.file_name().is_some() && !path.starts_with(source) && !source.starts_with(path),
            "keep retained output outside the source snapshot"
        );
        match self {
            Self::Create(_) => ensure!(
                path.symlink_metadata()
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
                "retain requires a new destination"
            ),
            Self::Reuse(_, _) => private(path)?,
        }
        Ok(())
    }
}

fn receipt(staged: &Path, dest: &Path, record: &Blob, nonce: &[u8; 32]) -> Result<String> {
    let m = staged.symlink_metadata()?;
    Ok(Blob::of(&(
        "kiri/retained-output/1",
        dest,
        m.dev(),
        m.ino(),
        record,
        nonce,
    ))?
    .hash)
}

fn directories(doc: &Document) -> BTreeSet<&Path> {
    doc.payloads()
        .flat_map(|(name, _)| Path::new(name).ancestors().skip(1))
        .collect()
}

/// Finish inside the invocation-private export staging tree, before RENAME_NOREPLACE.
/// The nonce distinguishes generations even if the filesystem later recycles an inode.
pub fn seal(staged: &Path, dest: &Path, record: &Blob, doc: &Document) -> Result<String> {
    let mut nonce = [0; 32];
    File::open("/dev/urandom")?.read_exact(&mut nonce)?;
    fs::write(staged.join(SEAL), nonce)?;
    for name in [SEAL, INVENTORY] {
        fs::set_permissions(staged.join(name), fs::Permissions::from_mode(0o400))?;
    }
    for dir in directories(doc) {
        fs::set_permissions(staged.join(dir), fs::Permissions::from_mode(0o700))?;
    }
    receipt(staged, dest, record, &nonce)
}

fn owned_file(path: &Path, mode: u32) -> Result<File> {
    let file = local::regular(path)?;
    let m = file.metadata()?;
    ensure!(
        m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o7777 == mode && m.nlink() == 1,
        "aliased or foreign retained file"
    );
    Ok(file)
}

#[derive(Default, Serialize)]
pub struct Stats {
    pub io: local::Io, // actual payload hash reads / writes / clones, even for verified test staging
    pub payload_verified_bytes: u64, // logical paths, not deduplicated objects
    pub inventory_read_bytes: u64,
    pub inventory_verified_bytes: u64,
    pub cas_payload_bytes_avoided: u64, // unique objects the ordinary fetch would request
}

/// Only called on a validated AC hit. Never run code from the caller-visible path.
/// For builds the verified export itself is the requested result. Tests need a fresh,
/// read-only sandbox view: clone/copy independently and verify *those* bytes instead.
pub fn reuse(
    root: &Path,
    token: &str,
    record: &Blob,
    doc: &Document,
    test_work: Option<&Path>,
    epoch: u64,
    stats: &mut Stats,
) -> Result<()> {
    private(root)?;
    let mut f = owned_file(&root.join(SEAL), 0o400)?;
    ensure!(f.metadata()?.len() == 32, "invalid retained generation");
    let mut nonce = [0; 32];
    f.read_exact(&mut nonce)?;
    ensure!(
        receipt(root, root, record, &nonce)? == token,
        "wrong retained destination or recipe"
    );
    let mut inventory = owned_file(&root.join(INVENTORY), 0o400)?;
    let mut meta_io = local::Io::default();
    let checked = meta_io.transfer(&mut inventory, None, record);
    stats.inventory_read_bytes = meta_io.read_bytes;
    checked?;
    stats.inventory_verified_bytes = record.size;

    let dirs = directories(doc);
    for dir in &dirs {
        let path = root.join(dir);
        private(&path)?;
        for entry in fs::read_dir(path)? {
            let rel = dir.join(entry?.file_name());
            let name = rel.to_str().context("unexpected retained filename")?;
            ensure!(
                dirs.contains(rel.as_path())
                    || matches!(name, SEAL | INVENTORY)
                    || (name != crate::META && doc.manifest.outputs.contains_key(name)),
                "unexpected retained member"
            );
        }
    }
    for (name, blob) in doc.payloads() {
        let executable = doc.meta.executable.contains(name);
        let path = root.join(name);
        let mut f = owned_file(&path, if executable { 0o500 } else { 0o400 })?;
        if let Some(work) = test_work {
            let dest = local::vacant(work, name)?;
            local::copy(&mut f, &dest, blob, true, &mut stats.io)?;
            policy::stamp(&dest, if executable { 0o755 } else { 0o644 }, epoch)?;
        } else {
            stats.io.transfer(&mut f, None, blob)?;
        }
        stats.payload_verified_bytes += blob.size;
    }
    stats.cas_payload_bytes_avoided = doc
        .payloads()
        .map(|(_, b)| b)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|b| b.size)
        .sum();
    Ok(())
}
