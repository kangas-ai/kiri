//! The existing private disk AC -> verified record -> verified payload path.
use super::{
    identity::CACHE,
    shape::{Call, OUT},
};
use crate::{disk, local};
use anyhow::{ensure, Context, Result};
use cargo_kiri::Blob;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

pub(super) const DIAG_LIMIT: usize = 2 << 20;
const PRODUCT_LIMIT: u64 = 64 << 20;
const STAGING_PARENT: &str = "/target/debug";

// A default POSIX ACL can override umask at creation. chmod alone also does
// not remove named users/groups from an inherited extended access ACL.
fn no_acl(f: &fs::File, attr: &std::ffi::CStr) -> Result<()> {
    use std::os::fd::AsRawFd;
    let n = unsafe { libc::fgetxattr(f.as_raw_fd(), attr.as_ptr(), std::ptr::null_mut(), 0) };
    ensure!(
        n < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ENODATA),
        "ACL present or unverifiable"
    );
    Ok(())
}

pub(super) fn verify_output_dirs() -> Result<()> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    for path in [Path::new(OUT), Path::new(STAGING_PARENT), Path::new("/tmp")] {
        ensure!(path.canonicalize()? == path, "redirected output directory");
        let dir = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
            .open(path)?;
        let meta = dir.metadata()?;
        ensure!(
            meta.gid() == unsafe { libc::getegid() } && meta.mode() & 0o2000 == 0,
            "unmodeled group inheritance"
        );
        no_acl(&dir, c"system.posix_acl_default")?;
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    action: Blob,
    stderr: Blob,
    products: BTreeMap<String, (u32, Blob)>,
}

fn file(dir: &Path, name: &str, bytes: &[u8], files: &mut BTreeMap<Blob, PathBuf>) -> Result<Blob> {
    let path = dir.join(name);
    fs::write(&path, bytes)?;
    let id = Blob::bytes(bytes);
    files.insert(id.clone(), path);
    Ok(id)
}

pub(super) async fn publish(
    db: &disk::Remote,
    key: &Blob,
    call: &Call,
    stderr: &[u8],
) -> Result<()> {
    verify_output_dirs()?;
    let out = Path::new(OUT);
    let actual = fs::read_dir(out)?
        .map(|e| {
            Ok(e?
                .file_name()
                .into_string()
                .map_err(|_| anyhow::anyhow!("product name"))?)
        })
        .collect::<Result<BTreeSet<String>>>()?;
    ensure!(
        actual == call.names.iter().cloned().collect(),
        "unexpected compiler products"
    );
    let mut files = BTreeMap::new();
    let mut products = BTreeMap::new();
    for name in &call.names {
        let path = out.join(name);
        let f = local::regular(&path)?;
        no_acl(&f, c"system.posix_acl_access")?;
        let m = f.metadata()?;
        let mode = m.permissions().mode() & 0o7777;
        ensure!(
            m.len() > 0 && m.len() <= PRODUCT_LIMIT && mode & !0o666 == 0,
            "unexpected output"
        );
        let id = Blob::read(f)?;
        products.insert(name.to_owned(), (mode, id.clone()));
        ensure!(files.insert(id, path).is_none(), "ambiguous product");
    }
    let tmp = tempfile::tempdir_in(CACHE)?;
    let diag = file(tmp.path(), "stderr", stderr, &mut files)?;
    let record = Record {
        action: key.clone(),
        stderr: diag,
        products,
    };
    let manifest = file(
        tmp.path(),
        "manifest",
        &serde_json::to_vec(&record)?,
        &mut files,
    )?;
    db.publish_files(key, &manifest, files, tmp.path()).await
}

/// No target output or diagnostic is exposed until the entire hit is verified.
/// Commit only to vacant names in the exclusive Cargo target; undo any links
/// made by this invocation before falling back. Staging is never a CAS inode.
pub(super) async fn restore(db: &disk::Remote, key: &Blob, call: &Call) -> Result<Option<Vec<u8>>> {
    let Some(manifest) = db.lookup(key).await? else {
        return Ok(None);
    };
    ensure!(manifest.size < 8192, "oversized record");
    let record: Record = serde_json::from_slice(&db.record(&manifest)?)?;
    ensure!(
        record.action == *key
            && record.products.len() == 3
            && record.stderr.size <= DIAG_LIMIT as u64,
        "record mismatch"
    );
    let stderr = db.record(&record.stderr)?;
    let staging = tempfile::tempdir_in(STAGING_PARENT)?;
    let mut files = BTreeMap::new();
    for name in &call.names {
        let (mode, id) = record.products.get(name).context("wrong product set")?;
        ensure!(
            *mode & !0o666 == 0
                && id.size > 0
                && id.size <= PRODUCT_LIMIT
                && files
                    .insert(id.clone(), staging.path().join(name))
                    .is_none(),
            "bad product"
        );
    }
    db.fetch(&files).await?;
    for (name, (mode, _)) in &record.products {
        fs::set_permissions(staging.path().join(name), fs::Permissions::from_mode(*mode))?;
    }
    let out = Path::new(OUT);
    ensure!(fs::read_dir(out)?.next().is_none(), "occupied output");
    verify_output_dirs()?;
    let mut committed = Vec::new();
    for name in &call.names {
        let dest = out.join(name);
        if let Err(e) = fs::hard_link(staging.path().join(name), &dest) {
            for path in committed {
                fs::remove_file(path)?;
            }
            return Err(e.into());
        }
        committed.push(dest);
    }
    Ok(Some(stderr))
}

/// Bounded, optional witnesses for an actual restore or a started compiler.
pub(super) fn note(name: &'static str, key: &Blob) -> Result<()> {
    let mut f = tempfile::NamedTempFile::new_in(CACHE)?;
    f.write_all(key.hash.as_bytes())?;
    f.persist(Path::new(CACHE).join(name))?;
    Ok(())
}
