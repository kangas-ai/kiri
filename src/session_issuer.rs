//! Parent-owned, trusted-local session capability. Not deserializable and never loaded from
//! a wrapper offer, environment variable or workspace configuration. Unmanaged CLI: None.
use crate::{
    artifacts::{Declaration, Frame, Space},
    session_adapter::{Decision, Offer, Supervised},
    session_store::{Reader, Writer},
    Blob,
};
use anyhow::{ensure, Context, Result};
use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::Arc,
};
#[derive(Clone)]
pub enum Authority {
    Read(Reader),
    Write(Writer),
}
/// This is issued by the host for a completed producer generation and the observed source
/// projection. A directory inventory or matching offer does not prove either one.
pub struct Inputs {
    pub generation: Blob,
    pub sources: Blob,
    pub environment: Blob,
    pub qualification: Blob,
}
/// Only an exclusively owned entire directory can currently be committed by artifacts.
/// `SharedCargoDirectory` preserves local execution; a scratch install is not a consumer bind.
#[derive(Clone)]
pub enum ConsumerBinding {
    Projection(Arc<crate::artifacts::TargetView>),
    ExclusiveDirectory(PathBuf),
    SharedCargoDirectory,
}
pub struct Selection {
    pub offer: Blob,
    pub tool: Blob,
    pub cwd: PathBuf,
    pub args: Vec<OsString>,
    pub outputs: Vec<(String, u32)>,
    pub binding: ConsumerBinding,
}
#[derive(Default)]
pub struct IssuerCounts {
    pub matched: std::sync::atomic::AtomicU64,
    pub refused_shared: std::sync::atomic::AtomicU64,
}
pub type CargoEvents = Arc<dyn Fn(&serde_json::Value) -> Result<()> + Send + Sync>;
pub struct HostIssuer {
    events: Option<CargoEvents>,
    loader: Option<(PathBuf, PathBuf, Vec<PathBuf>)>,
    counts: Arc<IssuerCounts>,
    selection: Selection,
    authority: Authority,
    scratch: PathBuf,
    inputs: Arc<dyn Fn() -> Result<Option<Inputs>> + Send + Sync>,
    vendor: Option<(PathBuf, Blob, PathBuf)>,
}
impl HostIssuer {
    pub fn scoped(
        selection: Selection,
        authority: Authority,
        scratch: PathBuf,
        inputs: impl Fn() -> Result<Option<Inputs>> + Send + Sync + 'static,
    ) -> Result<Self> {
        selection.offer.validate()?;
        selection.tool.validate()?;
        ensure!(
            selection.cwd.canonicalize()? == selection.cwd
                && scratch.canonicalize()? == scratch
                && scratch.metadata()?.mode() & 0o077 == 0,
            "untrusted session roots"
        );
        ensure!(
            !selection.outputs.is_empty() && selection.outputs.len() <= 512,
            "invalid output roster"
        );
        let mut seen = std::collections::BTreeSet::new();
        for (n, mode) in &selection.outputs {
            crate::safe(n)?;
            ensure!(
                !n.contains('/')
                    && n.len() <= 255
                    && seen.insert(n)
                    && matches!(*mode, 0o600 | 0o644 | 0o700 | 0o755),
                "invalid output slot"
            );
        }
        Ok(Self {
            events: None,
            loader: None,
            counts: Arc::default(),
            selection,
            authority,
            scratch,
            inputs: Arc::new(inputs),
            vendor: None,
        })
    }
    /// Explicit dev host configuration pin. The config never grants a role. Refuse all keys
    /// other than a single pinned directory source replacement, offline=true and positive jobs.
    pub fn counts(&self) -> Arc<IssuerCounts> {
        self.counts.clone()
    }
    pub fn with_vendor(mut self, config: PathBuf, digest: Blob, dir: PathBuf) -> Result<Self> {
        digest.validate()?;
        ensure!(
            config.canonicalize()? == config && dir.canonicalize()? == dir,
            "uncanonical vendor policy"
        );
        self.vendor = Some((config, digest, dir));
        Ok(self)
    }
    pub fn permits_vendor(&self, config: &Path) -> Result<bool> {
        let Some((expected, id, dir)) = &self.vendor else {
            return Ok(false);
        };
        if config != expected {
            return Ok(false);
        }
        let m = config.symlink_metadata()?;
        ensure!(
            m.is_file() && m.len() <= 65536 && config.canonicalize()? == config,
            "invalid pinned Cargo config"
        );
        let bytes = fs::read(config)?;
        ensure!(Blob::bytes(&bytes) == *id, "pinned Cargo config changed");
        let v: toml::Value = toml::from_str(std::str::from_utf8(&bytes)?)?;
        let tab = v.as_table().context("Cargo config table")?;
        ensure!(
            tab.keys()
                .all(|k| matches!(k.as_str(), "source" | "net" | "build")),
            "unsupported Cargo config"
        );
        let src = tab
            .get("source")
            .and_then(toml::Value::as_table)
            .context("no source policy")?;
        let default = src
            .get("crates-io")
            .and_then(toml::Value::as_table)
            .context("no registry source")?;
        let alias = default
            .get("replace-with")
            .and_then(toml::Value::as_str)
            .context("no registry alias")?;
        let alt = src
            .get(alias)
            .and_then(toml::Value::as_table)
            .context("no replacement source")?;
        ensure!(
            src.len() == 2
                && alias != "crates-io"
                && default.len() == 1
                && alt.len() == 1
                && alt
                    .get("directory")
                    .and_then(toml::Value::as_str)
                    .map(Path::new)
                    == Some(dir),
            "unexpected source mapping"
        );
        if let Some(net) = tab.get("net") {
            ensure!(
                net.as_table().is_some_and(|t| t.len() == 1
                    && t.get("offline").and_then(toml::Value::as_bool) == Some(true)),
                "unsupported net configuration"
            );
        }
        if let Some(build) = tab.get("build") {
            ensure!(
                build.as_table().is_some_and(|t| t.len() == 1
                    && t.get("jobs")
                        .and_then(toml::Value::as_integer)
                        .is_some_and(|v| (1..=4096).contains(&v))),
                "unsupported build configuration"
            );
        }
        Ok(true)
    }
    pub fn with_cargo_events(mut self, sink: CargoEvents) -> Self {
        self.events = Some(sink);
        self
    }
    pub(crate) fn events(&self) -> Option<CargoEvents> {
        self.events.clone()
    }
    pub fn with_loader(
        mut self,
        sealed: PathBuf,
        toolchain: PathBuf,
        ordered: Vec<PathBuf>,
    ) -> Self {
        self.loader = Some((sealed, toolchain, ordered));
        self
    }
    pub fn projection(&self) -> Option<Arc<crate::artifacts::TargetView>> {
        match &self.selection.binding {
            ConsumerBinding::Projection(v) => Some(v.clone()),
            _ => None,
        }
    }
    fn projected(
        &self,
        offer: &Offer,
        view: &Arc<crate::artifacts::TargetView>,
    ) -> Result<Decision> {
        use crate::artifacts::Stream;
        use std::os::unix::fs::PermissionsExt;
        let s = &self.selection;
        let logical = view.root().join("debug/deps");
        let stage = self.scratch.join("compiler-out");
        let outdir = |argv: &[OsString]| -> Result<PathBuf> {
            let dirs = argv
                .windows(2)
                .filter(|a| a[0] == "--out-dir")
                .map(|a| PathBuf::from(&a[1]))
                .collect::<Vec<_>>();
            ensure!(dirs.len() == 1, "ambiguous output directory");
            Ok(dirs[0].clone())
        };
        ensure!(
            outdir(&offer.args)? == logical
                && outdir(&s.args)? == stage
                && &s.offer == view.occurrence(),
            "projection does not cover this occurrence"
        );
        view.live()?;
        let Some(inp) = (self.inputs)()? else {
            view.delegate()?;
            return Ok(Decision::Local);
        };
        for p in [
            &inp.generation,
            &inp.sources,
            &inp.environment,
            &inp.qualification,
        ] {
            p.validate()?;
        }
        let mut normalized = s.args.clone();
        for n in 1..normalized.len() {
            if normalized[n - 1] == "--out-dir" {
                normalized[n] = OsString::from("<private-output-generation>");
            }
        }
        let action = Blob::of(&(
            "native-projected-compiler/1",
            &s.offer,
            &s.tool,
            &normalized,
            &s.cwd,
            &inp.generation,
            &inp.sources,
            &inp.environment,
            &inp.qualification,
            &s.outputs,
            &self.loader,
        ))?;
        let slots: Vec<_> = s
            .outputs
            .iter()
            .map(|(n, m)| Declaration {
                producer: action.clone(),
                space: Space::Output,
                name: n.clone(),
                mode: *m,
            })
            .collect();
        match &self.authority {
            Authority::Read(reader) => match reader.restore(&self.scratch, &action, &slots)? {
                Some(g) => Ok(Decision::Installed(view.bind(&s.offer, g)?)),
                None => {
                    view.delegate()?;
                    Ok(Decision::Local)
                }
            },
            Authority::Write(writer) => {
                let writer = writer.clone();
                let owner = view.clone();
                let offer = s.offer.clone();
                let scratch = self.scratch.clone();
                fs::create_dir(&stage)?;
                let grant = Supervised::new_projected(
                    s.offer.clone(),
                    s.tool.clone(),
                    s.args.clone(),
                    move |frames| {
                        let set = fs::read_dir(&stage)?
                            .map(|e| e.map(|e| e.file_name()))
                            .collect::<io::Result<std::collections::BTreeSet<_>>>()?;
                        ensure!(
                            set == slots.iter().map(|s| OsString::from(&s.name)).collect(),
                            "incomplete staged compiler products"
                        );
                        let mut raw = Vec::new();
                        for f in frames {
                            ensure!(f.stream == Stream::Stderr, "unexpected compiler stdout");
                            raw.extend(f.bytes);
                        }
                        let text = std::str::from_utf8(&raw)?;
                        let mut seen = std::collections::BTreeSet::new();
                        let mut approved = Vec::new();
                        for line in text.split_inclusive('\n') {
                            let j: serde_json::Value = serde_json::from_str(line)?;
                            ensure!(
                                j["$message_type"] == "artifact" && line.ends_with('\n'),
                                "unqualified compiler frame"
                            );
                            let path =
                                Path::new(j["artifact"].as_str().context("missing artifact")?);
                            let name = path
                                .file_name()
                                .and_then(|n| n.to_str())
                                .context("artifact name")?;
                            ensure!(
                                path.parent() == Some(&stage)
                                    && slots.iter().any(|d| d.name == name)
                                    && seen.insert(name.to_owned()),
                                "undeclared compiler notification"
                            );
                            let old = serde_json::to_string(path)?;
                            let new = serde_json::to_string(&logical.join(name))?;
                            ensure!(
                                line.matches(&old).count() == 1,
                                "ambiguous artifact location"
                            );
                            approved.push(Frame {
                                stream: Stream::Stderr,
                                bytes: line.replacen(&old, &new, 1).into_bytes(),
                            });
                        }
                        ensure!(seen.len() == slots.len(), "incomplete notifications");
                        let mut files = vec![];
                        for decl in &slots {
                            let f = OpenOptions::new()
                                .read(true)
                                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                                .open(stage.join(&decl.name))?;
                            let f = if decl.name.ends_with(".d") {
                                use std::io::{Read, Seek, Write};
                                let mut b = Vec::new();
                                f.take((4 << 20) + 1).read_to_end(&mut b)?;
                                ensure!(b.len() <= 4 << 20, "oversized dep-info");
                                let input = std::str::from_utf8(&b)?;
                                let mut data = String::new();
                                let mut mapped = std::collections::BTreeSet::new();
                                for l in input.split_inclusive('\n') {
                                    let mut out = None;
                                    for m in &slots {
                                        let old = format!("{}: ", stage.join(&m.name).display());
                                        if let Some(rhs) = l.strip_prefix(&old) {
                                            ensure!(
                                                mapped.insert(&m.name),
                                                "duplicate output rule"
                                            );
                                            out = Some(format!(
                                                "{}: {rhs}",
                                                logical.join(&m.name).display()
                                            ));
                                            break;
                                        }
                                    }
                                    data.push_str(out.as_deref().unwrap_or(l));
                                }
                                ensure!(mapped.len() == slots.len(), "missing output rule");
                                let mut tmp = tempfile::tempfile_in(&scratch)?;
                                tmp.write_all(data.as_bytes())?;
                                tmp.set_permissions(fs::Permissions::from_mode(decl.mode))?;
                                tmp.rewind()?;
                                tmp
                            } else {
                                f
                            };
                            files.push((decl.clone(), f));
                        }
                        let pending = writer.stage(&action, files, approved.clone())?;
                        let g = pending.prepare(&scratch, &slots)?;
                        let bound = owner.bind(&offer, g)?;
                        bound.frames_for(&offer)?;
                        Ok((
                            approved,
                            Box::new(move || {
                                pending.admit()?;
                                Ok(())
                            }),
                        ))
                    },
                )?;
                let grant = if let Some((sealed, tc, roots)) = &self.loader {
                    grant.with_loader_paths(sealed, tc, roots)?
                } else {
                    grant
                };
                Ok(Decision::Supervised(grant))
            }
        }
    }
    pub fn decide(&self, offer: &Offer) -> Result<Decision> {
        let s = &self.selection;
        if offer.command_pin()? != s.offer {
            return Ok(Decision::Local);
        };
        self.counts
            .matched
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        ensure!(
            Path::new(&offer.cwd) == s.cwd
                && Path::new(&offer.tool).is_absolute()
                && Blob::read(File::open(&offer.tool)?)? == s.tool,
            "selected compiler changed"
        );
        if let ConsumerBinding::Projection(v) = &s.binding {
            return self.projected(offer, v);
        }
        let ConsumerBinding::ExclusiveDirectory(dest) = &s.binding else {
            self.counts
                .refused_shared
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return Ok(Decision::Local);
        };
        ensure!(
            dest.parent() == Some(self.scratch.as_path()),
            "output binding not owned by session"
        );
        let effective: Vec<_> = s
            .args
            .windows(2)
            .filter(|v| v[0] == "--out-dir")
            .map(|v| Path::new(&v[1]))
            .collect();
        ensure!(
            effective == [dest.as_path()],
            "effective compiler directory mismatch"
        );
        let outdirs: Vec<_> = offer
            .args
            .windows(2)
            .filter(|v| v[0] == "--out-dir")
            .map(|v| Path::new(&v[1]))
            .collect();
        ensure!(
            outdirs == [dest.as_path()]
                && dest.parent().context("no output parent")?.canonicalize()?
                    == dest.parent().unwrap(),
            "not the selected consumer directory"
        );
        let Some(inp) = (self.inputs)()? else {
            return Ok(Decision::Local);
        };
        for b in [
            &inp.generation,
            &inp.sources,
            &inp.environment,
            &inp.qualification,
        ] {
            b.validate()?;
        }
        let action = Blob::of(&(
            "native-qualified-tool/1",
            &s.offer,
            &s.tool,
            &s.args,
            &s.cwd,
            &inp.generation,
            &inp.sources,
            &inp.environment,
            &inp.qualification,
            &s.outputs,
        ))?;
        let slots: Vec<_> = s
            .outputs
            .iter()
            .map(|(n, m)| Declaration {
                producer: action.clone(),
                space: Space::Output,
                name: n.clone(),
                mode: *m,
            })
            .collect();
        match &self.authority {
            Authority::Read(reader) => match reader.restore(&self.scratch, &action, &slots)? {
                Some(_verified) => anyhow::bail!("verified output has no consumer binding issuer"),
                None => Ok(Decision::Local),
            },
            Authority::Write(writer) => {
                let writer = writer.clone();
                let owned = dest.clone();
                ensure!(
                    !owned.try_exists()?,
                    "writer output generation already present"
                );
                fs::create_dir(&owned)?;
                let grant = Supervised::new(
                    s.offer.clone(),
                    s.tool.clone(),
                    s.args.clone(),
                    move |frames: Vec<Frame>| {
                        let names = fs::read_dir(&owned)?
                            .map(|e| e.map(|x| x.file_name()))
                            .collect::<io::Result<std::collections::BTreeSet<_>>>()?;
                        ensure!(
                            names == slots.iter().map(|d| OsString::from(&d.name)).collect(),
                            "incomplete or undeclared compiler output"
                        );
                        let mut files = vec![];
                        for decl in slots {
                            let f = OpenOptions::new()
                                .read(true)
                                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                                .open(owned.join(&decl.name))?;
                            files.push((decl, f));
                        }
                        let pending = writer.stage(&action, files, frames)?;
                        Ok(Box::new(move || {
                            pending.admit()?;
                            Ok(())
                        }))
                    },
                )?;
                Ok(Decision::Supervised(grant))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    #[test]
    fn a_hint_does_not_authorize_another_occurrence_or_a_shared_target() -> Result<()> {
        let root = tempfile::tempdir()?;
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700))?;
        let exe = std::env::current_exe()?.canonicalize()?;
        let offer = Offer {
            tool: exe.clone().into_os_string(),
            cwd: root.path().as_os_str().to_owned(),
            args: vec!["--version".into()],
        };
        let issuer = HostIssuer::scoped(
            Selection {
                offer: offer.command_pin()?,
                tool: Blob::read(File::open(&exe)?)?,
                cwd: root.path().to_owned(),
                args: offer.args.clone(),
                outputs: vec![("libsafe.rmeta".into(), 0o600)],
                binding: ConsumerBinding::SharedCargoDirectory,
            },
            Authority::Write(Writer::private(root.path())?),
            root.path().to_owned(),
            || anyhow::bail!("must not stage an unbound output"),
        )?;
        let counts = issuer.counts();
        let wrong = Offer {
            tool: offer.tool.clone(),
            cwd: offer.cwd.clone(),
            args: vec!["-vV".into()],
        };
        assert!(matches!(issuer.decide(&wrong)?, Decision::Local));
        assert_eq!(counts.matched.load(std::sync::atomic::Ordering::Relaxed), 0);
        assert!(matches!(issuer.decide(&offer)?, Decision::Local));
        assert_eq!(
            counts
                .refused_shared
                .load(std::sync::atomic::Ordering::Relaxed),
            1
        );
        assert_eq!(root.path().read_dir()?.count(), 0);
        Ok(())
    }
}
