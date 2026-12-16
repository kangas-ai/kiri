//! Immutable backing for the two dependency search roots. This layer does not
//! mount filesystems or grant privileges. The sandbox supervisor mounts only the
//! descriptor issued here, read-only at the qualified logical path, and checks
//! the mounted inventory before letting the consumer start. Never overlay a
//! single verified file on a directory that still has concurrent writers.
use super::{Member, Space, VerifiedGeneration, MAX_TOTAL};
use crate::Blob;
use anyhow::{ensure, Context, Result};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Seek},
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd},
        unix::fs::PermissionsExt,
    },
    path::Path,
    process::{Command, Stdio},
};

pub struct SealedImage {
    backing: File,
    image: Blob,
    manifest: Blob,
    members: Vec<Member>,
}

impl VerifiedGeneration {
    /// `packer` is the independently pinned digest of the installed host tool in
    /// the trusted toolchain, never an executable or a path from the manifest.
    /// The fixed format and metadata are part of the view; this is not a way
    /// to ignore source timestamps in a compiler recipe.
    pub fn seal_dependencies(self, packer: &Blob) -> Result<SealedImage> {
        ensure!(
            self.record.members[0].declaration.space != Space::Output,
            "not an input generation"
        );
        let tool = File::open("/usr/bin/mksquashfs")?;
        ensure!(&Blob::read(&tool)? == packer, "unqualified image builder");
        let image = tempfile::NamedTempFile::new_in(
            self.stage.path().parent().context("missing stage parent")?,
        )?;
        let status = Command::new(format!("/proc/self/fd/{}", tool.as_raw_fd()))
            .env_clear()
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .arg(self.stage.path())
            .arg(image.path())
            .args([
                "-noappend",
                "-no-xattrs",
                "-all-root",
                "-mkfs-time",
                "0",
                "-all-time",
                "0",
                "-root-mode",
                "755",
                "-processors",
                "1",
                "-no-progress",
                "-comp",
                "gzip",
            ])
            .status()?;
        ensure!(status.success(), "immutable image builder failed: {status}");
        let (backing, digest) = sealed_copy(image.reopen()?)?;
        Ok(SealedImage {
            backing,
            image: digest,
            manifest: self.pin,
            members: self.record.members,
        })
    }
}

pub(super) fn sealed_copy(mut input: File) -> Result<(File, Blob)> {
    let size = input.metadata()?.len();
    ensure!(
        (1..=MAX_TOTAL + (16 << 20)).contains(&size),
        "invalid packed image size"
    );
    // SAFETY: name is a constant C string; ownership is taken only on success.
    let raw = unsafe {
        libc::memfd_create(
            c"kiri-dependencies".as_ptr(),
            libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
        )
    };
    if raw < 0 {
        return Err(io::Error::last_os_error().into());
    }
    let mut backing = unsafe { File::from_raw_fd(raw) };
    use std::io::Read;
    ensure!(
        io::copy(&mut (&mut input).take(size + 1), &mut backing)? == size,
        "image size changed"
    );
    let seals = libc::F_SEAL_WRITE | libc::F_SEAL_GROW | libc::F_SEAL_SHRINK | libc::F_SEAL_SEAL;
    // SAFETY: fd is live; neither the memfd name nor a path grants a writer access.
    if unsafe { libc::fcntl(raw, libc::F_ADD_SEALS, seals) } == -1 {
        return Err(io::Error::last_os_error().into());
    }
    backing.rewind()?;
    let digest = Blob::read(&backing)?;
    backing.rewind()?;
    Ok((backing, digest))
}

impl SealedImage {
    pub fn fd(&self) -> BorrowedFd<'_> {
        self.backing.as_fd()
    }
    pub fn digest(&self) -> &Blob {
        &self.image
    }
    pub fn manifest(&self) -> &Blob {
        &self.manifest
    }

    /// Verify the actual mount created by the supervisor from `self.fd()`.
    /// The supervisor must retain namespace/mount custody through consumption.
    /// Checking unrelated path bytes by itself does not establish this binding.
    pub fn verify_mounted(&self, root: &Path) -> Result<()> {
        let fd = File::open(root)?;
        let mut info = std::mem::MaybeUninit::uninit();
        // SAFETY: kernel initializes info on success; fd stays live.
        if unsafe { libc::fstatfs(fd.as_raw_fd(), info.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error().into());
        }
        ensure!(
            unsafe { info.assume_init() }.f_type as u64 == 0x73717368,
            "not a squashfs mount"
        );
        verify_inventory(root, &self.members)
    }
}

pub(super) fn verify_inventory(root: &Path, members: &[Member]) -> Result<()> {
    let mut expected = BTreeMap::new();
    for m in members {
        expected.insert(m.declaration.slot()?, m);
    }
    let mut roots = 0;
    for dir in root.read_dir()? {
        let dir = dir?;
        let name = dir.file_name();
        ensure!(
            dir.file_type()?.is_dir() && (name == "deps" || name == "native"),
            "unexpected search root"
        );
        roots += 1;
        for entry in dir.path().read_dir()? {
            let entry = entry?;
            ensure!(entry.file_type()?.is_file(), "unexpected member type");
            let path = entry.path();
            let m = expected
                .remove(path.strip_prefix(root)?)
                .context("undeclared image member")?;
            let f = File::open(&path)?;
            let meta = f.metadata()?;
            ensure!(
                meta.len() == m.contents.size
                    && meta.permissions().mode() & 0o7777 == m.declaration.mode,
                "wrong image member attributes"
            );
            ensure!(Blob::read(f)? == m.contents, "wrong image member bytes");
        }
    }
    ensure!(roots == 2 && expected.is_empty(), "incomplete image");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    #[test]
    fn immutable_backing_is_not_a_read_only_alias_of_an_open_writer() -> Result<()> {
        let mut writer = tempfile::tempfile()?;
        writer.write_all(b"good")?;
        writer.rewind()?;
        let (mut backing, digest) = sealed_copy(writer.try_clone()?)?;
        writer.rewind()?;
        writer.write_all(b"evil")?;
        assert!(backing.write_all(b"evil").is_err());
        assert!(backing.set_len(0).is_err());
        assert_eq!(digest, Blob::bytes(b"good"));
        assert_eq!(Blob::read(&mut backing)?, digest);
        Ok(())
    }
}
