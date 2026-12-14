//! A bounded transfer optimization for a verified registry leaf. The compiler
//! never sees the pack: recipes and executions name individual member outputs.
use super::*;
use std::io::Write;

const MAX_PAIR: u64 = 16 << 20;

#[derive(Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Pair {
    archive: Blob,
    metadata: Blob,
    packed: Blob, // exactly archive || metadata; lengths are in the two digests
}

pub(super) fn metadata_path(archive: &str) -> Result<String> {
    Ok(format!(
        "{}.rmeta",
        archive
            .strip_suffix(".rlib")
            .context("metadata producer is not an archive")?
    ))
}

impl Pair {
    pub(super) fn validate(&self) -> Result<()> {
        for blob in [&self.archive, &self.metadata, &self.packed] {
            blob.validate()?;
        }
        ensure!(
            self.archive != self.metadata
                && self.archive.size > 0
                && self.metadata.size > 0
                && self.packed.size == self.archive.size + self.metadata.size
                && self.packed.size <= MAX_PAIR,
            "invalid registry pair"
        );
        Ok(())
    }

    pub(super) fn capture(root: &Path, id: &str) -> Result<(Self, Vec<u8>)> {
        let meta = metadata_path(id)?;
        let open = |path: &str| {
            cargo::confined(root, &path[1..])
                .map_err(|_| anyhow::anyhow!("extern: metadata, missing captured pair"))
        };
        let archive = open(id)?;
        let metadata = open(&meta)?;
        ensure!(
            archive
                .metadata()?
                .len()
                .saturating_add(metadata.metadata()?.len())
                <= MAX_PAIR,
            "registry pair too large"
        );
        let mut bytes = fs::read(archive)?;
        let split = bytes.len();
        bytes.extend(fs::read(metadata)?);
        let pair = Self {
            archive: Blob::bytes(&bytes[..split]),
            metadata: Blob::bytes(&bytes[split..]),
            packed: Blob::bytes(&bytes),
        };
        pair.validate()?;
        Ok((pair, bytes))
    }

    pub(super) fn outputs(&self) -> BTreeMap<String, Blob> {
        BTreeMap::from([
            ("artifact".into(), self.archive.clone()),
            ("metadata".into(), self.metadata.clone()),
        ])
    }

    pub(super) fn check_manifest(&self, item: &Manifest, plan: &Plan, id: &str) -> Result<()> {
        // Admitted producers are leaves, so execution is verifiable even on a hit.
        ensure!(
            item.recipe == *plan.recipe(id)
                && Some(&item.execution) == plan.execution(id)?.as_ref()
                && item.outputs == self.outputs(),
            "registry result does not match captured pair"
        );
        Ok(())
    }

    // Validate BOTH named members before placing either in the local store.
    fn split<'a>(&self, bytes: &'a [u8]) -> Result<(&'a [u8], &'a [u8])> {
        self.validate()?;
        ensure!(
            Blob::bytes(bytes) == self.packed,
            "registry pair digest mismatch"
        );
        let (archive, metadata) = bytes.split_at(self.archive.size as usize);
        ensure!(
            Blob::bytes(archive) == self.archive && Blob::bytes(metadata) == self.metadata,
            "registry pair member mismatch"
        );
        Ok((archive, metadata))
    }

    pub(super) fn store_replay(
        &self,
        root: &Path,
        id: &str,
        objects: &Path,
    ) -> Result<BTreeMap<Blob, PathBuf>> {
        let (actual, bytes) = Self::capture(root, id)?;
        ensure!(
            actual == *self,
            "isolated registry pair differs from capture"
        );
        let (archive, metadata) = bytes.split_at(self.archive.size as usize);
        [
            (&self.archive, archive),
            (&self.metadata, metadata),
            (&self.packed, bytes.as_slice()),
        ]
        .into_iter()
        .map(|(blob, data)| Ok((blob.clone(), install(objects, blob, data)?)))
        .collect()
    }

    fn unpack(&self, objects: &Path) -> Result<()> {
        let file = cargo::confined(objects, &self.packed.hash)?;
        ensure!(
            file.metadata()?.len() == self.packed.size,
            "registry pair size mismatch"
        );
        let bytes = fs::read(file)?;
        let (archive, metadata) = self.split(&bytes)?;
        install(objects, &self.archive, archive)?;
        install(objects, &self.metadata, metadata)?;
        Ok(())
    }
}

fn install(objects: &Path, digest: &Blob, bytes: &[u8]) -> Result<PathBuf> {
    let dest = objects.join(&digest.hash);
    let mut tmp = tempfile::NamedTempFile::new_in(objects)?;
    tmp.write_all(bytes)?;
    if let Err(e) = tmp.persist_noclobber(&dest) {
        ensure!(
            e.error.kind() == std::io::ErrorKind::AlreadyExists
                && Blob::read(File::open(&dest)?)? == *digest,
            "registry object collision"
        );
    }
    Ok(dest)
}

