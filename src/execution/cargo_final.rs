//! A reviewed observation is data, never a command to replay verbatim.
use super::{action, cargo_budget, wire};
use crate::Blob;
use anyhow::{bail, ensure, Context, Result};
use prost::Message;
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

const TARGET: &str = "aarch64-unknown-linux-gnu";
const SOURCE: &str = "nativelink-error/tests/error_tests.rs";
pub(super) const OUTPUT: &str = "error_tests";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Observation {
    argv: Vec<String>,
    sdk_sha256: String,
    target: String,
    source_sha256: String,
    deps: BTreeMap<String, String>,
    roots: Option<Roots>,
    native: Option<BTreeMap<String, String>>,
}

const RING: [&str; 2] = ["ring_core_0_17_14_", "ring_core_0_17_14__test"];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Roots {
    target: String,
    host: String,
    native: String,
}

impl Roots {
    fn validate(&self) -> Result<()> {
        let paths = [&self.target, &self.host, &self.native];
        for (i, p) in paths.iter().enumerate() {
            let rel = p.strip_prefix('/').context("relative reviewed root")?;
            crate::safe(rel)?;
            for q in &paths[..i] {
                ensure!(
                    !Path::new(p).starts_with(q) && !Path::new(q).starts_with(p),
                    "overlapping reviewed roots"
                );
            }
        }
        Ok(())
    }
    fn dependency(&self, path: &str) -> Result<&'static str> {
        if path == self.target {
            Ok("target-deps")
        } else if path == self.host {
            Ok("host-deps")
        } else {
            bail!("unreviewed dependency root")
        }
    }
}

fn ident(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}
fn hash(s: &str) -> Result<()> {
    Blob {
        hash: s.into(),
        size: 0,
    }
    .validate()
}
fn dep_name(s: &str) -> bool {
    ((s.starts_with("lib")
        && (s.ends_with(".rlib") || s.ends_with(".so") || s.ends_with(".rmeta")))
        || s.ends_with(".d"))
        && s.len() <= 255
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
}

const MAX_RING_OBJECT: usize = 16 << 20;
const RING_OBJECT_COUNT: usize = 24;

fn object_name(name: &str) -> bool {
    name.ends_with(".o")
        && name.len() > 2
        && name.len() <= 255
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
}

fn relocatable(body: &[u8]) -> bool {
    body.len() >= 64
        && body.starts_with(b"\x7fELF\x02\x01\x01")
        && body[16..24] == [1, 0, 183, 0, 1, 0, 0, 0]
        && body[52..54] == [64, 0]
}

// Admit the GNU ar member framing used by the Linux SDK, not a linker script,
// thin archive, nested archive, bitcode or shared object renamed to `.a`.
// This checks format/architecture, not provenance or native code safety.
fn static_archive(bytes: &[u8]) -> Result<()> {
    let mut rest = bytes
        .strip_prefix(b"!<arch>\n")
        .context("not a regular archive")?;
    let mut objects = false;
    while !rest.is_empty() {
        let (header, tail) = rest
            .split_at_checked(60)
            .context("truncated archive header")?;
        ensure!(&header[58..] == b"`\n", "bad archive header");
        let size: usize = std::str::from_utf8(&header[48..58])?.trim_end().parse()?;
        let (body, next) = tail
            .split_at_checked(size)
            .context("truncated archive member")?;
        rest = if size.is_multiple_of(2) {
            next
        } else {
            next.strip_prefix(b"\n")
                .context("missing archive padding")?
        };
        let name = std::str::from_utf8(&header[..16])?.trim_end();
        if matches!(name, "/" | "//" | "/SYM64/") {
            continue;
        } // index / GNU long names
        ensure!(
            relocatable(body),
            "archive member is not Linux AArch64 ET_REL"
        );
        objects = true;
    }
    ensure!(objects, "archive has no objects");
    Ok(())
}

