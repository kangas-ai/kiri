//! Local output operations in an invocation-private tree after its sandbox writers have exited.
//! A digest filename, timestamps and inode identity are never proof of file content.
use anyhow::{ensure, Context, Result};
use cargo_kiri::{safe, Blob};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

#[derive(Default, Serialize)]
pub struct Io {
    pub read_bytes: u64,
    pub written_bytes: u64,
    pub moved_files: u64,
    pub cloned_files: u64,
    pub streamed_copies: u64,
}

pub fn regular(path: &Path) -> Result<File> {
    let parent = path.parent().context("missing parent")?;
    ensure!(parent.canonicalize()? == parent, "redirected parent");
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    ensure!(f.metadata()?.is_file(), "not a regular file");
    Ok(f)
}

/// Count actual object I/O, including a rejected transfer. Hash the bytes being written, not a second read.
impl Io {
    pub fn transfer(
        &mut self,
        src: &mut File,
        mut dst: Option<&mut File>,
        key: &Blob,
    ) -> Result<()> {
        key.validate()?;
        ensure!(src.metadata()?.len() == key.size, "wrong object length");
        let mut hash = Sha256::new();
        let mut total = 0;
        let mut buf = vec![0; 128 << 10];
        loop {
            let n = src.read(&mut buf)?;
            if n == 0 {
                break;
            }
            total += n as u64;
            self.read_bytes += n as u64;
            ensure!(total <= key.size, "object grew");
            hash.update(&buf[..n]);
            if let Some(f) = dst.as_mut() {
                f.write_all(&buf[..n])?;
                self.written_bytes += n as u64;
            }
        }
        ensure!(
            total == key.size && format!("{:x}", hash.finalize()) == key.hash,
            "object checksum mismatch"
        );
        Ok(())
    }
}

/// Roots are private and stable. Check each component *before* creating its children.
pub fn vacant(root: &Path, name: &str) -> Result<PathBuf> {
    safe(name)?;
    ensure!(root.canonicalize()? == root, "redirected root");
    let mut parent = root.to_owned();
    let mut parts = name.split('/').peekable();
    while let Some(part) = parts.next() {
        parent.push(part);
        if parts.peek().is_none() {
            match parent.symlink_metadata() {
                Err(e) if e.kind() == ErrorKind::NotFound => return Ok(parent),
                Err(e) => return Err(e.into()),
                Ok(_) => anyhow::bail!("occupied output"),
            }
        }
        match fs::create_dir(&parent) {
            Err(e) if e.kind() == ErrorKind::AlreadyExists => ensure!(
                parent.symlink_metadata()?.is_dir(),
                "redirected output directory"
            ),
            result => result?,
        }
    }
    anyhow::bail!("empty output")
}

/// Consume only an unaliased file from private staging (never from shared CAS).
/// If a build left hard links, or an export crosses a device, stream into an independent inode instead.
pub fn place(
    src: &Path,
    dest: &Path,
    key: &Blob,
    consume: bool,
    verify: bool,
    io: &mut Io,
) -> Result<()> {
    let mut f = regular(src)?;
    let meta = f.metadata()?;
    ensure!(meta.len() == key.size, "wrong materialized size");
    if consume && meta.nlink() == 1 {
        // Destination is absent in a private, single-writer staging tree, never the public export name.
        match fs::rename(src, dest) {
            Ok(()) => {
                io.moved_files += 1;
                if verify {
                    io.transfer(&mut f, None, key)?;
                }
                return Ok(());
            }
            Err(e) if e.raw_os_error() == Some(libc::EXDEV) => (),
            Err(e) => return Err(e.into()),
        }
    }
    copy(&mut f, dest, key, verify, io)
}

/// Place an independent inode from the actual descriptor inspected by the caller.
pub fn copy(f: &mut File, dest: &Path, key: &Blob, verify: bool, io: &mut Io) -> Result<()> {
    let meta = f.metadata()?;
    ensure!(
        meta.is_file() && meta.len() == key.size,
        "wrong materialized size"
    );
    let mut out = OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .open(dest)?;
    #[cfg(target_os = "linux")]
    let cloned = {
        use std::os::fd::AsRawFd;
        // FICLONE takes the live source fd by value in the ioctl argument word,
        // not a pointer to an int. create_new supplied a distinct destination.
        let source = f.as_raw_fd() as libc::c_ulong;
        if unsafe { libc::ioctl(out.as_raw_fd(), libc::FICLONE, source) } == 0 {
            true
        } else {
            let err = std::io::Error::last_os_error();
            if !matches!(
                err.raw_os_error(),
                Some(libc::EXDEV | libc::ENOTTY | libc::EOPNOTSUPP | libc::EINVAL | libc::ENOSYS)
            ) {
                return Err(err.into());
            }
            false
        }
    };
    #[cfg(not(target_os = "linux"))]
    let cloned = false;
    if cloned {
        io.cloned_files += 1;
        if verify {
            io.transfer(&mut out, None, key)?;
        }
    } else {
        io.transfer(f, Some(&mut out), key)?;
        io.streamed_copies += 1;
    }
    use std::os::unix::fs::PermissionsExt;
    out.set_permissions(fs::Permissions::from_mode(if meta.mode() & 0o111 != 0 {
        0o755
    } else {
        0o644
    }))?;
    Ok(())
}
