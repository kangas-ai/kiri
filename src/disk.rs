//! Offline qualification build only. A single trusted writer and private directory.
//! No credential or network API. Implements the same storage boundary, not a planner.
use anyhow::{ensure, Result};
use cargo_kiri::Blob;
use std::{collections::BTreeMap, fs::{self, File}, io::Write, os::unix::fs::MetadataExt,
          path::{Path,PathBuf}, sync::atomic::{AtomicU64, Ordering::Relaxed}};

pub struct Remote {
    root: PathBuf,
    writer: bool,
    lookups: AtomicU64,
    reads: AtomicU64,
    attempts: AtomicU64,
    bytes: AtomicU64,
    uploads: AtomicU64,
}

impl Remote {
    pub fn private(root: PathBuf, writer: bool) -> Result<Self> {
        let meta = root.metadata()?;
        ensure!(root.is_absolute() && root.canonicalize()? == root && meta.is_dir() &&
            meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0, "private proof directory required");
        Ok(Self { root, writer, lookups: 0.into(), reads: 0.into(), attempts: 0.into(), bytes: 0.into(), uploads: 0.into() })
    }
    pub fn stats(&self) -> serde_json::Value {
        serde_json::json!({"backend":"private-disk", "rpcs":0, "wire_bytes":0,
            "lookup_attempts":self.lookups.load(Relaxed), "read_attempts":self.attempts.load(Relaxed), "object_reads":self.reads.load(Relaxed),
            "cas_download_bytes":self.bytes.load(Relaxed), "cas_upload_bytes":self.uploads.load(Relaxed)})
    }
    pub async fn lookup(&self, recipe: &Blob) -> Result<Option<Blob>> {
        recipe.validate()?;
        self.lookups.fetch_add(1,Relaxed);
        let path = self.root.join(format!("ac-{}",recipe.hash));
        if !path.try_exists()? { return Ok(None); }
        ensure!(path.symlink_metadata()?.is_file() && path.metadata()?.len() < 1024, "bad action index");
        let (expected,result): (Blob,Blob) = serde_json::from_slice(&fs::read(path)?)?;
        ensure!(expected == *recipe && result.size <= 96 << 20, "wrong action index");
        result.validate()?;
        Ok(Some(result))
    }
    pub async fn publish(&self, recipe: &Blob, manifest: &Blob, _scratch: &Path) -> Result<()> {
        ensure!(self.writer, "reader cannot publish");
        recipe.validate()?;
        manifest.validate()?;
        ensure!(self.root.join(&manifest.hash).is_file(), "missing metadata");
        let mut file = tempfile::NamedTempFile::new_in(&self.root)?;
        file.write_all(&serde_json::to_vec(&(recipe,manifest))?)?;
        file.persist(self.root.join(format!("ac-{}",recipe.hash)))?;
        Ok(())
    }
    pub async fn put(&self, files: &BTreeMap<Blob,PathBuf>) -> Result<()> {
        ensure!(self.writer, "reader cannot upload");
        for (key,src) in files {
            key.validate()?;
            let dest = self.root.join(&key.hash);
            if dest.try_exists()? { continue; }
            let mut file = tempfile::NamedTempFile::new_in(&self.root)?;
            std::io::copy(&mut File::open(src)?,file.as_file_mut())?;
            ensure!(Blob::read(file.reopen()?)? == *key, "changed input");
            file.persist(dest)?;
            self.uploads.fetch_add(key.size,Relaxed);
        }
        Ok(())
    }
    pub async fn fetch(&self, files: &BTreeMap<Blob,PathBuf>) -> Result<()> {
        for (key,dest) in files {
            self.attempts.fetch_add(1,Relaxed);
            key.validate()?;
            let src = self.root.join(&key.hash);
            let metadata = src.symlink_metadata()?;
            ensure!(metadata.is_file() && metadata.len() == key.size, "bad object shape");
            std::io::copy(&mut File::open(src)?,&mut File::create_new(dest)?)?;
            ensure!(Blob::read(File::open(dest)?)? == *key, "corrupt object");
            self.reads.fetch_add(1,Relaxed);
            self.bytes.fetch_add(key.size,Relaxed);
        }
        Ok(())
    }
}
