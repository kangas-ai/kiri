//! A reviewed observation is data, never a command to replay verbatim.
use super::{action, wire};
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
pub(super) const MAX_BYTES: usize = 512 << 20;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Observation {
    argv: Vec<String>,
    sdk_sha256: String,
    target: String,
    source_sha256: String,
    deps: BTreeMap<String, String>,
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

impl Observation {
    pub(super) fn arguments(&self, sdk: &str) -> Result<Vec<String>> {
        ensure!(
            self.target == TARGET && self.sdk_sha256 == sdk,
            "target or SDK mismatch"
        );
        hash(sdk)?;
        hash(&self.source_sha256)?;
        ensure!(
            (1..=512).contains(&self.deps.len()),
            "invalid dependency count"
        );
        for (name, digest) in &self.deps {
            ensure!(dep_name(name), "unsupported dependency");
            hash(digest)?;
        }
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
                            && self.deps.contains_key(base)
                            && externs.insert(name),
                        "unreviewed or duplicate extern"
                    );
                    out.extend([arg.into(), format!("{name}=deps/{base}")]);
                }
                "-L" => {
                    let path = args
                        .next()
                        .and_then(|s| s.strip_prefix("dependency="))
                        .context("non-dependency search path")?;
                    ensure!(
                        Path::new(path).is_absolute(),
                        "expected absolute search directory"
                    );
                    if seen.insert("search") {
                        out.extend([arg.into(), "dependency=deps".into()]);
                    }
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
            ["src", "test", "name", "target", "edition", "emit", "dir", "search"]
                .iter()
                .all(|k| seen.contains(k))
                && externs.contains("nativelink_error"),
            "incomplete Cargo test action"
        );
        out.extend(["-o".into(), OUTPUT.into()]);
        Ok(out)
    }

    pub(super) fn build(
        &self,
        platform: &wire::Platform,
        sdk: &str,
        mut load: impl FnMut(&str) -> Result<Vec<u8>>,
    ) -> Result<action::Inputs> {
        let args = self.arguments(sdk)?;
        let mut blobs = BTreeMap::new();
        let mut total = 0usize;
        let mut file = |name: &str, digest: &str| -> Result<wire::Node> {
            let bytes = load(digest)?;
            total += bytes.len();
            ensure!(total <= MAX_BYTES && !bytes.is_empty(), "input budget");
            let b = action::insert(&mut blobs, bytes);
            ensure!(b.hash == digest, "reviewed input digest mismatch");
            Ok(node(name, &b))
        };
        let source = file("error_tests.rs", &self.source_sha256)?;
        let deps = self
            .deps
            .iter()
            .map(|(n, d)| file(n, d))
            .collect::<Result<Vec<_>>>()?;
        let mut dir = |files, directories| {
            action::insert(
                &mut blobs,
                wire::Directory { files, directories }.encode_to_vec(),
            )
        };
        let deps = dir(deps, vec![]);
        let tests = dir(vec![source], vec![]);
        let package = dir(vec![], vec![node("tests", &tests)]);
        let root = dir(
            vec![],
            vec![node("deps", &deps), node("nativelink-error", &package)],
        );
        Ok(action::finish(blobs, root, args, OUTPUT, platform))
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