impl Observation {
    pub(super) fn approve_objects(&self, pins: Option<&BTreeMap<String, String>>) -> Result<()> {
        let count = self.native.as_ref().map_or(0, |files| {
            files.keys().filter(|p| p.ends_with(".o")).count()
        });
        let Some(pins) = pins else {
            ensure!(count == 0, "missing independent object catalogue");
            return Ok(());
        };
        let root = &self.roots.as_ref().context("missing ring root")?.native;
        let files = self.native.as_ref().context("missing native inventory")?;
        ensure!(
            count == RING_OBJECT_COUNT && pins.len() == count,
            "incomplete object catalogue"
        );
        for (name, digest) in pins {
            hash(digest)?;
            ensure!(
                object_name(name) && files.get(&format!("{root}/{name}")) == Some(digest),
                "unknown or changed ring object"
            );
        }
        Ok(())
    }

    fn dep_location<'a>(&self, path: &'a str) -> Result<(&'static str, &'a str)> {
        if let Some(roots) = &self.roots {
            let (parent, name) = path
                .rsplit_once('/')
                .context("expected rooted dependency")?;
            ensure!(
                !name.ends_with(".so"),
                "unsupported shared library in rooted observation"
            );
            Ok((roots.dependency(parent)?, name))
        } else {
            Ok(("deps", path))
        }
    }

    pub(super) fn arguments(&self, sdk: &str) -> Result<Vec<String>> {
        ensure!(
            self.target == TARGET && self.sdk_sha256 == sdk,
            "target or SDK mismatch"
        );
        hash(sdk)?;
        hash(&self.source_sha256)?;
        match (&self.roots, &self.native) {
            (None, None) => (),
            (Some(r), Some(native)) => {
                r.validate()?;
                ensure!(
                    native.len() == RING.len() || native.len() == RING.len() + RING_OBJECT_COUNT,
                    "unexpected native input count"
                );
                for (path, pin) in native {
                    let (parent, name) = path.rsplit_once('/').context("invalid native path")?;
                    ensure!(
                        parent == r.native
                            && (object_name(name)
                                || RING.iter().any(|lib| name == format!("lib{lib}.a"))),
                        "unexpected native input"
                    );
                    hash(pin)?;
                }
                for name in RING {
                    hash(
                        native
                            .get(&format!("{}/lib{name}.a", r.native))
                            .context("missing ring archive")?,
                    )?;
                }
            }
            _ => bail!("incomplete rooted observation"),
        }
        let mut basenames = BTreeSet::new();
        let mut host = 0;
        for (path, digest) in &self.deps {
            let (dir, name) = self.dep_location(path)?;
            host += usize::from(dir == "host-deps");
            ensure!(
                dep_name(name) && basenames.insert(name),
                "ambiguous or unsupported dependency"
            );
            hash(digest)?;
        }
        cargo_budget::counts(self.deps.len() - host, host, self.roots.is_some())?;
        let mut out = vec!["/opt/rust/bin/rustc".into(), "--sysroot=/opt/rust".into()];
        let mut seen = BTreeSet::new();
        let mut externs = BTreeSet::new();
        let mut args = self.argv.iter().map(String::as_str);
        while let Some(arg) = args.next() {
            let mut once = |key| -> Result<()> {
                ensure!(seen.insert(key), "duplicate compiler option");
                Ok(())
            };
            match arg {
                SOURCE | "tests/error_tests.rs" => {
                    once("src")?;
                    out.push(SOURCE.into());
                }
                "--test" => {
                    once("test")?;
                    out.push(arg.into());
                }
                "--edition=2021" | "--edition=2024" => {
                    once("edition")?;
                    out.push(arg.into());
                }
                "--crate-name" | "--target" => {
                    let value = args.next().context("missing compiler option")?;
                    if arg == "--target" {
                        once("target")?;
                        ensure!(value == TARGET, "wrong compiler target");
                    } else {
                        once("name")?;
                        ensure!(value == OUTPUT, "wrong crate name");
                    }
                    out.extend([arg.into(), value.into()]);
                }
                "--emit=dep-info,link" | "--emit=link" => {
                    once("emit")?;
                    out.push("--emit=link".into());
                }
                "--out-dir" => {
                    once("dir")?;
                    ensure!(
                        args.next().is_some_and(|s| Path::new(s).is_absolute()),
                        "expected Cargo output directory"
                    );
                }
                "--extern" => {
                    let (name, file) = args
                        .next()
                        .and_then(|s| s.split_once('='))
                        .context("unsupported extern")?;
                    let path = Path::new(file);
                    let base = path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .context("invalid extern")?;
                    ensure!(
                        ident(name)
                            && path.is_absolute()
                            && (base.ends_with(".rlib") || base.ends_with(".so"))
                            && self.deps.contains_key(if self.roots.is_some() {
                                file
                            } else {
                                base
                            })
                            && externs.insert(name),
                        "unreviewed or duplicate extern"
                    );
                    let dir = if self.roots.is_some() {
                        self.dep_location(file)?.0
                    } else {
                        "deps"
                    };
                    out.extend([arg.into(), format!("{name}={dir}/{base}")]);
                }
                a if a.starts_with("-L") => {
                    let value = if a == "-L" {
                        args.next().context("missing search root")?
                    } else {
                        &a[2..]
                    };
                    let (kind, path) = value.split_once('=').context("untyped search root")?;
                    let dir = match (&self.roots, kind) {
                        (Some(r), "dependency") => r.dependency(path)?,
                        (Some(r), "native") if path == r.native => "ring-native",
                        (None, "dependency") if Path::new(path).is_absolute() => "deps",
                        _ => bail!("unreviewed search root"),
                    };
                    ensure!(seen.insert(dir), "repeated search root");
                    out.extend(["-L".into(), format!("{kind}={dir}")]);
                }
                a if a.starts_with("-l") && self.roots.is_some() => {
                    let v = if a == "-l" {
                        args.next().context("missing library")?
                    } else {
                        &a[2..]
                    };
                    let lib = v
                        .strip_prefix("static=")
                        .context("nonstatic library request")?;
                    let known = RING
                        .iter()
                        .copied()
                        .find(|n| *n == lib)
                        .context("unreviewed library request")?;
                    ensure!(seen.insert(known), "duplicate library request");
                    out.extend(["-l".into(), v.into()]);
                }
                "--cfg" | "--check-cfg" => {
                    let val = args.next().context("missing cfg")?;
                    ensure!(
                        !val.is_empty()
                            && !val.starts_with(['-', '@'])
                            && !val.chars().any(char::is_control),
                        "invalid cfg"
                    );
                    out.extend([arg.into(), val.into()]);
                }
                "-C" => {
                    let v = args.next().context("missing codegen option")?;
                    let (k, val) = v.split_once('=').context("unsupported codegen option")?;
                    ensure!(
                        matches!(
                            k,
                            "metadata"
                                | "extra-filename"
                                | "opt-level"
                                | "debuginfo"
                                | "debug-assertions"
                                | "overflow-checks"
                                | "codegen-units"
                                | "strip"
                                | "panic"
                                | "embed-bitcode"
                        ) && !val.is_empty()
                            && val.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-'),
                        "unsupported codegen option"
                    );
                    if k != "extra-filename" {
                        out.extend([arg.into(), v.into()]);
                    }
                }
                a if a.starts_with("--error-format=") || a.starts_with("--json=") => {} // diagnostics only
                a if [
                    "--warn=",
                    "--allow=",
                    "--deny=",
                    "--forbid=",
                    "--force-warn=",
                    "--cap-lints=",
                ]
                .iter()
                .any(|p| {
                    a.strip_prefix(*p).is_some_and(|s| {
                        !s.is_empty()
                            && s.bytes()
                                .all(|c| c.is_ascii_alphanumeric() || b"_-:".contains(&c))
                    })
                }) =>
                {
                    out.push(a.into())
                }
                _ => bail!("unsupported observed compiler argument"),
            }
        }
        ensure!(
            ["src", "test", "name", "target", "edition", "emit", "dir"]
                .iter()
                .all(|k| seen.contains(k))
                && (if self.roots.is_some() {
                    ["target-deps", "host-deps", "ring-native"]
                        .iter()
                        .all(|k| seen.contains(k))
                } else {
                    seen.contains("deps")
                })
                && externs.contains("nativelink_error"),
            "incomplete Cargo test action"
        );
        out.extend(["-o".into(), OUTPUT.into()]);
        Ok(out)
    }

    #[cfg(test)]
    fn build(
        &self,
        platform: &wire::Platform,
        sdk: &str,
        mut load: impl FnMut(&str) -> Result<Vec<u8>>,
    ) -> Result<action::Inputs> {
        self.build_bounded(platform, sdk, |digest, _| load(digest))
    }

    pub(super) fn build_bounded(
        &self,
        platform: &wire::Platform,
        sdk: &str,
        mut load: impl FnMut(&str, usize) -> Result<Vec<u8>>,
    ) -> Result<action::Inputs> {
        let args = self.arguments(sdk)?;
        let mut blobs = BTreeMap::new();
        let mut budget = cargo_budget::Budget::default();
        let mut file = |name: &str, digest: &str, native_input: bool| -> Result<wire::Node> {
            let bytes = budget.load(|cap| {
                let cap = if native_input && name.ends_with(".o") {
                    cap.min(MAX_RING_OBJECT)
                } else {
                    cap
                };
                load(digest, cap)
            })?;
            if native_input {
                if object_name(name) {
                    ensure!(
                        bytes.len() <= MAX_RING_OBJECT && relocatable(&bytes),
                        "invalid loose ring object"
                    );
                } else {
                    static_archive(&bytes)?;
                }
            }
            let b = action::insert(&mut blobs, bytes);
            ensure!(b.hash == digest, "reviewed input digest mismatch");
            Ok(node(name, &b))
        };
        let source = file("error_tests.rs", &self.source_sha256, false)?;
        let mut groups = BTreeMap::<&str, Vec<wire::Node>>::new();
        if self.roots.is_some() {
            groups.entry("target-deps").or_default();
            groups.entry("host-deps").or_default();
        }
        for (key, pin) in &self.deps {
            let (dir, name) = self.dep_location(key)?;
            groups.entry(dir).or_default().push(file(name, pin, false)?);
        }
        if let Some(native) = &self.native {
            for (path, pin) in native {
                let (_, name) = path.rsplit_once('/').context("invalid archive path")?;
                groups
                    .entry("ring-native")
                    .or_default()
                    .push(file(name, pin, true)?);
            }
        }
        let mut generated = BTreeMap::new();
        let mut dir = |files, directories| {
            action::insert(
                &mut generated,
                wire::Directory { files, directories }.encode_to_vec(),
            )
        };

        let tests = dir(vec![source], vec![]);
        let package = dir(vec![], vec![node("tests", &tests)]);
        let mut dirs = vec![node("nativelink-error", &package)];
        for (key, files) in groups {
            dirs.push(node(key, &dir(files, vec![])));
        }
        dirs.sort_by(|a, b| a.name.cmp(&b.name));
        let root = dir(vec![], dirs);
        let mut inputs = action::finish(generated, root, args, OUTPUT, platform);
        cargo_budget::generated(inputs.blobs.values().map(Vec::len))?;
        inputs.blobs.append(&mut blobs);
        Ok(inputs)
    }
}
fn node(name: &str, blob: &Blob) -> wire::Node {
    wire::Node {
        name: name.into(),
        digest: Some(blob.into()),
    }
}

#[cfg(test)]
#[path = "cargo_tests.rs"]
mod tests;
