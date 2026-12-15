//! Version 1 has one source (normally masked by /pilot), one mount and one variable.
use anyhow::{ensure, Context, Result};
use cargo_kiri::{safe, Blob};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::Path,
};

pub(crate) const SOURCE: &str = "pilot/kiri-test-cache-v1";
pub(crate) const DEST: &str = "/pilot/kiri-test-cache-v1";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TestCache {
    version: u32,
    sha256: String,
}

// Absence disables the facility. Explicit null is not a valid declaration.
pub(crate) fn declared<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<TestCache>, D::Error> {
    TestCache::deserialize(d).map(Some)
}

impl TestCache {
    pub(crate) fn verify(&self, sdk: &Path) -> Result<()> {
        ensure!(self.version == 1, "unsupported test cache version");
        Blob {
            hash: self.sha256.clone(),
            size: 0,
        }
        .validate()?;
        let root = sdk.join(SOURCE);
        ensure!(root.canonicalize()? == root, "test cache path alias");
        let mut pending = vec![root.clone()];
        let mut tree = BTreeMap::new();
        let mut bytes = 0;
        let mut files = 0;
        while let Some(dir) = pending.pop() {
            ensure!(
                dir.symlink_metadata()?.permissions().mode() & 0o7777 == 0o555,
                "bad test cache directory permissions"
            );
            for entry in fs::read_dir(dir)? {
                let path = entry?.path();
                let name = path
                    .strip_prefix(&root)?
                    .to_str()
                    .context("non-UTF8 test cache path")?;
                safe(name)?;
                let meta = path.symlink_metadata()?;
                let mode = meta.permissions().mode() & 0o7777;
                let hash = if meta.is_dir() {
                    pending.push(path.clone());
                    String::new()
                } else {
                    ensure!(
                        meta.is_file() && meta.nlink() == 1 && matches!(mode, 0o444 | 0o555),
                        "bad test cache file or permissions"
                    );
                    ensure!(meta.len() <= 4 << 30, "test cache file too large");
                    bytes += meta.len();
                    ensure!(bytes <= 8 << 30, "test cache too large");
                    files += 1;
                    Blob::read(fs::File::open(&path)?)?.hash
                };
                tree.insert(name.to_owned(), (mode, hash));
                ensure!(tree.len() <= 16384, "too many test cache entries");
            }
        }
        ensure!(
            files > 0 && Blob::of(&tree)?.hash == self.sha256,
            "test cache digest mismatch"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    #[test]
    fn declaration_is_closed_and_explicit() {
        #[derive(Deserialize)]
        struct Config {
            #[serde(default, deserialize_with = "declared")]
            test_cache: Option<TestCache>,
        }
        assert!(serde_json::from_str::<Config>("{}")
            .unwrap()
            .test_cache
            .is_none());
        for invalid in [
            r#"{"test_cache":null}"#,
            r#"{"test_cache":{}}"#,
            r#"{"test_cache":{"version":1,"sha256":"x","path":"/tmp"}}"#,
        ] {
            assert!(serde_json::from_str::<Config>(invalid).is_err());
        }
    }

    #[test]
    fn verifies_exact_immutable_tree() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join(SOURCE);
        fs::create_dir_all(&root)?;
        let file = root.join("sentinel");
        fs::write(&file, b"synthetic\n")?;
        let chmod = |p: &Path, mode| fs::set_permissions(p, fs::Permissions::from_mode(mode));
        chmod(&file, 0o444)?;
        chmod(&root, 0o555)?;
        let mut policy = TestCache {
            version: 1,
            sha256: Blob::of(&BTreeMap::from([(
                "sentinel",
                (0o444, Blob::bytes(b"synthetic\n").hash),
            )]))?
            .hash,
        };
        policy.verify(tmp.path())?;
        policy.version = 2;
        assert!(policy.verify(tmp.path()).is_err());
        policy.version = 1;
        chmod(&file, 0o644)?;
        assert!(policy.verify(tmp.path()).is_err());
        chmod(&file, 0o555)?;
        assert!(policy.verify(tmp.path()).is_err()); // executable bit changes the digest
        chmod(&root, 0o755)?;
        fs::remove_file(&file)?;
        symlink("/dev/null", &file)?;
        chmod(&root, 0o555)?;
        assert!(policy.verify(tmp.path()).is_err());
        chmod(&root, 0o755)?;
        fs::remove_file(file)?;
        fs::remove_dir(root)?;
        assert!(policy.verify(tmp.path()).is_err());
        Ok(())
    }
}
