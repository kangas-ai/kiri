//! Local identity in the operator-attested, immutable pilot SDK. Do not infer
//! a compiler identity from `rustc -vV`, a pathname, or an ambient SDK label.
use super::shape::{self, Call, OUT};
use crate::local;
use anyhow::{ensure, Context, Result};
use cargo_kiri::Blob;
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    io::Read,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

pub(super) const CACHE: &str = "/tmp/cache";
pub(super) const RUSTC: &str = "/opt/rust/bin/rustc";
pub(super) const CARGO: &str = "/opt/rust/bin/cargo";
pub(super) const WRAPPER: &str = "/pilot/wrapper";

fn namespace() -> Result<()> {
    let mut found = BTreeSet::new();
    for line in fs::read_to_string("/proc/self/mountinfo")?.lines() {
        let (pre, post) = line.split_once(" - ").context("mountinfo")?;
        let f: Vec<_> = pre.split_whitespace().collect();
        ensure!(f.len() >= 6, "mountinfo");
        let mount = f[4];
        let ro = f[5].split(',').any(|s| s == "ro");
        match mount {
            "/" => ensure!(
                ro && f[3] == "/" && post.starts_with("squashfs "),
                "not the sealed SDK root"
            ),
            "/src" | "/pilot" => ensure!(ro, "writable input"),
            "/target" | "/tmp" => ensure!(!ro, "read-only work directory"),
            "/proc" => ensure!(post.starts_with("proc "), "invalid proc"),
            "/dev" => (),
            s if s.starts_with("/dev/") || s.starts_with("/proc/") => continue,
            _ => anyhow::bail!("additional mount"),
        }
        ensure!(found.insert(mount.to_owned()), "overmount");
    }
    ensure!(found.len() == 7, "incomplete namespace");
    Ok(())
}

// Some Cargo builds add the profile directory as well as deps to the loader
// path. Admit only its empty Cargo scaffold, never a library or hwcaps tree.
fn clean_profile_dir() -> Result<bool> {
    let dir = Path::new("/target/debug");
    ensure!(dir.canonicalize()? == dir, "redirected profile");
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        match entry.file_name().to_str() {
            Some("deps" | "build" | "incremental" | "examples" | ".fingerprint")
                if kind.is_dir() =>
            {
                ()
            }
            Some(".cargo-lock") if kind.is_file() && entry.metadata()?.len() == 0 => (),
            _ => return Ok(false),
        }
    }
    Ok(true)
}

// Only Cargo's descriptor-pair spellings. Do not read/write a token or infer
// serial scheduling here. Same pipe identity, direction and inheritability
// matter to rustc diagnostics; provenance comes from the fixed launcher.
pub(super) fn live_jobserver(flags: &str) -> bool {
    fn pair(flags: &str) -> Option<(i32, i32)> {
        let mut words = flags.strip_prefix("-j ")?.split(' ');
        let first = words.next()?;
        let spec = if let Some(old) = first.strip_prefix("--jobserver-fds=") {
            if let Some(new) = words.next() {
                if new.strip_prefix("--jobserver-auth=")? != old {
                    return None;
                }
            }
            old
        } else {
            first.strip_prefix("--jobserver-auth=")?
        };
        if words.next().is_some() {
            return None;
        }
        let (r, w) = spec.split_once(',')?;
        Some((r.parse().ok()?, w.parse().ok()?))
    }
    let Some((r, w)) = pair(flags) else {
        return false;
    };
    fn endpoint(fd: i32, direction: i32) -> Option<(libc::dev_t, libc::ino_t)> {
        if fd < 3 {
            return None;
        }
        // Probe numbers, not borrowed/owned Rust fds: flags may name no open fd.
        unsafe {
            if libc::fcntl(fd, libc::F_GETFD) != 0 {
                return None;
            }
            let flags = libc::fcntl(fd, libc::F_GETFL);
            // O_PATH can stat a FIFO and has O_RDONLY's zero access bits,
            // but cannot read tokens. Neither query consumes a token.
            if flags < 0 || flags & (libc::O_PATH | libc::O_ACCMODE) != direction {
                return None;
            }
            let mut s = std::mem::MaybeUninit::uninit();
            if libc::fstat(fd, s.as_mut_ptr()) != 0 {
                return None;
            }
            // Successful fstat initialized this libc::stat.
            let s = s.assume_init();
            (s.st_mode & libc::S_IFMT == libc::S_IFIFO).then_some((s.st_dev, s.st_ino))
        }
    }
    endpoint(r, libc::O_RDONLY).is_some_and(|id| endpoint(w, libc::O_WRONLY) == Some(id))
}

