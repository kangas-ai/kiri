//! Offline qualification build only. A single trusted writer and private directory.
//! No credential or network API. Implements the same storage boundary, not a planner.
use crate::local::{self, Io};
use anyhow::{ensure, Result};
use cargo_kiri::Blob;
use std::{
    collections::BTreeMap,
    fs::File,
    io::{ErrorKind, Read, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering::Relaxed},
};

pub struct Remote {
    root: PathBuf,
    writer: bool,
    lookups: AtomicU64,
    reads: AtomicU64,
    attempts: AtomicU64,
    bytes: AtomicU64,
    uploads: AtomicU64,
    transfer_reads: AtomicU64,
    transfer_writes: AtomicU64,
}

impl Remote {
    pub fn private(root: PathBuf, writer: bool) -> Result<Self> {
        let meta = root.metadata()?;
        ensure!(
            root.is_absolute()
                && root.canonicalize()? == root
                && meta.is_dir()
                && meta.uid() == unsafe { libc::geteuid() }
                && meta.mode() & 0o077 == 0,
            "private proof directory required"
        );
        Ok(Self {
            root,
            writer,
            lookups: 0.into(),
            reads: 0.into(),
            attempts: 0.into(),
            bytes: 0.into(),
            uploads: 0.into(),
            transfer_reads: 0.into(),
            transfer_writes: 0.into(),
        })
    }
    pub fn stats(&self) -> serde_json::Value {
        serde_json::json!({"backend":"private-disk", "rpcs":0, "wire_bytes":0,
            "lookup_attempts":self.lookups.load(Relaxed), "read_attempts":self.attempts.load(Relaxed), "object_reads":self.reads.load(Relaxed),
            "cas_download_bytes":self.bytes.load(Relaxed), "cas_upload_bytes":self.uploads.load(Relaxed),
            "transfer_read_bytes":self.transfer_reads.load(Relaxed), "transfer_write_bytes":self.transfer_writes.load(Relaxed)})
    }
    fn transfer(&self, src: &mut File, dest: Option<&mut File>, key: &Blob) -> Result<()> {
        let mut io = Io::default();
        let r = io.transfer(src, dest, key);
        self.transfer_reads.fetch_add(io.read_bytes, Relaxed);
        self.transfer_writes.fetch_add(io.written_bytes, Relaxed);
        r
    }
    pub async fn lookup(&self, recipe: &Blob) -> Result<Option<Blob>> {
        recipe.validate()?;
        self.lookups.fetch_add(1, Relaxed);
        let path = self.root.join(format!("ac-{}", recipe.hash));
        match path.symlink_metadata() {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            other => {
                other?;
            }
        }
        let mut bytes = vec![];
        local::regular(&path)?.take(1024).read_to_end(&mut bytes)?;
        ensure!(bytes.len() < 1024, "bad action index");
        let (expected, result): (Blob, Blob) = serde_json::from_slice(&bytes)?;
        ensure!(
            expected == *recipe && result.size <= 96 << 20,
            "wrong action index"
        );
        result.validate()?;
        Ok(Some(result))
    }
    pub async fn publish_files(
        &self,
        recipe: &Blob,
        manifest: &Blob,
        files: BTreeMap<Blob, PathBuf>,
        _scratch: &Path,
    ) -> Result<()> {
        ensure!(self.writer, "reader cannot publish");
        recipe.validate()?;
        manifest.validate()?;
        ensure!(
            manifest.size <= 96 << 20 && files.contains_key(manifest),
            "invalid publication record"
        );
        self.put(&files).await?;
        self.transfer(
            &mut local::regular(&self.root.join(&manifest.hash))?,
            None,
            manifest,
        )?;
        let mut file = tempfile::NamedTempFile::new_in(&self.root)?;
        file.write_all(&serde_json::to_vec(&(recipe, manifest))?)?;
        file.persist(self.root.join(format!("ac-{}", recipe.hash)))?;
        Ok(())
    }
    pub async fn put(&self, files: &BTreeMap<Blob, PathBuf>) -> Result<()> {
        ensure!(self.writer, "reader cannot upload");
        for (key, src) in files {
            key.validate()?;
            let dest = self.root.join(&key.hash);
            let mut source = local::regular(src)?;
            match dest.symlink_metadata() {
                Ok(_) => {
                    self.transfer(&mut local::regular(&dest)?, None, key)?;
                    continue;
                }
                Err(e) if e.kind() == ErrorKind::NotFound => (),
                Err(e) => return Err(e.into()),
            }
            let mut file = tempfile::NamedTempFile::new_in(&self.root)?;
            self.transfer(&mut source, Some(file.as_file_mut()), key)?;
            file.persist_noclobber(dest)?;
            self.uploads.fetch_add(key.size, Relaxed);
        }
        Ok(())
    }
    /// Keep a bounded record in memory: verify and parse the same bytes rather than spooling and reopening it.
    pub fn record(&self, key: &Blob) -> Result<Vec<u8>> {
        self.attempts.fetch_add(1, Relaxed);
        key.validate()?;
        ensure!(key.size <= 96 << 20, "record bound");
        let f = local::regular(&self.root.join(&key.hash))?;
        ensure!(f.metadata()?.len() == key.size, "record size");
        let mut bytes = Vec::with_capacity(key.size as usize);
        f.take(key.size + 1).read_to_end(&mut bytes)?;
        self.transfer_reads.fetch_add(bytes.len() as u64, Relaxed);
        ensure!(Blob::bytes(&bytes) == *key, "corrupt record");
        self.reads.fetch_add(1, Relaxed);
        self.bytes.fetch_add(key.size, Relaxed);
        Ok(bytes)
    }
    pub async fn fetch(&self, files: &BTreeMap<Blob, PathBuf>) -> Result<()> {
        for (key, dest) in files {
            self.attempts.fetch_add(1, Relaxed);
            key.validate()?;
            let src = self.root.join(&key.hash);
            let parent = dest
                .parent()
                .ok_or_else(|| anyhow::anyhow!("bad output parent"))?;
            ensure!(parent.canonicalize()? == parent, "redirected output parent");
            let mut source = local::regular(&src)?;
            let mut file = tempfile::NamedTempFile::new_in(parent)?;
            self.transfer(&mut source, Some(file.as_file_mut()), key)?;
            file.persist_noclobber(dest)?;
            self.reads.fetch_add(1, Relaxed);
            self.bytes.fetch_add(key.size, Relaxed);
        }
        Ok(())
    }
}
