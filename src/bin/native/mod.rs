//! A local-only cache for one sealed Cargo/rustc shape. `None` means no child
//! was started, no diagnostics were replayed, and normal exec is still correct.
mod identity;
mod shape;
mod store;
#[cfg(test)]
mod tests;

use crate::disk;
use std::{
    ffi::{OsStr, OsString},
    io::{self, Read, Write},
    os::unix::process::{CommandExt, ExitStatusExt},
    path::PathBuf,
    process::{Command, ExitCode, ExitStatus, Stdio},
};

fn status(s: ExitStatus) -> ExitCode {
    if let Some(sig) = s.signal() {
        // Cargo distinguishes a signal death from `exit(128+sig)`.
        unsafe {
            libc::signal(sig, libc::SIG_DFL);
            let mut set = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            libc::sigaddset(&mut set, sig);
            libc::pthread_sigmask(libc::SIG_UNBLOCK, &set, std::ptr::null_mut());
            libc::raise(sig);
        }
        return ExitCode::from((128 + sig) as u8);
    }
    ExitCode::from(s.code().unwrap_or(1) as u8)
}

/// Stream misses through immediately; put a bound on speculation, never on
/// diagnostics delivered to Cargo. Preserve stdout even though it disqualifies
/// this compiler result from publication.
fn relay(mut src: impl Read, mut dst: impl Write, limit: usize) -> io::Result<Option<Vec<u8>>> {
    let mut captured = Some(Vec::new());
    let mut buf = [0; 8192];
    loop {
        let n = match src.read(&mut buf) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            other => other?,
        };
        if n == 0 {
            return Ok(captured);
        }
        dst.write_all(&buf[..n])?;
        dst.flush()?;
        if let Some(v) = &mut captured {
            if v.len() + n <= limit {
                v.extend_from_slice(&buf[..n]);
            } else {
                captured = None;
            }
        }
    }
}

// prctl is variadic: every argument after the operation is an unsigned
// machine word, including unused zeroes. Only async-signal-safe work here.
fn bind_child_lifetime(child: &mut Command) {
    let parent = std::process::id();
    let zero: libc::c_ulong = 0;
    unsafe {
        child.pre_exec(move || {
            if libc::prctl(
                libc::PR_SET_PDEATHSIG,
                libc::SIGKILL as libc::c_ulong,
                zero,
                zero,
                zero,
            ) != 0
            {
                return Err(io::Error::last_os_error());
            }
            if libc::getppid() as u32 != parent {
                libc::_exit(1);
            }
            Ok(())
        });
    }
}

/// The sealed fixture's only Cargo launcher. No free-form Cargo arguments or
/// inherited jobserver; hold the provisioned private target for the whole run.
pub(super) fn serial_cargo(raw: &[OsString]) -> anyhow::Result<ExitCode> {
    use anyhow::ensure;
    use std::{
        fs,
        os::{fd::AsRawFd, unix::fs::MetadataExt},
        path::Path,
    };
    let [op] = raw else {
        anyhow::bail!("expected one operation")
    };
    ensure!(
        matches!(op.to_str(), Some("build" | "test")),
        "unsupported operation"
    );
    let pin = identity::sealed_sdk()?;
    let target = Path::new("/target");
    let lease = fs::File::open(target)?;
    let m = lease.metadata()?;
    ensure!(
        target.canonicalize()? == target
            && m.is_dir()
            && m.uid() == unsafe { libc::geteuid() }
            && m.mode() & 0o7777 == 0o700,
        "private target required"
    );
    ensure!(
        unsafe { libc::flock(lease.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0,
        "target lease unavailable"
    );
    let mut cargo = Command::new(identity::CARGO);
    cargo
        .env_clear()
        .current_dir("/src")
        .envs([
            ("PATH", "/opt/rust/bin:/usr/bin:/bin"),
            ("HOME", "/tmp/home"),
            ("CARGO_HOME", "/tmp/cargo"),
            ("CARGO_TARGET_DIR", "/target"),
            ("CARGO_BUILD_JOBS", "1"),
            ("RUSTC", identity::RUSTC),
            ("RUSTC_WRAPPER", identity::WRAPPER),
            ("KIRI_NATIVE_CACHE", identity::CACHE),
            ("KIRI_NATIVE_SDK_SHA256", pin.as_str()),
        ])
        .arg(op)
        .args([
            "--jobs=1",
            "--locked",
            "--offline",
            "--message-format=json",
            "-p",
            "app",
            "--bin",
            "app",
        ]);
    bind_child_lifetime(&mut cargo);
    Ok(status(cargo.status()?))
}

pub(super) fn attempt(next: &OsStr, raw: &[OsString]) -> Option<ExitCode> {
    if next != OsStr::new(identity::RUSTC) {
        return None;
    }
    let args = raw
        .iter()
        .map(|s| Some(s.to_str()?.to_owned()))
        .collect::<Option<Vec<_>>>()?;
    let call = shape::call(&args)?;
    let key = identity::identify(&args, &call).ok()?;
    let db = disk::Remote::private(PathBuf::from(identity::CACHE), true).ok()?;
    let rt = tokio::runtime::Builder::new_current_thread().build().ok()?;
    if let Ok(Some(stderr)) = rt.block_on(store::restore(&db, &key, &call)) {
        if io::stderr().lock().write_all(&stderr).is_err() {
            return Some(ExitCode::FAILURE);
        }
        let _ = store::note("last-hit", &key);
        return Some(ExitCode::SUCCESS);
    }
    // Never rerun the real compiler after it has started. Cache I/O failures
    // (including publication races and corrupt pre-existing objects) cannot
    // turn its success into a compiler failure or replay stale diagnostics.
    let mut compiler = Command::new(next);
    compiler
        .args(raw)
        .stdin(Stdio::inherit())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    bind_child_lifetime(&mut compiler);
    let mut child = compiler.spawn().ok()?;
    let _ = store::note("last-compile", &key);
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let (silent, diag) = std::thread::scope(|s| {
        let thread = s.spawn(move || relay(stdout, io::stdout().lock(), 0));
        let diag = relay(stderr, io::stderr().lock(), store::DIAG_LIMIT);
        (thread.join().expect("stdout relay"), diag)
    });
    let Ok(result) = child.wait() else {
        return Some(ExitCode::FAILURE);
    };
    if !result.success() {
        return Some(status(result));
    }
    match (silent, diag) {
        (Ok(Some(_)), Ok(Some(stderr))) => {
            let _ = rt.block_on(store::publish(&db, &key, &call, &stderr));
        }
        (Err(_), _) | (_, Err(_)) => return Some(ExitCode::FAILURE),
        _ => (),
    }
    Some(ExitCode::SUCCESS)
}
