//! A trusted, same-process-group native trial. This is not a process container:
//! workloads that detach into other sessions need a cgroup/namespace supervisor.
//! Keep Cargo's pid unreaped until its group has no live consumers. A numeric
//! pgid must never be signalled after its owner was reaped and the id recycled.
use super::TargetView;
use anyhow::{ensure, Context, Result};
use std::{
    fs, io,
    os::fd::{FromRawFd, OwnedFd},
    path::Path,
    sync::Arc,
    time::Duration,
};
use tokio::io::unix::AsyncFd;

pub(super) struct ProjectionGroup {
    pid: i32,
    lease: Arc<TargetView>,
}
impl ProjectionGroup {
    pub(super) fn new(pid: i32, lease: Arc<TargetView>) -> Self {
        Self { pid, lease }
    }

    /// Poll the pidfd, not Child::wait, to retain the group leader identity.
    pub(super) async fn quiesce(&mut self) -> Result<()> {
        let raw = unsafe { libc::syscall(libc::SYS_pidfd_open, self.pid, 0) };
        if raw < 0 {
            return Err(io::Error::last_os_error().into());
        }
        // SAFETY: sole owner of the valid fd returned above.
        let pidfd = unsafe { OwnedFd::from_raw_fd(raw as i32) };
        // SAFETY: the registration owns this pidfd; nothing closes or replaces it.
        let exit = unsafe { AsyncFd::register(pidfd) }.map_err(io::Error::from)?;
        loop {
            tokio::select! {
                ready = exit.readable() => { drop(ready?); break; },
                _ = tokio::time::sleep(Duration::from_millis(10)) => self.lease.live()?,
            }
        }
        self.lease.live()?;
        ensure!(
            !live_members(self.pid)?,
            "projection consumers remain alive after Cargo"
        );
        // Cargo is terminal, no one in its group can open a slot any longer.
        // The caller can now reap Cargo; never signal this number again.
        self.pid = 0;
        Ok(())
    }
}
impl Drop for ProjectionGroup {
    fn drop(&mut self) {
        if self.pid > 0 {
            self.lease.revoke();
            terminate_and_drain(self.pid);
        }
    }
}
fn terminate_and_drain(pid: i32) {
    // Caller holds the direct child unreaped. Zombies (and dead tasks) cannot
    // access the projection. Never unmount just because SIGKILL was delivered.
    loop {
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
        if matches!(live_members(pid), Ok(false)) {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn state(path: &Path) -> Result<(u8, i32)> {
    // comm is arbitrary bytes; spaces, newlines and ')' are permitted.
    let stat = fs::read(path)?;
    let tail = &stat[stat
        .iter()
        .rposition(|b| *b == b')')
        .context("invalid process stat")?
        + 1..];
    let mut fields = tail.split(|b| *b == b' ').filter(|v| !v.is_empty());
    let kind = fields
        .next()
        .and_then(|v| v.first())
        .context("missing state")?;
    let pg = fields.nth(1).context("missing process group")?;
    Ok((*kind, std::str::from_utf8(pg)?.parse()?))
}
fn live_members(pgid: i32) -> Result<bool> {
    for e in fs::read_dir("/proc")? {
        let e = e?;
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<i32>().ok()) else {
            continue;
        };
        // Ignore inaccessible /proc metadata of unrelated processes. Membership
        // is the workload's dedicated process group, not all jobs on the host.
        if unsafe { libc::getpgid(pid) } != pgid {
            continue;
        }
        match state(&e.path().join("stat")) {
            Ok((s, g)) if g == pgid && !matches!(s, b'Z' | b'X') => return Ok(true),
            Err(e)
                if !e.downcast_ref::<io::Error>().is_some_and(|e| {
                    e.kind() == io::ErrorKind::NotFound || e.raw_os_error() == Some(libc::ESRCH)
                }) =>
            {
                return Err(e)
            }
            _ => (),
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{os::unix::process::CommandExt, process::Command};
    #[test]
    fn draining_exit_keeps_lease_until_same_group_child_is_not_running() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut c = Command::new("/bin/sh")
            .args(["-c", "sleep 30 & echo $! > \"$1\"; exit 0", "sh"])
            .arg(tmp.path().join("pid"))
            .process_group(0)
            .spawn()?;
        let pid = c.id() as i32;
        let start = std::time::Instant::now();
        while state(&Path::new("/proc").join(format!("{pid}/stat")))?.0 != b'Z' {
            ensure!(start.elapsed() < Duration::from_secs(3));
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(live_members(pid)?);
        terminate_and_drain(pid);
        assert!(!live_members(pid)?);
        assert!(c.wait()?.success());
        Ok(())
    }
}