// A single-member request always transfers that member alone. Coalesce only
// simultaneous, unsatisfied demands on both outputs of the SAME producer.
fn transfers<'a>(
    objects: &Path,
    demands: &BTreeMap<Need, Blob>,
    pairs: &'a BTreeMap<String, Pair>,
) -> Result<(BTreeMap<Blob, PathBuf>, Vec<&'a Pair>)> {
    let mut files = BTreeMap::new();
    let mut unpack = vec![];
    for (need, blob) in demands {
        if let Some(pair) = pairs.get(&need.action) {
            let (own, other, sibling) = match need.output.as_str() {
                "artifact" => (&pair.archive, &pair.metadata, "metadata"),
                "metadata" => (&pair.metadata, &pair.archive, "artifact"),
                _ => anyhow::bail!("unknown registry output"),
            };
            ensure!(blob == own, "registry operand mismatch");
            if objects.join(&own.hash).try_exists()? {
                continue;
            }
            if demands.get(&Need::new(&need.action, sibling)) == Some(other)
                && !objects.join(&other.hash).try_exists()?
            {
                if need.output == "artifact" {
                    let packed = objects.join(&pair.packed.hash);
                    if !packed.try_exists()? {
                        files.insert(pair.packed.clone(), packed);
                    }
                    unpack.push(pair);
                }
                continue;
            }
        }
        let dest = objects.join(&blob.hash);
        if !dest.try_exists()? {
            files.insert(blob.clone(), dest);
        }
    }
    Ok((files, unpack))
}

pub(super) async fn download(
    remote: &Remote,
    objects: &Path,
    demands: &BTreeMap<Need, Blob>,
    pairs: &BTreeMap<String, Pair>,
) -> Result<(usize, u64)> {
    let (files, unpack) = transfers(objects, demands, pairs)?;
    remote.fetch(&files).await?;
    for pair in unpack {
        pair.unpack(objects)?;
    }
    Ok((files.len(), files.keys().map(|b| b.size).sum()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "/target/debug/deps/libprivate-abcd.rlib";

    fn fixture(root: &Path) -> Result<(Pair, Vec<u8>)> {
        fs::create_dir_all(root.join("target/debug/deps"))?;
        fs::write(root.join(&ID[1..]), b"rlib")?;
        fs::write(root.join(&metadata_path(ID)?[1..]), b"rmeta")?;
        Pair::capture(root, ID)
    }

    #[test]
    fn fetch_exact_member_or_both_only_on_joint_demand() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let (proof, bytes) = fixture(tmp.path())?;
        let pairs = BTreeMap::from([(ID.to_owned(), proof)]);
        let pair = &pairs[ID];
        let objects = tempfile::tempdir()?;
        let mut both = BTreeMap::new();
        for (role, member) in [("metadata", &pair.metadata), ("artifact", &pair.archive)] {
            let single = BTreeMap::from([(Need::new(ID, role), member.clone())]);
            let (files, unpack) = transfers(objects.path(), &single, &pairs)?;
            assert_eq!(files.keys().collect::<Vec<_>>(), [member]);
            assert!(unpack.is_empty());
            both.extend(single);
        }
        let (files, unpack) = transfers(objects.path(), &both, &pairs)?;
        assert_eq!(files.keys().collect::<Vec<_>>(), [&pair.packed]);
        assert_eq!(unpack, [pair]);
        fs::write(&files[&pair.packed], bytes)?;
        pair.unpack(objects.path())?;
        assert_eq!(fs::read(objects.path().join(&pair.archive.hash))?, b"rlib");
        assert_eq!(
            fs::read(objects.path().join(&pair.metadata.hash))?,
            b"rmeta"
        );
        fs::remove_file(objects.path().join(&pair.archive.hash))?;
        let (files, unpack) = transfers(objects.path(), &both, &pairs)?;
        assert_eq!(files.keys().collect::<Vec<_>>(), [&pair.archive]);
        assert!(unpack.is_empty());
        let wrong = BTreeMap::from([(Need::new(ID, "artifact"), pair.metadata.clone())]);
        assert!(transfers(objects.path(), &wrong, &pairs).is_err());
        let dest = tmp.path().join("view");
        assert!(copy_operand(objects.path(), &pair.archive, &dest).is_err());
        fs::write(objects.path().join(&pair.metadata.hash), b"wrong")?;
        assert!(copy_operand(objects.path(), &pair.metadata, &dest).is_err());
        fs::remove_file(objects.path().join(&pair.metadata.hash))?;
        std::os::unix::fs::symlink(
            tmp.path().join(&metadata_path(ID)?[1..]),
            objects.path().join(&pair.metadata.hash),
        )?;
        assert!(copy_operand(objects.path(), &pair.metadata, &dest).is_err());
        Ok(())
    }

    #[test]
    fn refuse_corrupt_pack_swapped_members_or_changed_replay_before_use() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let (mut pair, mut bytes) = fixture(tmp.path())?;
        let objects = tempfile::tempdir()?;
        bytes[0] ^= 1;
        fs::write(objects.path().join(&pair.packed.hash), &bytes)?;
        assert!(pair.unpack(objects.path()).is_err());
        assert!(!objects.path().join(&pair.archive.hash).exists());
        assert!(!objects.path().join(&pair.metadata.hash).exists());
        bytes[0] ^= 1;
        fs::write(objects.path().join(&pair.packed.hash), &bytes)?;
        std::mem::swap(&mut pair.archive, &mut pair.metadata);
        assert!(pair.unpack(objects.path()).is_err());
        assert!(!objects.path().join(&pair.archive.hash).exists());
        assert!(!objects.path().join(&pair.metadata.hash).exists());
        std::mem::swap(&mut pair.archive, &mut pair.metadata);
        fs::write(tmp.path().join(&metadata_path(ID)?[1..]), "other")?;
        assert!(pair.store_replay(tmp.path(), ID, objects.path()).is_err());
        fs::remove_file(tmp.path().join(&ID[1..]))?;
        assert!(pair.store_replay(tmp.path(), ID, objects.path()).is_err());
        Ok(())
    }
}
