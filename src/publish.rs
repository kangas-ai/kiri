//! Linux atomic publication for exports, SDKs and project configuration.
use std::{ffi::CString, io, os::unix::ffi::OsStrExt, path::Path};

/// The caller controls both parent directories. Never emulate this with an
/// existence check followed by rename: a competing entry could be lost.
pub(crate) fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    let from = CString::new(from.as_os_str().as_bytes())?;
    let to = CString::new(to.as_os_str().as_bytes())?;
    // SAFETY: both C strings are NUL-terminated and live through the syscall.
    let rc = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::rename_new;
    use std::{fs, io, os::unix::fs::symlink};

    #[test]
    fn publish_directory_never_replaces_even_an_empty_directory() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let staged = root.path().join("staged");
        let dest = root.path().join("dest");
        fs::create_dir(&staged)?;
        fs::write(staged.join("value"), b"new")?;
        fs::create_dir(&dest)?;
        assert_eq!(
            rename_new(&staged, &dest).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert!(fs::read_dir(&dest)?.next().is_none());
        fs::remove_dir(&dest)?;
        rename_new(&staged, &dest)?;
        assert!(!staged.try_exists()?);
        assert_eq!(fs::read(dest.join("value"))?, b"new");
        Ok(())
    }

    #[test]
    fn publish_file_preserves_a_competing_entry_and_the_source() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let staged = root.path().join("staged");
        let dest = root.path().join("dest");
        fs::write(&staged, b"new")?;
        fs::write(&dest, b"existing")?;
        assert_eq!(
            rename_new(&staged, &dest).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&dest)?, b"existing");
        fs::remove_file(&dest)?;
        symlink("missing", &dest)?;
        assert_eq!(
            rename_new(&staged, &dest).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read_link(&dest)?, std::path::Path::new("missing"));
        assert_eq!(fs::read(&staged)?, b"new");
        Ok(())
    }
}
