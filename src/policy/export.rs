//! Never traverse a checkout symlink. Walk parents via held directory handles;
//! resolve the one admitted directory link only against the finished inventory.
use super::*;
use std::{
    ffi::CString,
    io::Read,
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{symlink, OpenOptionsExt},
        },
    },
};

pub(super) fn pinned(f: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", f.as_raw_fd()))
}
pub(super) fn directory(path: &Path) -> Result<File> {
    Ok(File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(path)?)
}

pub(super) fn descend(root: &File, rel: &Path) -> Result<File> {
    let mut fd = root.try_clone()?;
    for component in rel.iter() {
        fd = directory(&pinned(&fd).join(component))?;
    }
    Ok(fd)
}

pub(super) fn unchanged(a: &fs::Metadata, b: &fs::Metadata) -> Result<()> {
    ensure!(
        (a.dev(), a.ino(), a.ctime(), a.ctime_nsec())
            == (b.dev(), b.ino(), b.ctime(), b.ctime_nsec()),
        "source changed during snapshot"
    );
    Ok(())
}

pub(super) fn copy(from: &Path, meta: &fs::Metadata, dest: &Path) -> Result<()> {
    let mut fd = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(from)?;
    unchanged(meta, &fd.metadata()?)?;
    let copied = std::io::copy(
        &mut (&mut fd).take(meta.len() + 1),
        &mut File::create_new(dest)?,
    )?;
    ensure!(copied == meta.len(), "source changed during snapshot");
    unchanged(meta, &fd.metadata()?)
}

pub(super) const LINK: &str = "HomebrewFormula";

pub(super) fn install_link(
    p: &Policy,
    root: &Path,
    target: &str,
    inventory: &Inventory,
) -> Result<()> {
    safe(target)?; // bounded, relative, no empty, dot or parent components
    ensure!(
        target
            .split('/')
            .all(|c| !c.starts_with('.') && c != "target")
            && inventory
                .get(target)
                .is_some_and(|(mode, _)| *mode == 0o40755),
        "link must name an inventoried source directory"
    );
    // There are no links in the destination yet, and no subsequent traversal
    // through this name. Do not expose a writable generated subtree via an alias.
    for name in &p.generated_dirs {
        let generated = Path::new(name);
        ensure!(
            !generated.starts_with(LINK)
                && !generated.starts_with(target)
                && !Path::new(target).starts_with(generated),
            "link overlaps generated directory"
        );
    }
    let dest = root.join(LINK);
    symlink(target, &dest)?;
    let dest = CString::new(dest.as_os_str().as_bytes())?;
    let times = [libc::timespec {
        tv_sec: p.epoch.try_into()?,
        tv_nsec: 0,
    }; 2];
    // SAFETY: NUL-terminated path and two live timestamps. Never touch the referent.
    if unsafe {
        libc::utimensat(
            libc::AT_FDCWD,
            dest.as_ptr(),
            times.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}
