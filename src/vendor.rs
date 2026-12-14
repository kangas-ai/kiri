//! Optional SDK-owned source replacements, validated before the first AC lookup.
use anyhow::{ensure, Context, Result};
use cargo_kiri::{safe, Blob};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    path::Path,
};

#[derive(Serialize)]
pub struct Git {
    index: Blob,
    pub config: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Index {
    lock: String,
    sources: Vec<String>,
    provenance: String,
    files: BTreeMap<String, String>,
}

fn source(id: &str) -> Result<(&str, &str)> {
    let (url, suffix) = id
        .strip_prefix("git+https://")
        .context("expected HTTPS Git source")?
        .split_once("?rev=")
        .context("full Git revision required")?;
    let (rev, locked) = suffix.split_once('#').context("missing locked revision")?;
    ensure!(
        rev == locked
            && rev.len() == 40
            && rev
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
        "Git revision differs from lock"
    );
    safe(url)?;
    let (host, _) = url.split_once('/').context("missing repository path")?;
    ensure!(
        host.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b".-".contains(&c))
            && url
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"/._-".contains(&c)),
        "invalid Git URL"
    );
    Ok((url, rev))
}

fn inventory(root: &Path) -> Result<BTreeMap<String, String>> {
    let mut pending = vec![root.to_owned()];
    let mut files = BTreeMap::new();
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            let name = path
                .strip_prefix(root)?
                .to_str()
                .context("non-UTF8 vendor path")?;
            safe(name)?;
            if entry.file_type()?.is_dir() {
                pending.push(path);
                continue;
            }
            ensure!(entry.file_type()?.is_file(), "vendor link or special file");
            if name == "sources.json" {
                continue;
            }
            ensure!(
                files.len() < 200_000 && entry.metadata()?.len() <= 1 << 30,
                "vendor inventory bound"
            );
            files.insert(name.to_owned(), Blob::read(File::open(&path)?)?.hash);
        }
    }
    Ok(files)
}

