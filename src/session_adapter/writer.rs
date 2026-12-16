//! Selected native Linux writer. The session trusts its own wrapper image as a
//! wait-status observer, not arbitrary clients of the same-user socket. No host
//! daemon executes wrapper-supplied argv or accepts a workload-supplied FD.
use super::{recv, send, Offer, Reply, MAX_REPLY};
use crate::{
    artifacts::{Frame, Stream},
    Blob,
};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsString,
    fs::{self, File},
    io::{Read, Seek, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::MetadataExt,
            net::UnixStream,
            process::{CommandExt, ExitStatusExt},
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Condvar, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

pub type PendingPublication = Box<dyn FnOnce() -> Result<()> + Send>;
type Prepare = Box<dyn FnOnce(Vec<Frame>) -> Result<(Vec<Frame>, PendingPublication)> + Send>;
pub struct Supervised {
    expected: Blob,
    tool: Blob,
    args: Vec<OsString>,
    prepare: Prepare,
    loader: Option<LoaderPaths>,
}
/// A scoped projection into LD_LIBRARY_PATH only. The issuer independently
/// authenticates the immutable generation and toolchain, includes the ordered
/// roots in the action, and holds both through execution. Lexical validation
/// here is not a substitute for that custody or a generic sandbox guarantee.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LoaderPaths {
    sealed: PathBuf,
    toolchain: PathBuf,
    ordered: Vec<PathBuf>,
}
impl LoaderPaths {
    fn directory(p: &Path) -> Result<()> {
        use std::os::unix::ffi::OsStrExt;
        let raw = p.as_os_str().as_bytes();
        ensure!(
            p.is_absolute()
                && p.parent().is_some()
                && raw.len() <= 4096
                && !raw
                    .iter()
                    .any(|b| b.is_ascii_control() || matches!(b, b':' | b';' | b'$')),
            "invalid loader directory"
        );
        ensure!(
            p.is_dir() && p.canonicalize()?.as_os_str() == p.as_os_str(),
            "noncanonical loader directory"
        );
        Ok(())
    }
    fn value(&self) -> Result<OsString> {
        Self::directory(&self.sealed)?;
        Self::directory(&self.toolchain)?;
        ensure!(
            !self.sealed.starts_with(&self.toolchain) && !self.toolchain.starts_with(&self.sealed),
            "overlapping loader roots"
        );
        ensure!(
            (1..=16).contains(&self.ordered.len()),
            "invalid loader path count"
        );
        let mut seen = std::collections::BTreeSet::new();
        for p in &self.ordered {
            Self::directory(p)?;
            ensure!(seen.insert(p), "duplicate loader slot");
            let triple_lib = p
                .strip_prefix(self.toolchain.join("lib/rustlib"))
                .ok()
                .and_then(|r| r.to_str())
                .is_some_and(|r| {
                    r.strip_suffix("/lib").is_some_and(|t| {
                        !t.is_empty()
                            && t.bytes().all(|c| {
                                c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.')
                            })
                    })
                });
            ensure!(
                p == &self.sealed.join("deps")
                    || p == &self.sealed.join("native")
                    || p == &self.toolchain.join("lib")
                    || triple_lib,
                "unqualified loader directory"
            );
        }
        Ok(std::env::join_paths(&self.ordered)?)
    }
}
impl Supervised {
    pub fn with_loader_paths(
        mut self,
        sealed_root: &Path,
        toolchain_root: &Path,
        ordered_roots: &[PathBuf],
    ) -> Result<Self> {
        let loader = LoaderPaths {
            sealed: sealed_root.to_owned(),
            toolchain: toolchain_root.to_owned(),
            ordered: ordered_roots.to_vec(),
        };
        loader.value()?;
        self.loader = Some(loader);
        Ok(self)
    }
    /// All pins, effective operands and output reservations are supplied by the
    /// trusted qualification owner, never derived from an arbitrary offered path.
    /// `prepare` validates/stages closed products in private storage. Only the
    /// returned commit closure may expose the result to readers.
    pub fn new(
        expected_offer_pin: Blob,
        pinned_tool: Blob,
        compiler_args: Vec<OsString>,
        prepare: impl FnOnce(Vec<Frame>) -> Result<PendingPublication> + Send + 'static,
    ) -> Result<Self> {
        Self::new_projected(
            expected_offer_pin,
            pinned_tool,
            compiler_args,
            move |frames| {
                let commit = prepare(frames.clone())?;
                Ok((frames, commit))
            },
        )
    }
    /// A projected producer must activate *all* verified original Cargo slots
    /// before returning the ordered stream with its artifact paths mapped.
    /// These frames, never the private staging notifications, go back to Cargo.
    pub fn new_projected(
        expected_offer_pin: Blob,
        pinned_tool: Blob,
        compiler_args: Vec<OsString>,
        prepare: impl FnOnce(Vec<Frame>) -> Result<(Vec<Frame>, PendingPublication)> + Send + 'static,
    ) -> Result<Self> {
        expected_offer_pin.validate()?;
        pinned_tool.validate()?;
        Ok(Self {
            expected: expected_offer_pin,
            tool: pinned_tool,
            args: compiler_args,
            prepare: Box::new(prepare),
            loader: None,
        })
    }
}
#[derive(Serialize, Deserialize)]
pub(super) struct Grant {
    loader: Option<LoaderPaths>,
    tool: Blob,
    args: Vec<OsString>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Completed {
    frames: Vec<Frame>,
}
#[derive(Default)]
pub(super) struct WriterState {
    cargo: Mutex<Option<u32>>,
    bound: Condvar,
    pending: Mutex<Option<PendingPublication>>,
    claimed: AtomicBool,
    poisoned: AtomicBool,
}
impl WriterState {
    pub(super) fn bind(&self, pid: u32) -> Result<()> {
        ensure!(pid > 1 && pid <= i32::MAX as u32);
        let mut c = self.cargo.lock().unwrap();
        ensure!(c.is_none(), "Cargo already bound");
        *c = Some(pid);
        self.bound.notify_all();
        Ok(())
    }
    fn peer(&self, s: &UnixStream, wrapper: &Path) -> Result<()> {
        let pid = {
            let (c, _) = self
                .bound
                .wait_timeout_while(self.cargo.lock().unwrap(), Duration::from_secs(2), |x| {
                    x.is_none()
                })
                .unwrap();
            c.context("Cargo not bound")?
        };
        let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
        let mut len = std::mem::size_of_val(&cred) as libc::socklen_t;
        // SAFETY: getsockopt receives the exact writable ucred allocation.
        ensure!(
            unsafe {
                libc::getsockopt(
                    s.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_PEERCRED,
                    (&mut cred as *mut libc::ucred).cast(),
                    &mut len,
                )
            } == 0
                && cred.uid == unsafe { libc::geteuid() }
                && cred.pid > 1,
            "wrong session peer"
        );
        let base = PathBuf::from(format!("/proc/{}", cred.pid));
        let exe = fs::metadata(base.join("exe"))?;
        let pin = fs::metadata(wrapper)?;
        ensure!(
            (exe.dev(), exe.ino()) == (pin.dev(), pin.ino()),
            "untrusted compiler observer"
        );
        let status = fs::read_to_string(base.join("status"))?;
        ensure!(
            status
                .lines()
                .find_map(|s| s.strip_prefix("PPid:"))
                .and_then(|v| v.trim().parse::<u32>().ok())
                == Some(pid),
            "not launched by bound Cargo"
        );
        Ok(())
    }
    pub(super) fn serve(
        &self,
        s: &mut UnixStream,
        wrapper: &Path,
        offer: &Offer,
        plan: Supervised,
        stop: &AtomicBool,
    ) -> Result<()> {
        self.peer(s, wrapper)?;
        ensure!(offer.command_pin()? == plan.expected, "occurrence mismatch");
        ensure!(
            !self.claimed.swap(true, Ordering::AcqRel),
            "supervised occurrence already consumed"
        );
        let run = (|| -> Result<()> {
            send(
                s,
                &Reply::Supervised(Grant {
                    tool: plan.tool,
                    args: plan.args,
                    loader: plan.loader,
                }),
                MAX_REPLY,
            )?;
            // A compiler may take minutes. Detect revocation/disconnect without treating
            // silence as successful completion or waiting forever during session Drop.
            let start = Instant::now();
            loop {
                ensure!(
                    !stop.load(Ordering::Acquire) && start.elapsed() < Duration::from_secs(3600),
                    "supervised request cancelled"
                );
                let mut p = libc::pollfd {
                    fd: s.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                let n = unsafe { libc::poll(&mut p, 1, 100) };
                if n > 0 {
                    break;
                }
                if n < 0 {
                    let e = std::io::Error::last_os_error();
                    if e.kind() != std::io::ErrorKind::Interrupted {
                        return Err(e.into());
                    }
                }
            }
            let result: Completed = recv(s, MAX_REPLY)?;
            ensure!(
                result.frames.len() <= 4096
                    && result.frames.iter().map(|f| f.bytes.len()).sum::<usize>() <= 1 << 20,
                "compiler protocol too large"
            );
            self.peer(s, wrapper)?;
            let (approved, commit) = (plan.prepare)(result.frames)?;
            ensure!(
                approved.len() <= 4096
                    && approved.iter().map(|f| f.bytes.len()).sum::<usize>() <= 1 << 20,
                "mapped compiler protocol too large"
            );
            ensure!(!stop.load(Ordering::Acquire));
            send(s, &Completed { frames: approved }, MAX_REPLY)?;
            ensure!(recv::<bool>(s, 64)?, "compiler stream not acknowledged");
            ensure!(!stop.load(Ordering::Acquire));
            *self.pending.lock().unwrap() = Some(commit);
            send(s, &true, 64)?;
            Ok(())
        })();
        if run.is_err() {
            self.poisoned.store(true, Ordering::Release);
            self.pending.lock().unwrap().take();
        }
        run
    }
    pub(super) fn finish(&self, success: bool) -> Result<()> {
        let commit = self.pending.lock().unwrap().take();
        if success {
            ensure!(
                !self.poisoned.load(Ordering::Acquire),
                "writer completion lost"
            );
            if let Some(action) = commit {
                action()?
            }
        }
        Ok(())
    }
}
struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn pump(
    mut read: impl Read,
    stderr: bool,
    tx: std::sync::mpsc::SyncSender<std::io::Result<(bool, Vec<u8>)>>,
) {
    let mut buf = [0; 8192];
    loop {
        match read.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if tx.send(Ok((stderr, buf[..n].to_vec()))).is_err() {
                    break;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                let _ = tx.send(Err(e));
                break;
            }
        }
    }
}
pub(super) fn execute(mut conn: UnixStream, offer: Offer, grant: Grant) -> Result<()> {
    let tool = Path::new(&offer.tool);
    ensure!(tool.is_absolute(), "supervised compiler must be absolute");
    let pinned = File::open(tool)?;
    ensure!(
        Blob::read(&pinned)? == grant.tool,
        "supervised compiler changed"
    );
    let me = fs::metadata(std::env::current_exe()?)?;
    let exe = pinned.metadata()?;
    ensure!(
        (me.dev(), me.ino()) != (exe.dev(), exe.ino()),
        "recursive compiler wrapper"
    );
    let owner = std::process::id();
    let mut cmd = Command::new(format!("/proc/self/fd/{}", pinned.as_raw_fd()));
    if let Some(loader) = grant.loader {
        use std::os::unix::ffi::OsStrExt;
        ensure!(
            !std::env::vars_os().any(
                |(k, _)| k.as_os_str().as_bytes().starts_with(b"LD_") && k != "LD_LIBRARY_PATH"
            ),
            "unqualified dynamic loader override"
        );
        cmd.env("LD_LIBRARY_PATH", loader.value()?);
    }
    cmd.arg0(&offer.tool)
        .args(grant.args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: async-signal-safe syscalls only; prevent an orphaned compiler on
    // wrapper death, including the race where its parent died before prctl.
    unsafe {
        cmd.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::getppid() != owner as i32 {
                return Err(std::io::Error::from_raw_os_error(libc::ECANCELED));
            }
            Ok(())
        });
    }
    let mut child = ChildGuard(cmd.spawn()?);
    let out = child.0.stdout.take().unwrap();
    let err = child.0.stderr.take().unwrap();
    let (tx, rx) = std::sync::mpsc::sync_channel(4);
    let mut frames = vec![];
    let mut total = 0;
    let mut oversized = false;
    let mut spill: Option<File> = None;
    thread::scope(|scope| -> Result<()> {
        let tx2 = tx.clone();
        scope.spawn(move || pump(out, false, tx));
        scope.spawn(move || pump(err, true, tx2));
        for row in rx {
            let (stderr, bytes) = row?;
            let stream = if stderr {
                Stream::Stderr
            } else {
                Stream::Stdout
            };
            total += bytes.len();
            if total > 1 << 20 || frames.len() >= 4096 || oversized {
                oversized = true;
                let file = match &mut spill {
                    Some(f) => f,
                    None => spill.insert(tempfile::tempfile()?),
                };
                file.write_all(&[u8::from(stderr)])?;
                file.write_all(&(bytes.len() as u32).to_be_bytes())?;
                file.write_all(&bytes)?;
            } else {
                frames.push(Frame { stream, bytes });
            }
        }
        Ok(())
    })?;
    let status = child.0.wait()?;
    if !status.success() {
        emit(frames)?;
        if let Some(mut file) = spill {
            file.rewind()?;
            let mut tag = [0; 1];
            while file.read(&mut tag)? != 0 {
                let mut n = [0; 4];
                file.read_exact(&mut n)?;
                let mut bytes = vec![0; u32::from_be_bytes(n) as usize];
                file.read_exact(&mut bytes)?;
                emit(vec![Frame {
                    stream: if tag[0] == 1 {
                        Stream::Stderr
                    } else {
                        Stream::Stdout
                    },
                    bytes,
                }])?;
            }
        }
        exit_status(status)
    }
    ensure!(!oversized, "compiler protocol too large to publish");
    send(&mut conn, &Completed { frames }, MAX_REPLY)?;
    let approved: Completed = recv(&mut conn, MAX_REPLY)?;
    emit(approved.frames)?;
    send(&mut conn, &true, 64)?;
    ensure!(recv::<bool>(&mut conn, 64)?, "completion rejected");
    Ok(())
}
fn emit(frames: Vec<Frame>) -> Result<()> {
    super::replay(
        frames
            .into_iter()
            .map(|f| (matches!(f.stream, Stream::Stderr), f.bytes))
            .collect(),
    )
}
fn exit_status(status: ExitStatus) -> ! {
    if let Some(sig) = status.signal() {
        unsafe {
            libc::signal(sig, libc::SIG_DFL);
            libc::raise(sig);
        }
    }
    std::process::exit(status.code().unwrap_or(1))
}
