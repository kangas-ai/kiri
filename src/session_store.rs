//! Private single-authority data plane for a qualified native session. No discovery from
//! a checkout, socket request, ambient role variable or compiler callback. The host opens
//! the intended capability; only a verified supervised completion may stage a writer.
use crate::{
    artifacts::{self, Declaration, Frame, Member, Space, VerifiedGeneration},
    Blob,
};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Seek, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;
const FORMAT: &str = "kiri/native-session-parent/1";
const MAX_RECORD: u64 = 4 << 20;
const MAX_MEMBER: u64 = 512 << 20;
const MAX_TOTAL: u64 = 2 << 30;
#[derive(Clone)]
pub struct Reader {
    root: PathBuf,
}
#[derive(Clone)]
pub struct Writer {
    reader: Reader,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Admission {
    format: String,
    action: Blob,
    record: Blob,
}
/// A writer holds a staged immutable CAS generation but has not admitted it yet.
/// Dropping this value (failed Cargo, cancellation, incomplete capture) creates no hit.
pub struct Pending {
    root: PathBuf,
    action: Blob,
    record: Blob,
}
fn validate_root(root: &Path) -> Result<PathBuf> {
    let m = root.symlink_metadata()?;
    ensure!(
        root.is_absolute()
            && root.canonicalize()? == root
            && m.is_dir()
            && m.uid() == unsafe { libc::geteuid() }
            && m.mode() & 0o077 == 0,
        "expected a session-owned private store"
    );
    Ok(root.to_owned())
}
fn open(f: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(f)
}
fn bounded(mut f: File, limit: u64) -> Result<Vec<u8>> {
    let m = f.metadata()?;
    ensure!(m.is_file() && m.len() <= limit, "unbounded session record");
    let mut b = Vec::with_capacity(m.len() as usize);
    (&mut f).take(limit + 1).read_to_end(&mut b)?;
    ensure!(b.len() as u64 == m.len(), "session record changed");
    Ok(b)
}
fn idx(root: &Path, action: &Blob) -> PathBuf {
    root.join(format!("entry-{}-{}", action.hash, action.size))
}
fn blob(root: &Path, p: &Blob) -> Result<PathBuf> {
    p.validate()?;
    Ok(root.join(format!("object-{}-{}", p.hash, p.size)))
}
fn no_clobber(tmp: NamedTempFile, dest: &Path, expected: &Blob) -> Result<()> {
    match tmp.persist_noclobber(dest) {
        Ok(_) => Ok(()),
        Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => {
            let f = open(dest)?;
            let m = f.metadata()?;
            ensure!(
                m.is_file() && m.len() == expected.size && Blob::read(f)? == *expected,
                "conflicting or corrupt session object"
            );
            Ok(())
        }
        Err(e) => Err(e.error.into()),
    }
}
impl Reader {
    /// The calling host validates assignment and role *before* opening this private store.
    pub fn private(root: &Path) -> Result<Self> {
        Ok(Self {
            root: validate_root(root)?,
        })
    }
    pub fn restore(
        &self,
        scratch: &Path,
        action: &Blob,
        expected: &[Declaration],
    ) -> Result<Option<VerifiedGeneration>> {
        action.validate()?;
        let f = match open(&idx(&self.root, action)) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let a: Admission = serde_json::from_slice(&bounded(f, 1024)?)?;
        ensure!(
            a.format == FORMAT && a.action == *action && a.record.size <= MAX_RECORD,
            "invalid session admission"
        );
        let bytes = bounded(open(&blob(&self.root, &a.record)?)?, MAX_RECORD)?;
        Ok(Some(VerifiedGeneration::prepare(
            scratch,
            &a.record,
            &bytes,
            action,
            expected,
            |p| Ok(open(&blob(&self.root, p)?)?),
        )?))
    }
}
impl Writer {
    pub fn private(root: &Path) -> Result<Self> {
        Ok(Self {
            reader: Reader::private(root)?,
        })
    }
    /// Only call from the trusted successful supervised completion callback. `files` are
    /// its still-owned completed generation, not operands or paths supplied by the wrapper.
    pub fn stage(
        &self,
        action: &Blob,
        files: Vec<(Declaration, File)>,
        frames: Vec<Frame>,
    ) -> Result<Pending> {
        action.validate()?;
        ensure!(
            (1..=512).contains(&files.len()),
            "invalid session output count"
        );
        let mut members = vec![];
        let mut total = 0u64;
        for (decl, mut f) in files {
            ensure!(
                decl.space == Space::Output && decl.producer == *action,
                "unbound output declaration"
            );
            let m = f.metadata()?;
            ensure!(
                m.is_file() && m.len() <= MAX_MEMBER && m.mode() & 0o7777 == decl.mode,
                "unexpected completed output"
            );
            total = total.checked_add(m.len()).context("output overflow")?;
            ensure!(total <= MAX_TOTAL, "session outputs too large");
            let mut tmp = NamedTempFile::new_in(&self.reader.root)?;
            f.rewind()?;
            let copied = io::copy(&mut (&mut f).take(m.len() + 1), tmp.as_file_mut())?;
            let end = f.metadata()?;
            ensure!(
                copied == m.len()
                    && end.len() == m.len()
                    && end.mtime() == m.mtime()
                    && end.mtime_nsec() == m.mtime_nsec()
                    && end.ctime() == m.ctime()
                    && end.ctime_nsec() == m.ctime_nsec(),
                "completed output changed"
            );
            tmp.as_file_mut().rewind()?;
            let p = Blob::read(tmp.as_file_mut())?;
            no_clobber(tmp, &blob(&self.reader.root, &p)?, &p)?;
            members.push(Member {
                declaration: decl,
                contents: p,
            });
        }
        let b = artifacts::encode(action.clone(), members, frames)?;
        let record = Blob::bytes(&b);
        let mut t = NamedTempFile::new_in(&self.reader.root)?;
        t.write_all(&b)?;
        no_clobber(t, &blob(&self.reader.root, &record)?, &record)?;
        Ok(Pending {
            root: self.reader.root.clone(),
            action: action.clone(),
            record,
        })
    }
}
impl Pending {
    pub(crate) fn prepare(
        &self,
        scratch: &Path,
        slots: &[Declaration],
    ) -> Result<VerifiedGeneration> {
        let b = bounded(open(&blob(&self.root, &self.record)?)?, MAX_RECORD)?;
        VerifiedGeneration::prepare(scratch, &self.record, &b, &self.action, slots, |id| {
            Ok(open(&blob(&self.root, id)?)?)
        })
    }

