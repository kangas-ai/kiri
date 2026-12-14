//! A directory source is not authenticated by its self-reported archive
//! checksum. Verify exact membership and bytes, then bind the logical tree to
//! an independent approval from the trusted vendor preparation.
use super::{canonical_dir, small};
use anyhow::{ensure, Context, Result};
use cargo_kiri::{safe, Blob};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    os::unix::fs::MetadataExt,
    path::Path,
};

const CHECK: &str = ".cargo-checksum.json";
const MAX_ENTRIES: usize = 300_000;

// Package-relative, checksum-listed files only. Hash as opaque bytes; never
// use these as Cargo configuration or change cwd into a vendor package.
fn package_cargo_metadata(path: &str) -> bool {
    matches!(path, ".cargo/config.toml" | ".cargo/audit.toml")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Checksums {
    files: BTreeMap<String, String>,
    package: String,
}

pub(super) fn identity(dir: &Path, crates: &BTreeMap<String, String>) -> Result<String> {
    canonical_dir(dir)?;
    // Refuse a host tree, cache, union of workspace vendors, or unexpected
    // package before opening *any* of its contents. No links or submounts.
    let mut names = BTreeSet::new();
    let device = dir.metadata()?.dev();
    for e in fs::read_dir(dir)? {
        let e = e?;
        let name = e
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("non-UTF8 vendor directory"))?;
        ensure!(
            crates.contains_key(&name) && e.file_type()?.is_dir(),
            "unexpected vendor entry; supply exactly this lock with --versioned-dirs"
        );
        names.insert(name);
    }
    if let Some(missing) = crates.keys().find(|k| !names.contains(*k)) {
        anyhow::bail!("missing locked vendor package: {missing}");
    }
    let mut remaining = 32u64 << 30;
    let mut entries = 0;
    let mut ids = BTreeMap::new();
    for (name, archive) in crates {
        let package = dir.join(name);
        ensure!(
            package.metadata()?.dev() == device,
            "vendor package mount unsupported"
        );
        let checkfile = package.join(CHECK);
        let raw = small(&checkfile, 8 << 20)?;
        let expected: Checksums =
            serde_json::from_slice(&raw).with_context(|| format!("invalid {name}/{CHECK}"))?;
        ensure!(
            &expected.package == archive
                && expected.files.contains_key("Cargo.toml")
                && !expected.files.contains_key(CHECK),
            "{name}: need Cargo directory-source manifest matching locked archive checksum"
        );
        ensure!(
            expected.files.len() <= MAX_ENTRIES - entries,
            "vendor file count limit"
        );
        let mut dirs = BTreeSet::new();
        for path in expected.files.keys() {
            safe(path)?;
            ensure!(
                package_cargo_metadata(path)
                    || !path
                        .split('/')
                        .any(|p| { matches!(p, ".git" | ".ssh" | ".gnupg" | ".env" | ".cargo") }),
                "private/config input in vendor package"
            );
            let mut prefix = path.as_str();
            while let Some((parent, _)) = prefix.rsplit_once('/') {
                dirs.insert(parent);
                prefix = parent;
            }
        }
        let mut pending = vec![package.clone()];
        let mut actual = BTreeMap::new();
        while let Some(parent) = pending.pop() {
            for e in fs::read_dir(parent)? {
                entries += 1;
                ensure!(entries <= MAX_ENTRIES, "vendor entry limit");
                let path = e?.path();
                let key = path
                    .strip_prefix(&package)?
                    .to_str()
                    .context("non-UTF8 vendor path")?;
                let meta = path.symlink_metadata()?;
                ensure!(
                    meta.dev() == device && meta.mode() & 0o6000 == 0,
                    "privileged or mounted vendor input"
                );
                if meta.is_dir() {
                    ensure!(dirs.contains(key), "{name}: unexpected vendor directory");
                    pending.push(path);
                    continue;
                }
                ensure!(
                    meta.is_file() && meta.len() <= remaining,
                    "link, special or oversized vendor input"
                );
                ensure!(
                    !package_cargo_metadata(key) || meta.nlink() == 1,
                    "{name}: expected an unaliased regular package metadata file: {key}"
                );
                remaining -= meta.len();
                let hash = if key == CHECK {
                    Blob::bytes(&raw)
                } else {
                    let sum = expected
                        .files
                        .get(key)
                        .with_context(|| format!("{name}: unexpected vendor file"))?;
                    let blob = Blob::read(super::super::regular(&path)?.take(meta.len() + 1))?;
                    ensure!(
                        &blob.hash == sum && blob.size == meta.len(),
                        "vendor file differs from {name}/{CHECK}: {key}"
                    );
                    blob
                };
                actual.insert(key.to_owned(), (meta.mode() & 0o111 != 0, hash));
            }
        }
        ensure!(
            actual.len() == expected.files.len() + 1,
            "{name}: missing vendored file"
        );
        let manifest = small(&package.join("Cargo.toml"), 2 << 20)?;
        let doc = std::str::from_utf8(&manifest)?
            .parse::<toml::Value>()
            .map_err(|_| anyhow::anyhow!("{name}: invalid vendored Cargo.toml"))?;
        let pkg = doc.get("package").context("missing vendored [package]")?;
        let field = |key| {
            pkg.get(key)
                .and_then(toml::Value::as_str)
                .context("missing literal vendor package name/version")
        };
        ensure!(
            format!("{}-{}", field("name")?, field("version")?) == *name,
            "{name}: vendored package identity mismatch"
        );
        ids.insert(name, Blob::of(&(archive, actual))?);
    }
    Ok(Blob::of(&("kiri/versioned-directory-source/v1", ids))?.hash)
}