fn environment() -> Result<BTreeMap<String, String>> {
    let mut result = BTreeMap::new();
    for (name, value) in env::vars_os() {
        let k = name.to_str().context("non-UTF8 environment")?;
        let v = value.to_str().context("non-UTF8 environment")?;
        ensure!(
            match k {
                "KIRI_NATIVE_CACHE" => v == CACHE,
                "HOME" => v == "/tmp/home",
                "CARGO_HOME" => v == "/tmp/cargo",
                "PATH" => v == "/opt/rust/bin:/usr/bin:/bin",
                "RUSTC" => v == RUSTC,
                "CARGO" => v == "/opt/rust/bin/cargo",
                "CARGO_TARGET_DIR" => v == "/target",
                "RUSTC_WRAPPER" => v == "/pilot/wrapper",
                "CARGO_BUILD_JOBS" => v == "1",
                "LD_LIBRARY_PATH" => {
                    // No loader search in an uncontrolled directory. Cargo may put
                    // the (necessarily empty at admission) dependency directory first.
                    v.split(':').all(|d| {
                        d == OUT
                            || (d == "/target/debug" && clean_profile_dir().unwrap_or(false))
                            || (matches!(
                                d,
                                "/opt/rust/lib"
                                    | "/opt/rust/lib/rustlib/aarch64-unknown-linux-gnu/lib"
                            ) && Path::new(d)
                                .canonicalize()
                                .is_ok_and(|p| p.starts_with("/opt/rust")))
                    })
                }
                "KIRI_NATIVE_SDK_SHA256"
                | "CARGO_CRATE_NAME"
                | "CARGO_MANIFEST_DIR"
                | "CARGO_MANIFEST_PATH"
                | "CARGO_PRIMARY_PACKAGE"
                | "PWD" => true,
                "CARGO_MAKEFLAGS" => live_jobserver(v),
                k if k.starts_with("CARGO_PKG_") => true,
                _ => false,
            },
            "unmodeled environment"
        );
        result.insert(k.to_owned(), v.to_owned());
    }
    for (k, v) in [
        ("CARGO_BUILD_JOBS", "1"),
        ("CARGO_TARGET_DIR", "/target"),
        ("PATH", "/opt/rust/bin:/usr/bin:/bin"),
    ] {
        ensure!(
            result.get(k).map(String::as_str) == Some(v),
            "missing runner setting"
        );
    }
    Ok(result)
}

pub(super) fn sealed_sdk() -> Result<String> {
    ensure!(cfg!(target_arch = "aarch64"), "unsupported target");
    namespace()?;
    ensure!(
        std::env::current_exe()? == Path::new(WRAPPER),
        "not runner wrapper"
    );
    let pin = env::var("KIRI_NATIVE_SDK_SHA256")?;
    Blob {
        hash: pin.clone(),
        size: 0,
    }
    .validate()?;
    Ok(pin)
}

// Only the fixed serial launcher can spawn SDK Cargo and remain as its
// parent in this binary. Ordinary pass-through replaces the wrapper with exec.
// This check is confined to the already verified pilot namespace; never read
// the parent environment or try to reconstruct Cargo's option precedence.
fn serial_launcher() -> Result<()> {
    let cargo = unsafe { libc::getppid() };
    ensure!(
        fs::read_link(format!("/proc/{cargo}/exe"))? == Path::new(CARGO).canonicalize()?,
        "not SDK Cargo"
    );
    let status = fs::read_to_string(format!("/proc/{cargo}/status"))?;
    let parent: u32 = status
        .lines()
        .find_map(|s| s.strip_prefix("PPid:"))
        .context("missing launcher")?
        .trim()
        .parse()?;
    ensure!(
        fs::read_link(format!("/proc/{parent}/exe"))? == Path::new(WRAPPER),
        "not fixed launcher"
    );
    Ok(())
}

pub(super) fn identify(args: &[String], call: &Call) -> Result<Blob> {
    sealed_sdk()?;
    serial_launcher()?;
    super::store::verify_output_dirs()?;
    let env = environment()?;
    let cwd = std::env::current_dir()?;
    let pkg = PathBuf::from(env.get("CARGO_MANIFEST_DIR").context("not Cargo")?);
    ensure!(
        pkg.parent() == Some(Path::new("/src"))
            && pkg.canonicalize()? == pkg
            && (cwd == Path::new("/src") || cwd == pkg),
        "package outside fixture layout"
    );
    let source = cwd.join(&call.source);
    ensure!(
        source == pkg.join("src/lib.rs")
            && source.canonicalize()? == source
            && env.get("CARGO_CRATE_NAME") == Some(&call.name),
        "source layout"
    );
    ensure!(
        Path::new(OUT).canonicalize()? == Path::new(OUT) && fs::read_dir(OUT)?.next().is_none(),
        "nonempty or redirected dependency search path"
    );
    let mut bytes = Vec::new();
    let f = local::regular(&source)?;
    let meta = f.metadata()?;
    f.take((64 << 10) + 1).read_to_end(&mut bytes)?;
    ensure!(shape::simple_source(&bytes), "unmodeled source");
    let driver = Blob::read(local::regular(Path::new(WRAPPER))?)?;
    let status = fs::read_to_string("/proc/self/status")?;
    let mask = status
        .lines()
        .find(|l| l.starts_with("Umask:"))
        .context("umask")?;
    let platform = (
        fs::read_to_string("/proc/sys/kernel/random/boot_id")?,
        fs::read_to_string("/proc/sys/kernel/osrelease")?,
        fs::metadata("/")?.dev(),
        unsafe { libc::getauxval(libc::AT_HWCAP) },
        unsafe { libc::getauxval(libc::AT_HWCAP2) },
    );
    Blob::of(&(
        "kiri/native-leaf/1",
        driver,
        RUSTC,
        args,
        cwd,
        env,
        (
            Blob::bytes(&bytes),
            meta.mode(),
            meta.mtime(),
            meta.mtime_nsec(),
        ),
        platform,
        mask,
    ))
}