    /// Called by the host after the owning Cargo session succeeds; never by a tool offer.
    pub fn admit(self) -> Result<Blob> {
        let a = Admission {
            format: FORMAT.to_owned(),
            action: self.action.clone(),
            record: self.record.clone(),
        };
        let b = serde_json::to_vec(&a)?;
        let mut f = NamedTempFile::new_in(&self.root)?;
        f.write_all(&b)?;
        no_clobber(f, &idx(&self.root, &self.action), &Blob::bytes(&b))?;
        Ok(self.record)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    #[test]
    fn completed_real_compiler_output_is_not_admitted_before_session_success() -> Result<()> {
        let t = tempfile::tempdir()?;
        fs::set_permissions(t.path(), fs::Permissions::from_mode(0o700))?;
        let build = tempfile::tempdir()?;
        let scratch = tempfile::tempdir()?;
        let src = build.path().join("lib.rs");
        fs::write(&src, "pub fn value()->u8{7}\n")?;
        let out = build.path().join("libsample.rmeta");
        let c = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
        use std::os::unix::process::CommandExt;
        let mut cmd = std::process::Command::new(c);
        unsafe {
            cmd.pre_exec(|| {
                libc::umask(0o077);
                Ok(())
            });
        }
        ensure!(
            cmd.args([
                "--edition=2021",
                "--crate-type=lib",
                "--emit=metadata",
                "--crate-name",
                "sample"
            ])
            .arg(&src)
            .arg("-o")
            .arg(&out)
            .status()?
            .success(),
            "fixture compiler failed"
        );
        ensure!(
            out.metadata()?.mode() & 0o777 == 0o600,
            "unexpected real private output mode"
        );
        let action = Blob::of(&("fixture-compiler-contract", Blob::read(File::open(&src)?)?))?;
        let decl = Declaration {
            producer: action.clone(),
            space: Space::Output,
            name: "libsample.rmeta".into(),
            mode: 0o600,
        };
        let reader = Reader::private(t.path())?;
        let writer = Writer::private(t.path())?;
        let stage = || writer.stage(&action, vec![(decl.clone(), File::open(&out)?)], vec![]);
        drop(stage()?);
        assert!(reader
            .restore(scratch.path(), &action, std::slice::from_ref(&decl))?
            .is_none());
        let p = stage()?;
        assert!(reader
            .restore(scratch.path(), &action, std::slice::from_ref(&decl))?
            .is_none());
        let pin = p.admit()?;
        let installed = reader
            .restore(scratch.path(), &action, std::slice::from_ref(&decl))?
            .context("miss")?
            .install_new(&scratch.path().join("child"))?;
        assert_eq!(installed.manifest(), &pin);
        assert_eq!(
            fs::read(scratch.path().join("child/libsample.rmeta"))?,
            fs::read(&out)?
        );
        assert!(reader
            .restore(
                scratch.path(),
                &Blob::bytes(b"changed"),
                std::slice::from_ref(&decl)
            )?
            .is_none());
        fs::remove_file(blob(t.path(), &Blob::read(File::open(out)?)?)?)?;
        assert!(reader.restore(scratch.path(), &action, &[decl]).is_err());
        Ok(())
    }
}
