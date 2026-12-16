//! Stock Cargo tool requests in a **trusted local, same-authority** session.
//! This socket is not an issuer for an untrusted build: Cargo children share
//! the runner UID. Never put writer credentials or an arbitrary file/command
//! service behind it. An offer is a hint, not an action identity or provenance.
use anyhow::{anyhow, ensure, Context, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs,
    io::{Read, Write},
    os::unix::{
        fs::{MetadataExt, PermissionsExt},
        net::{UnixListener, UnixStream},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

const SELF_TOOL: &str = "kiri-session-tool-v1";
const ENDPOINT: &str = "KIRI_TOOL_SESSION_V1";
const MAX_OFFER: usize = 2 << 20;
const MAX_REPLY: usize = 8 << 20;
const MAX_CLIENTS: usize = 128;

#[derive(Serialize, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Offer {
    pub tool: OsString,
    pub cwd: OsString,
    pub args: Vec<OsString>,
}

#[cfg(target_os = "linux")]
mod writer;
#[cfg(target_os = "linux")]
pub use writer::{PendingPublication, Supervised};
impl Offer {
    pub fn command_pin(&self) -> Result<crate::Blob> {
        crate::Blob::of(&("kiri/compiler-offer/1", &self.tool, &self.args, &self.cwd))
    }
}

/// The handler owns policy and input qualification. `Local` explicitly
/// authorizes delegation, never recovery from a corrupt hit. On a hit it must
/// already have bound the installed generation at the actual consumer's slots.
/// No component should manufacture Cargo fingerprints or a test verdict here.
pub enum Decision {
    #[cfg(target_os = "linux")]
    Supervised(Supervised),
    Local,
    #[cfg(target_os = "linux")]
    Installed(crate::artifacts::ConsumerBound),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
enum Reply {
    #[cfg(target_os = "linux")]
    Supervised(writer::Grant),
    Local,
    Installed(Vec<(bool, Vec<u8>)>), // true = stderr, false = stdout
    Refused,
}

type Lookup = dyn Fn(&Offer) -> Result<Decision> + Send + Sync;

fn send<T: Serialize>(s: &mut UnixStream, item: &T, max: usize) -> Result<()> {
    let data = serde_json::to_vec(item)?;
    ensure!(data.len() <= max, "session frame too large");
    s.write_all(&(data.len() as u32).to_be_bytes())?;
    s.write_all(&data)?;
    Ok(())
}
fn recv<T: DeserializeOwned>(s: &mut UnixStream, max: usize) -> Result<T> {
    let mut len = [0; 4];
    s.read_exact(&mut len)?;
    let len = u32::from_be_bytes(len) as usize;
    ensure!(len <= max, "session frame too large");
    let mut bytes = vec![0; len];
    s.read_exact(&mut bytes)?;
    Ok(serde_json::from_slice(&bytes)?)
}

fn serve(
    mut s: UnixStream,
    lookup: &Lookup,
    stop: &AtomicBool,
    #[cfg(target_os = "linux")] state: &writer::WriterState,
    #[cfg(target_os = "linux")] wrapper: &Path,
) -> Result<()> {
    // Limit incomplete request lifetimes. Long producer qualification is not a
    // socket read and must itself be bounded by the qualification owner.
    s.set_read_timeout(Some(Duration::from_secs(3)))?;
    s.set_write_timeout(Some(Duration::from_secs(3)))?;
    let offer: Offer = recv(&mut s, MAX_OFFER)?;
    ensure!(
        !offer.tool.is_empty() && Path::new(&offer.cwd).is_absolute(),
        "invalid tool offer"
    );
    ensure!(!stop.load(Ordering::Acquire), "session cancelled");
    let reply = match lookup(&offer) {
        #[cfg(target_os = "linux")]
        Ok(Decision::Supervised(plan)) => return state.serve(&mut s, wrapper, &offer, plan, stop),
        Ok(Decision::Local) => Reply::Local,
        #[cfg(target_os = "linux")]
        Ok(Decision::Installed(verified)) => Reply::Installed(
            verified
                .frames_for(&offer.command_pin()?)?
                .iter()
                .map(|f| {
                    (
                        matches!(f.stream, crate::artifacts::Stream::Stderr),
                        f.bytes.clone(),
                    )
                })
                .collect(),
        ),
        Err(_) => Reply::Refused, // no raw host paths, secrets or diagnostics
    };
    ensure!(!stop.load(Ordering::Acquire), "session cancelled");
    send(&mut s, &reply, MAX_REPLY)
}

/// Owns the listener and all outstanding decisions. Drop or explicit shutdown
/// revokes future offers and joins any in-flight (bounded) handler calls.
pub struct SessionAdapter {
    #[cfg(target_os = "linux")]
    writer: Arc<writer::WriterState>,
    dir: tempfile::TempDir,
    wrapper: PathBuf,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<Result<()>>>,
}

impl SessionAdapter {
    pub fn start(
        wrapper_exe: &Path,
        lookup: impl Fn(&Offer) -> Result<Decision> + Send + Sync + 'static,
    ) -> Result<Self> {
        Self::start_inner(wrapper_exe, false, lookup)
    }

    /// In an ordinary native CLI session Cargo re-enters this release binary
    /// under a private invocation name. No executable is looked up on PATH.
    pub(crate) fn for_current_cli(
        lookup: impl Fn(&Offer) -> Result<Decision> + Send + Sync + 'static,
    ) -> Result<Self> {
        Self::start_inner(&env::current_exe()?, true, lookup)
    }

    fn start_inner(
        wrapper_exe: &Path,
        self_dispatch: bool,
        lookup: impl Fn(&Offer) -> Result<Decision> + Send + Sync + 'static,
    ) -> Result<Self> {
        let wrapper = wrapper_exe.canonicalize()?;
        ensure!(wrapper.is_file(), "missing session adapter");
        let dir = tempfile::Builder::new().prefix("kiri-s-").tempdir()?;
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700))?;
        let wrapper = if self_dispatch {
            let alias = dir.path().canonicalize()?.join(SELF_TOOL);
            std::os::unix::fs::symlink(&wrapper, &alias)?;
            alias
        } else {
            wrapper
        };
        let listener = UnixListener::bind(dir.path().join("tool"))?;
        let stop = Arc::new(AtomicBool::new(false));
        let closing = Arc::clone(&stop);
        #[cfg(target_os = "linux")]
        let writer = Arc::new(writer::WriterState::default());
        #[cfg(target_os = "linux")]
        let service = Arc::clone(&writer);
        #[cfg(target_os = "linux")]
        let image = wrapper.clone();
        let worker = thread::Builder::new()
            .name("kiri-tool-session".into())
            .spawn(move || {
                thread::scope(|scope| {
                    let mut pending: Vec<thread::ScopedJoinHandle<'_, ()>> = Vec::new();
                    for conn in listener.incoming() {
                        let conn = conn?;
                        if closing.load(Ordering::Acquire) {
                            break;
                        }
                        pending.retain(|t| !t.is_finished());
                        if pending.len() >= MAX_CLIENTS {
                            pending
                                .swap_remove(0)
                                .join()
                                .map_err(|_| anyhow!("session handler panicked"))?;
                        }
                        let (handler, cancel) = (&lookup, &closing);
                        #[cfg(target_os = "linux")]
                        let (service, image) = (&service, &image);
                        pending.push(scope.spawn(move || {
                            let _ = serve(
                                conn,
                                handler,
                                cancel,
                                #[cfg(target_os = "linux")]
                                service,
                                #[cfg(target_os = "linux")]
                                image,
                            );
                        }));
                    }
                    Ok(())
                })
            })?;
        Ok(Self {
            #[cfg(target_os = "linux")]
            writer,
            dir,
            wrapper,
            stop,
            worker: Some(worker),
        })
    }

    /// Use only after the caller validates Cargo configuration and enclosing
    /// wrappers. Do not silently override an existing Cargo wrapper chain.
    pub fn configure(&self, cargo: &mut Command) -> Result<()> {
        for k in [
            ENDPOINT,
            "RUSTC_WRAPPER",
            "CARGO_BUILD_RUSTC_WRAPPER",
            "RUSTC_WORKSPACE_WRAPPER",
            "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
        ] {
            let set = cargo
                .get_envs()
                .find(|(key, _)| *key == OsStr::new(k))
                .map(|(_, v)| v.map(OsStr::to_owned))
                .unwrap_or_else(|| env::var_os(k));
            ensure!(
                set.is_none_or(|v| v.is_empty()),
                "nested tool adapter not supported"
            );
        }
        cargo
            .env("RUSTC_WRAPPER", &self.wrapper)
            .env(ENDPOINT, self.dir.path().join("tool"));
        Ok(())
    }

    fn close(&mut self) -> Result<()> {
        if let Some(worker) = self.worker.take() {
            self.stop.store(true, Ordering::Release);
            let _ = UnixStream::connect(self.dir.path().join("tool"));
            worker
                .join()
                .map_err(|_| anyhow!("session broker panicked"))??;
        }
        Ok(())
    }
    #[cfg(target_os = "linux")]
    pub fn bind_cargo(&self, pid: u32) -> Result<()> {
        self.writer.bind(pid)
    }
    #[cfg(target_os = "linux")]
    pub fn finish(mut self, status: std::process::ExitStatus) -> Result<()> {
        self.close()?;
        self.writer.finish(status.success())
    }
    pub fn shutdown(mut self) -> Result<()> {
        self.close()
    }
}
impl Drop for SessionAdapter {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

fn replay(frames: Vec<(bool, Vec<u8>)>) -> Result<()> {
    let mut out = std::io::stdout().lock();
    let mut err = std::io::stderr().lock();
    for (stderr, bytes) in frames {
        let w: &mut dyn Write = if stderr { &mut err } else { &mut out };
        w.write_all(&bytes)?;
        w.flush()?;
    }
    Ok(())
}

/// An ambient endpoint never changes the meaning of an ordinary CLI invocation.
/// Only re-entry under the exact private alias can attempt the existing handshake.
/// This is routing, not authority: the broker still decides every tool offer.
pub(crate) fn self_entry() -> Option<Result<()>> {
    let alias = PathBuf::from(env::args_os().next()?);
    if alias.file_name()? != SELF_TOOL {
        return None;
    }
    Some((|| {
        crate::session::allow_tool_entry()?;
        let parent = alias.parent().context("missing session directory")?;
        let dir = parent.symlink_metadata()?;
        let endpoint = PathBuf::from(env::var_os(ENDPOINT).context("no active tool session")?);
        ensure!(
            alias.is_absolute()
                && dir.is_dir()
                && dir.uid() == unsafe { libc::geteuid() }
                && dir.mode() & 0o777 == 0o700
                && parent.canonicalize()? == parent
                && alias.read_link()? == env::current_exe()?.canonicalize()?
                && env::var_os("RUSTC_WRAPPER").as_deref() == Some(alias.as_os_str())
                && endpoint.file_name() == Some(OsStr::new("tool"))
                && endpoint
                    .parent()
                    .context("missing endpoint directory")?
                    .canonicalize()?
                    == parent,
            "invalid session adapter binding"
        );
        wrapper_entry()
    })())
}

/// Entry point of the distinct package-provided wrapper, *never* selected by
/// an ambient variable on the ordinary `kiri`/`cargo-kiri` front doors.
pub fn wrapper_entry() -> Result<()> {
    let mut args = env::args_os().skip(1);
    let tool = args.next().context("missing compiler")?;
    let args: Vec<_> = args.collect();
    let cwd = env::current_dir()?;
    let endpoint = PathBuf::from(env::var_os(ENDPOINT).context("no active tool session")?);
    ensure!(endpoint.is_absolute(), "invalid tool session");
    let mut conn = UnixStream::connect(endpoint).context("tool session unavailable")?;
    let offer = Offer {
        tool,
        cwd: cwd.into_os_string(),
        args,
    };
    send(&mut conn, &offer, MAX_OFFER)?;
    let reply = recv(&mut conn, MAX_REPLY).context("tool session lost")?;
    match reply {
        #[cfg(target_os = "linux")]
        Reply::Supervised(grant) => writer::execute(conn, offer, grant),
        Reply::Refused => Err(anyhow!("tool session refused request")),
        Reply::Installed(frames) => replay(frames),
        Reply::Local => {
            drop(conn);
            let next = Path::new(&offer.tool);
            let resolved = if next.components().count() > 1 || next.is_absolute() {
                next.to_owned()
            } else {
                env::split_paths(&env::var_os("PATH").unwrap_or_default())
                    .map(|p| p.join(next))
                    .find(|p| {
                        p.metadata()
                            .is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0)
                    })
                    .context("compiler not found")?
            };
            let m = fs::metadata(&resolved)?;
            let me = fs::metadata(env::current_exe()?)?;
            ensure!(
                (m.dev(), m.ino()) != (me.dev(), me.ino()),
                "recursive compiler wrapper"
            );
            // No intermediate process: preserve inherited stdio, signals,
            // jobserver file descriptors, argument ordering and exit status.
            let err = Command::new(resolved)
                .arg0(&offer.tool)
                .args(offer.args)
                .exec();
            Err(err).context("could not execute compiler")
        }
    }
}
