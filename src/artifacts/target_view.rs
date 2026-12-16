//! Linux, trusted same-authority native qualification only. The session, not a reply,
//! owns the target mount through process-group quiescence. No mount/issuer discovery.
use super::{ConsumerBound, Declaration, Installed, Space, VerifiedGeneration};
use crate::Blob;
use anyhow::{bail, ensure, Context, Result};
use std::{
    fs::{self, File},
    io::Read,
    mem,
    os::{
        fd::{AsRawFd, FromRawFd, RawFd},
        unix::{fs::MetadataExt, net::UnixStream, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
struct Runtime {
    daemon: Child,
    channel: UnixStream,
    state: u8,
}
pub struct TargetView {
    root: PathBuf,
    back: tempfile::TempDir,
    session: String,
    offer: Blob,
    slots: Vec<(String, u32)>,
    mount_id: u64,
    rt: Mutex<Runtime>,
}
fn id(path: &Path) -> Result<Option<u64>> {
    let s = fs::read_to_string("/proc/self/mountinfo")?;
    Ok(s.lines()
        .find(|l| l.split_ascii_whitespace().nth(4) == path.to_str() && l.contains(" - fuse."))
        .and_then(|l| l.split_ascii_whitespace().next()?.parse().ok()))
}
fn socketpair() -> Result<(UnixStream, UnixStream)> {
    let mut fds = [-1; 2];
    ensure!(
        unsafe {
            libc::socketpair(
                libc::AF_UNIX,
                libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC,
                0,
                fds.as_mut_ptr(),
            )
        } == 0,
        "cannot open view control channel"
    );
    Ok(unsafe {
        (
            UnixStream::from_raw_fd(fds[0]),
            UnixStream::from_raw_fd(fds[1]),
        )
    })
}
fn send(channel: &UnixStream, b: &[u8], fds: &[RawFd]) -> Result<()> {
    let mut io = libc::iovec {
        iov_base: b.as_ptr() as *mut _,
        iov_len: b.len(),
    };
    let mut msg: libc::msghdr = unsafe { mem::zeroed() };
    msg.msg_iov = &mut io;
    msg.msg_iovlen = 1;
    let mut aligned = [0usize; 32];
    if !fds.is_empty() {
        let len = mem::size_of_val(fds);
        let space = unsafe { libc::CMSG_SPACE(len as _) as usize };
        ensure!(space <= mem::size_of_val(&aligned));
        msg.msg_control = aligned.as_mut_ptr().cast();
        msg.msg_controllen = space;
        unsafe {
            let c = libc::CMSG_FIRSTHDR(&msg);
            (*c).cmsg_level = libc::SOL_SOCKET;
            (*c).cmsg_type = libc::SCM_RIGHTS;
            (*c).cmsg_len = libc::CMSG_LEN(len as _) as usize;
            std::ptr::copy_nonoverlapping(fds.as_ptr(), libc::CMSG_DATA(c).cast(), fds.len());
        }
    }
    ensure!(
        unsafe { libc::sendmsg(channel.as_raw_fd(), &msg, libc::MSG_NOSIGNAL) } == b.len() as isize,
        "lost target-view activation"
    );
    Ok(())
}
impl TargetView {
    /// `root` must already be empty, directly below a root-owned sticky directory; no
    /// writable ancestor may be substituted by a sibling job. `helper` is host-pinned.
    pub fn start(
        root: &Path,
        scratch: &Path,
        helper: &Path,
        pin: &Blob,
        offer: Blob,
        slots: Vec<(String, u32)>,
    ) -> Result<Arc<Self>> {
        offer.validate()?;
        ensure!(
            root.canonicalize()? == root
                && root.read_dir()?.next().is_none()
                && root.metadata()?.uid() == unsafe { libc::geteuid() }
                && root.metadata()?.mode() & 0o077 == 0,
            "unsafe target mountpoint"
        );
        let parent = root.parent().context("mount parent")?;
        let pm = parent.metadata()?;
        ensure!(
            pm.uid() == 0
                && pm.mode() & 0o1000 != 0
                && parent.ancestors().skip(1).all(|p| p
                    .metadata()
                    .is_ok_and(|m| m.uid() == 0 && m.mode() & 0o022 == 0)),
            "target root lacks stable ancestor custody"
        );
        ensure!(
            scratch.canonicalize()? == scratch
                && scratch.metadata()?.mode() & 0o077 == 0
                && id(root)?.is_none()
                && root.to_str().is_some_and(|s| s
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"/_-.".contains(&c))),
            "unexpected existing target mount"
        );
        ensure!((1..=8).contains(&slots.len()));
        let mut names = std::collections::BTreeSet::new();
        for (n, mode) in &slots {
            crate::safe(n)?;
            ensure!(
                n.len() <= 255
                    && !n.contains('/')
                    && names.insert(n)
                    && matches!(*mode, 0o600 | 0o644 | 0o700 | 0o755),
                "invalid reserved slot"
            );
        }
        let exe = File::open(helper)?;
        ensure!(Blob::read(&exe)? == *pin, "wrong projection helper");
        let back = tempfile::Builder::new()
            .prefix(".view-")
            .tempdir_in(scratch)?;
        let ordinary = back.path().join("files");
        fs::create_dir_all(ordinary.join("debug/deps"))?;
        let log = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(back.path().join("opens"))?;
        let (ch, remote) = socketpair()?;
        ch.set_read_timeout(Some(Duration::from_secs(5)))?;
        ch.set_write_timeout(Some(Duration::from_secs(5)))?;
        let mut nonce = [0u8; 16];
        File::open("/dev/urandom")?.read_exact(&mut nonce)?;
        let session = nonce.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let cf = remote.as_raw_fd();
        let lf = log.as_raw_fd();
        let mut c = Command::new(format!("/proc/self/fd/{}", exe.as_raw_fd()));
        c.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .arg(&ordinary)
            .arg(cf.to_string())
            .arg(lf.to_string())
            .arg(root)
            .arg(&session)
            .arg(&offer.hash);
        for (n, m) in &slots {
            c.arg(n).arg(format!("{m:o}"));
        }
        let owner = std::process::id();
        unsafe {
            c.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0
                    || libc::getppid() != owner as i32
                    || libc::fcntl(cf, libc::F_SETFD, 0) < 0
                    || libc::fcntl(lf, libc::F_SETFD, 0) < 0
                {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = c.spawn()?;
        drop(remote);
        let deadline = Instant::now() + Duration::from_secs(5);
        let mount_id = loop {
            if let Some(m) = id(root)? {
                break m;
            }
            if child.try_wait()?.is_some() || Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                bail!("target helper did not mount")
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        Ok(Arc::new(Self {
            root: root.to_owned(),
            back,
            session,
            offer,
            slots,
            mount_id,
            rt: Mutex::new(Runtime {
                daemon: child,
                channel: ch,
                state: 0,
            }),
        }))
    }
    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn occurrence(&self) -> &Blob {
        &self.offer
    }
    fn check(&self, rt: &mut Runtime) -> Result<()> {
        ensure!(
            rt.state != 3
                && rt.daemon.try_wait()?.is_none()
                && id(&self.root)? == Some(self.mount_id),
            "target projection lost"
        );
        let mut p = libc::pollfd {
            fd: rt.channel.as_raw_fd(),
            events: libc::POLLHUP | libc::POLLRDHUP,
            revents: 0,
        };
        let n = unsafe { libc::poll(&mut p, 1, 0) };
        ensure!(n >= 0 && p.revents == 0, "target projection lease revoked");
        Ok(())
    }
    pub(crate) fn revoke(&self) {
        let mut rt = self
            .rt
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        rt.state = 3;
        let _ = rt.channel.shutdown(std::net::Shutdown::Both);
    }
    pub fn live(&self) -> Result<()> {
        self.check(&mut self.rt.lock().unwrap())
    }
    pub(crate) fn frames_allowed(&self, offer: &Blob) -> Result<()> {
        let mut rt = self.rt.lock().unwrap();
        self.check(&mut rt)?;
        ensure!(
            &self.offer == offer && rt.state == 1,
            "stale or uncommitted consumer notice"
        );
        Ok(())
    }
    fn activate(&self, op: u8, record: &Blob, files: &[File]) -> Result<()> {
        let mut rt = self.rt.lock().unwrap();
        self.check(&mut rt)?;
        ensure!(rt.state == 0, "target activation reused");
        rt.state = 3;
        let mut wire = vec![op];
        wire.extend(self.session.as_bytes());
        wire.extend(self.offer.hash.as_bytes());
        wire.extend(record.hash.as_bytes());
        let fd = files.iter().map(AsRawFd::as_raw_fd).collect::<Vec<_>>();
        send(&rt.channel, &wire, &fd)?;
        let mut ack = [0u8; 161];
        ensure!(
            rt.channel.read(&mut ack)? == wire.len(),
            "lost target acknowledgement"
        );
        wire[0] = b'A';
        ensure!(ack.as_slice() == wire, "stale target acknowledgement");
        rt.state = if op == b'C' { 1 } else { 2 };
        self.check(&mut rt)
    }
    pub fn delegate(&self) -> Result<()> {
        self.activate(b'L', &Blob::bytes(b"delegate"), &[])
    }
    pub fn bind(self: &Arc<Self>, offer: &Blob, gen: VerifiedGeneration) -> Result<ConsumerBound> {
        ensure!(offer == &self.offer, "wrong reserved occurrence");
        let members = &gen.record.members;
        ensure!(
            members.len() == self.slots.len(),
            "wrong reserved membership"
        );
        let dir = self.root.join("debug/deps");
        let mut fds = vec![];
        for (m, (name, mode)) in members.iter().zip(&self.slots) {
            let Declaration {
                space,
                name: n,
                mode: mm,
                ..
            } = &m.declaration;
            ensure!(
                space == &Space::Output
                    && name == n
                    && mode == mm
                    && !dir.join(name).try_exists()?,
                "wrong or occupied reserved slot"
            );
            let (f, b) = super::image::sealed_copy(File::open(gen.stage.path().join(name))?)?;
            ensure!(b == m.contents, "changed staged output");
            fds.push(f);
        }
        self.activate(b'C', &gen.pin, &fds)?;
        for m in members {
            let f = File::open(dir.join(&m.declaration.name))?;
            let md = f.metadata()?;
            ensure!(
                md.is_file()
                    && md.mode() & 0o7777 == m.declaration.mode
                    && md.len() == m.contents.size
                    && Blob::read(f)? == m.contents,
                "consumer-visible generation does not match"
            );
        }
        self.frames_allowed(offer)?;
        Ok(ConsumerBound {
            installed: Installed {
                frames: gen.record.frames,
                pin: gen.pin,
            },
            occurrence: offer.clone(),
            lease: Arc::clone(self),
        })
    }
    pub fn observed_opens(&self) -> Result<String> {
        Ok(fs::read_to_string(self.back.path().join("opens"))?)
    }
}
impl Drop for TargetView {
    fn drop(&mut self) {
        let rt = self.rt.get_mut().unwrap();
        rt.state = 3;
        let _ = rt.channel.shutdown(std::net::Shutdown::Both);
        if id(&self.root).ok().flatten() == Some(self.mount_id) {
            let _ = Command::new("/usr/bin/fusermount3")
                .args(["-u"])
                .arg(&self.root)
                .status();
        }
        let _ = rt.daemon.kill();
        let _ = rt.daemon.wait();
    }
}

#[cfg(test)]
mod tests;