pub fn load(work: &Path, cwd: &str, sdk: &Path, units: bool) -> Result<Option<Git>> {
    let src = work.join("src");
    let mut dir = work.join(&cwd[1..]);
    let lock = loop {
        let path = dir.join("Cargo.lock");
        if path.try_exists()? {
            break path;
        }
        if dir == src {
            return Ok(None);
        }
        ensure!(dir.pop() && dir.starts_with(&src), "bad workspace path");
    };
    ensure!(lock.metadata()?.len() <= 64 << 20, "lock size");
    let text = fs::read_to_string(lock)?;
    // Only canonical Cargo-written Git entries. SDK assembly independently
    // parses TOML and authorizes the hash of the entire unmodified lock.
    let mut ids = BTreeSet::new();
    for line in text.lines().filter(|line| line.contains("git+")) {
        let line = line.trim();
        if line.starts_with('#')
            || (line.starts_with('"') && line.contains(" (git+") && line.ends_with(")\","))
        {
            continue; // comments / dependency disambiguators
        }
        let id = line
            .strip_prefix("source = \"")
            .and_then(|v| v.strip_suffix('"'))
            .context("noncanonical Git source")?;
        source(id)?;
        ids.insert(id);
    }
    if ids.is_empty() {
        return Ok(None);
    }
    ensure!(!units, "locked Git sources require workspace mode");
    let digest = Blob::bytes(text.as_bytes()).hash;
    let root = sdk.join("opt/kiri-git").join(&digest);
    let path = root.join("sources.json");
    ensure!(
        path.canonicalize()? == path && path.is_file() && path.metadata()?.len() <= 32 << 20,
        "missing or redirected Git inventory"
    );
    let raw = fs::read(path)?;
    let index: Index = serde_json::from_slice(&raw)?;
    Blob {
        hash: index.provenance,
        size: 0,
    }
    .validate()?;
    ensure!(
        index.lock == digest
            && index
                .sources
                .iter()
                .map(String::as_str)
                .eq(ids.iter().copied()),
        "unapproved Git source or lock"
    );
    ensure!(inventory(&root)? == index.files, "changed Git vendor tree");
    let mut config = vec![];
    for (n, id) in ids.into_iter().enumerate() {
        let (url, rev) = source(id)?;
        let prefix = format!("{n}/");
        let packages = fs::read_dir(root.join(n.to_string()))?;
        let mut count = 0;
        for entry in packages {
            let entry = entry?;
            ensure!(entry.file_type()?.is_dir(), "expected vendor package");
            let dir = entry
                .file_name()
                .into_string()
                .map_err(|_| anyhow::anyhow!("bad vendor name"))?;
            let base = format!("{prefix}{dir}/");
            ensure!(
                index.files.contains_key(&format!("{base}Cargo.toml"))
                    && index
                        .files
                        .contains_key(&format!("{base}.cargo-checksum.json")),
                "incomplete Git package"
            );
            count += 1;
        }
        ensure!(count > 0, "missing Git package");
        config.extend([
            format!("source.kiri-git-{n}.git=\"https://{url}\""),
            format!("source.kiri-git-{n}.rev=\"{rev}\""),
            format!("source.kiri-git-{n}.replace-with=\"kiri-directory-{n}\""),
            format!("source.kiri-directory-{n}.directory=\"/opt/kiri-git/{digest}/{n}\""),
        ]);
    }
    Ok(Some(Git {
        index: Blob::bytes(&raw),
        config,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn revisions_and_origins() {
        let rev = "a".repeat(40);
        let id = format!("git+https://example.invalid/lib?rev={rev}#{rev}");
        assert!(source(&id).is_ok());
        for bad in [
            id.replace("?rev=", "?branch="),
            id.replace("https:", "http:"),
            id.replace("example", "user@example"),
            id.replace("/lib", "/../lib"),
            id.replace(&format!("#{rev}"), &format!("#{}", "b".repeat(40))),
        ] {
            assert!(source(&bad).is_err());
        }
    }

    #[test]
    fn cargo_accepts_offline_replacement() -> Result<()> {
        // Metadata only. Synthetic files, no project config, no source fetch.
        let tmp = tempfile::tempdir()?;
        let work = tmp.path().canonicalize()?;
        let src = work.join("src");
        fs::create_dir(&src)?;
        let rev = "b".repeat(40);
        let url = "https://example.invalid/demo";
        let id = format!("git+{url}?rev={rev}#{rev}");
        fs::write(
            src.join("Cargo.toml"),
            format!(
                r#"[package]
name = "client"
version = "0.1.0"
edition = "2021"
[lib]
path = "lib.rs"
[dependencies]
demo = {{ git = "{url}", rev = "{rev}" }}
"#
            ),
        )?;
        fs::write(src.join("lib.rs"), "")?;
        let lock = format!(
            r#"version = 4
[[package]]
name = "client"
version = "0.1.0"
dependencies = ["demo"]
[[package]]
name = "demo"
version = "0.1.0"
source = "{id}"
"#
        );
        fs::write(src.join("Cargo.lock"), &lock)?;
        let digest = Blob::bytes(lock.as_bytes()).hash;
        let root = work.join("opt/kiri-git").join(&digest);
        let dir = root.join("0/demo");
        fs::create_dir_all(dir.join("src"))?;
        fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname='demo'\nversion='0.1.0'\nedition='2021'\n",
        )?;
        fs::write(dir.join("src/lib.rs"), "")?;
        fs::write(
            dir.join(".cargo-checksum.json"),
            r#"{"package":null,"files":{}}"#,
        )?;
        let index = serde_json::json!({"lock":digest,"sources":[id],"files":inventory(&root)?,"provenance":"c".repeat(64)});
        fs::write(root.join("sources.json"), serde_json::to_vec(&index)?)?;
        let git = load(&work, "/src", &work, false)?.context("missing source")?;
        let mut cmd = std::process::Command::new(env!("CARGO"));
        cmd.current_dir(&src)
            .env_clear()
            .env("CARGO_HOME", work.join("home"))
            .env("PATH", std::env::var_os("PATH").context("runner PATH")?)
            .args(["metadata", "--format-version=1", "--locked", "--offline"]);
        for key in ["RUSTUP_HOME", "RUSTUP_TOOLCHAIN", "RUSTC"] {
            if let Some(value) = std::env::var_os(key) {
                cmd.env(key, value);
            }
        }
        for setting in git.config {
            cmd.arg("--config").arg(setting.replace(
                "/opt/kiri-git/",
                &format!("{}/opt/kiri-git/", work.display()),
            ));
        }
        let result = cmd.output()?;
        ensure!(
            result.status.success(),
            "Cargo rejected offline Git replacement"
        );
        let metadata: serde_json::Value = serde_json::from_slice(&result.stdout)?;
        ensure!(
            metadata["packages"]
                .as_array()
                .context("missing packages")?
                .iter()
                .any(|p| p["name"] == "demo"
                    && p["source"] == id
                    && p["manifest_path"]
                        .as_str()
                        .is_some_and(|path| Path::new(path) == dir.join("Cargo.toml"))),
            "Cargo resolved wrong Git package"
        );
        Ok(())
    }

    #[test]
    fn require_exact_sdk_entry_before_cache_access() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let work = tmp.path().canonicalize()?;
        fs::create_dir(work.join("src"))?;
        let lock = work.join("src/Cargo.lock");
        fs::write(&lock, "version = 4\n")?;
        assert!(load(&work, "/src", &work, false)?.is_none());
        let rev = "a".repeat(40);
        let id = format!("git+https://example.invalid/lib?rev={rev}#{rev}");
        let text = format!("version = 4\n[[package]]\nsource = \"{id}\"\n");
        fs::write(&lock, &text)?;
        assert!(load(&work, "/src", &work, false).is_err());
        let digest = Blob::bytes(text.as_bytes()).hash;
        let root = work.join("opt/kiri-git").join(&digest);
        let dir = root.join("0/demo");
        fs::create_dir_all(&dir)?;
        fs::write(dir.join("Cargo.toml"), "[package]")?;
        fs::write(dir.join(".cargo-checksum.json"), "{}")?;
        let mut index = serde_json::json!({"lock":digest,"sources":[id],"files":inventory(&root)?,"provenance":"c".repeat(64)});
        let path = root.join("sources.json");
        fs::write(&path, serde_json::to_vec(&index)?)?;
        let git = load(&work, "/src", &work, false)?.unwrap();
        assert_eq!(git.config.len(), 4);
        assert!(load(&work, "/src", &work, true).is_err());
        index["sources"][0] = "git+https://other.invalid/lib".into();
        fs::write(&path, serde_json::to_vec(&index)?)?;
        assert!(load(&work, "/src", &work, false).is_err());
        index["sources"][0] = id.into();
        fs::write(&path, serde_json::to_vec(&index)?)?;
        fs::write(dir.join("Cargo.toml"), "changed")?;
        assert!(load(&work, "/src", &work, false).is_err());
        fs::remove_file(dir.join("Cargo.toml"))?;
        assert!(load(&work, "/src", &work, false).is_err());
        Ok(())
    }
}
