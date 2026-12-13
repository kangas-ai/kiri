//! Storage-only REAPI. One persistent authenticated channel; no execution client.
use crate::{proto as p, Blob};
use anyhow::{anyhow, ensure, Result};
use futures_util::{stream, StreamExt, TryStreamExt};
use prost::Message;
use sha2::{Digest, Sha256};
use std::{collections::{BTreeMap, BTreeSet}, fs, io::Read, path::{Path, PathBuf},
          sync::atomic::{AtomicU64, Ordering::Relaxed}, time::Duration};
use tokio::{fs::File, io::{AsyncReadExt, AsyncWriteExt}};
use tonic::{client::Grpc, codec::ProstCodec, codegen::http::uri::PathAndQuery,
            transport::{Certificate, Channel, ClientTlsConfig, Endpoint, Identity}, Code, Request};

const MAX_BATCH: u64 = 3 << 20;
const SMALL: u64 = 512 << 10;
const WINDOW: usize = 8;
const TIMEOUT: Duration = Duration::from_secs(600);
const GET: &str = "/build.bazel.remote.execution.v2.ActionCache/GetActionResult";
const UPDATE: &str = "/build.bazel.remote.execution.v2.ActionCache/UpdateActionResult";
const FIND: &str = "/build.bazel.remote.execution.v2.ContentAddressableStorage/FindMissingBlobs";
const BATCH_GET: &str = "/build.bazel.remote.execution.v2.ContentAddressableStorage/BatchReadBlobs";
const BATCH_PUT: &str = "/build.bazel.remote.execution.v2.ContentAddressableStorage/BatchUpdateBlobs";

pub struct Remote {
    channel: Channel,
    scope: String,
    writer: bool,
    calls: AtomicU64,
    uploaded: AtomicU64,
    downloaded: AtomicU64,
}

fn batches(keys: impl IntoIterator<Item=Blob>) -> Vec<Vec<Blob>> {
    let mut result = Vec::new();
    let mut batch = Vec::new();
    let mut total = 0;
    for key in keys {
        if key.size > SMALL { result.push(vec![key]); continue; }
        if total + key.size > MAX_BATCH || batch.len() == 128 {
            result.push(std::mem::take(&mut batch));
            total = 0;
        }
        total += key.size;
        batch.push(key);
    }
    if !batch.is_empty() { result.push(batch); }
    result.sort_by_key(|v| std::cmp::Reverse(v.iter().map(|b| b.size).sum::<u64>()));
    result
}

// Recipe index, not a claim that the recipe itself is remotely executable.
fn index(recipe: &Blob) -> (Blob, [Vec<u8>; 3]) {
    let empty = Vec::new();
    let command = p::Command {
        arguments: vec!["kiri-index-v1".into(), recipe.hash.clone(), recipe.size.to_string()],
        output_paths: vec!["manifest".into()],
    }.encode_to_vec();
    let action = p::Action { command: Some((&Blob::bytes(&command)).into()),
        root: Some((&Blob::bytes(&empty)).into()) }.encode_to_vec();
    (Blob::bytes(&action), [empty, command, action])
}

fn extract(result: p::ActionResult) -> Result<Blob> {
    ensure!(result.exit == 0 && result.files.len() == 1, "bad action result");
    let file = result.files.into_iter().next().unwrap();
    ensure!(file.path == "manifest", "bad manifest path");
    let digest = p::Digest::parse(file.digest)?;
    ensure!(digest.size <= 96 << 20, "manifest too large");
    Ok(digest)
}

fn session_id() -> Result<String> {
    let mut bytes = [0; 16];
    fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    bytes[6] = (bytes[6] & 15) | 64;
    bytes[8] = (bytes[8] & 63) | 128;
    let s = format!("{:032x}", u128::from_be_bytes(bytes));
    Ok(format!("{}-{}-{}-{}-{}", &s[..8], &s[8..12], &s[12..16], &s[16..20], &s[20..]))
}

impl Remote {
    pub async fn connect(endpoint: &str, domain: &str, scope: &str, writer: bool,
                         ca: Vec<u8>, cert: Vec<u8>, private_key: Vec<u8>) -> Result<Self> {
        ensure!(endpoint.starts_with("https://") && !endpoint.contains('@') && !domain.is_empty(),
                "authenticated cache endpoint required");
        let tls = ClientTlsConfig::new().domain_name(domain.to_owned())
            .ca_certificate(Certificate::from_pem(ca)).identity(Identity::from_pem(cert, private_key));
        let channel = Endpoint::from_shared(endpoint.to_string())?.connect_timeout(Duration::from_secs(12))
            .http2_adaptive_window(true).tls_config(tls)?.connect().await?;
        Ok(Self { channel, scope: scope.to_owned(), writer, calls: 0.into(), uploaded: 0.into(), downloaded: 0.into() })
    }
    pub fn stats(&self) -> serde_json::Value {
        serde_json::json!({"rpcs":self.calls.load(Relaxed), "cas_upload_bytes":self.uploaded.load(Relaxed),
            "cas_download_bytes":self.downloaded.load(Relaxed), "wire_bytes":null})
    }
    async fn grpc(&self) -> Result<Grpc<Channel>> {
        let mut g = Grpc::new(self.channel.clone()).max_decoding_message_size(16 << 20);
        g.ready().await.map_err(|_| anyhow!("storage unavailable"))?;
        self.calls.fetch_add(1, Relaxed);
        Ok(g)
    }
    async fn unary<I, O>(&self, path: &'static str, input: I) -> Result<O>
    where I: Message + Send + Sync + 'static, O: Message + Default + Send + Sync + 'static {
        let mut req = Request::new(input);
        req.set_timeout(TIMEOUT);
        let mut g = self.grpc().await?;
        let reply = tokio::time::timeout(TIMEOUT, g.unary(req, PathAndQuery::from_static(path),
                                                           ProstCodec::<I, O>::default())).await??;
        Ok(reply.into_inner())
    }
    pub async fn lookup(&self, recipe: &Blob) -> Result<Option<Blob>> {
        recipe.validate()?;
        let req = p::Get { instance: self.scope.clone(), action: Some((&index(recipe).0).into()) };
        match self.unary(GET, req).await {
            Ok(value) => Ok(Some(extract(value)?)),
            Err(e) if e.downcast_ref::<tonic::Status>().is_some_and(|s| s.code() == Code::NotFound) => Ok(None),
            Err(e) => Err(e),
        }
    }
    /// Called only after all referenced payloads were accepted by CAS.
    pub async fn publish(&self, recipe: &Blob, manifest: &Blob, tmp: &Path) -> Result<()> {
        ensure!(self.writer, "reader cannot publish");
        recipe.validate()?;
        manifest.validate()?;
        let (action, parts) = index(recipe);
        let mut objects = BTreeMap::new();
        for part in parts {
            let b = Blob::bytes(&part);
            let path = tmp.join(&b.hash);
            fs::write(&path, part)?;
            objects.insert(b, path);
        }
        self.put(&objects).await?;
        let result = p::ActionResult { files: vec![p::OutputFile { path: "manifest".into(),
            digest: Some(manifest.into()) }], exit: 0 };
        let ack = self.unary(UPDATE, p::Update { instance: self.scope.clone(),
            action: Some((&action).into()), result: Some(result) }).await?;
        ensure!(extract(ack)? == *manifest, "AC publication mismatch");
        Ok(())
    }
    fn many(&self, keys: &[Blob]) -> p::Many {
        p::Many { instance: self.scope.clone(), digests: keys.iter().map(Into::into).collect() }
    }
    pub async fn put(&self, files: &BTreeMap<Blob, PathBuf>) -> Result<()> {
        ensure!(self.writer, "reader cannot upload");
        for key in files.keys() { key.validate()?; }
        let keys: Vec<_> = files.keys().cloned().collect();
        let groups: Vec<Vec<Blob>> = stream::iter(keys.chunks(512)).map(|chunk| async move {
            let missing: p::Missing = self.unary(FIND, self.many(chunk)).await?;
            let mut selected = BTreeSet::new();
            for d in missing.digests {
                let key = p::Digest::parse(Some(d))?;
                ensure!(chunk.binary_search(&key).is_ok() && selected.insert(key), "bad missing set");
            }
            Ok::<_, anyhow::Error>(selected.into_iter().collect())
        }).buffer_unordered(WINDOW).try_collect().await?;
        stream::iter(batches(groups.into_iter().flatten())).map(|chunk| async move {
            if chunk[0].size > SMALL {
                let key = &chunk[0];
                return tokio::time::timeout(TIMEOUT, self.upload(key, &files[key])).await?;
            }
            let mut pending = BTreeSet::new();
            let mut items = Vec::new();
            for b in chunk {
                let data = tokio::fs::read(&files[&b]).await?;
                ensure!(Blob::bytes(&data) == b, "input changed");
                items.push(p::WriteItem { digest: Some((&b).into()), data });
                pending.insert(b);
            }
            let ack: p::BatchUpdateResponse = self.unary(BATCH_PUT,
                p::BatchUpdate { instance: self.scope.clone(), items }).await?;
            for item in ack.items {
                let key = p::Digest::parse(item.digest)?;
                ensure!(pending.remove(&key) && item.status.is_some_and(|s| s.code == 0), "upload refused");
                self.uploaded.fetch_add(key.size, Relaxed);
            }
            ensure!(pending.is_empty(), "incomplete upload");
            Ok(())
        }).buffer_unordered(WINDOW).try_collect::<Vec<_>>().await?;
        Ok(())
    }
    async fn upload(&self, b: &Blob, source: &Path) -> Result<()> {
        let resource = format!("{}/uploads/{}/blobs/{}/{}", self.scope, session_id()?, b.hash, b.size);
        let mut file = File::open(source).await?;
        let (tx, rx) = tokio::sync::mpsc::channel::<p::Write>(2);
        let feed = async {
            let mut offset = 0;
            let mut h = Sha256::new();
            while offset < b.size {
                let mut data = vec![0; (b.size - offset).min(256 << 10) as usize];
                file.read_exact(&mut data).await?;
                h.update(&data);
                let end = offset + data.len() as u64;
                if end == b.size {
                    ensure!(format!("{:x}", h.clone().finalize()) == b.hash, "input changed");
                }
                tx.send(p::Write { resource: resource.clone(), offset: offset as i64,
                    finish: end == b.size, data }).await.map_err(|_| anyhow!("upload interrupted"))?;
                offset = end;
            }
            drop(tx);
            Ok::<(), anyhow::Error>(())
        };
        let send = async {
            let response = self.grpc().await?.client_streaming(
                Request::new(tokio_stream::wrappers::ReceiverStream::new(rx)),
                PathAndQuery::from_static("/google.bytestream.ByteStream/Write"),
                ProstCodec::<p::Write, p::Written>::default()).await?.into_inner();
            ensure!(response.committed == b.size as i64, "short upload");
            Ok::<(), anyhow::Error>(())
        };
        tokio::try_join!(feed, send)?;
        self.uploaded.fetch_add(b.size, Relaxed);
        Ok(())
    }
    /// Coalesce duplicate digests before dispatch. All files remain in unpublished scratch.
    pub async fn fetch(&self, files: &BTreeMap<Blob, PathBuf>) -> Result<()> {
        for key in files.keys() { key.validate()?; }
        stream::iter(batches(files.keys().cloned())).map(|chunk| async move {
            if chunk[0].size > SMALL {
                let key = &chunk[0];
                return tokio::time::timeout(TIMEOUT, self.download(key, &files[key])).await?;
            }
            let response: p::BatchReadResponse = self.unary(BATCH_GET, self.many(&chunk)).await?;
            let mut pending: BTreeSet<_> = chunk.into_iter().collect();
            for item in response.items {
                let b = p::Digest::parse(item.digest)?;
                ensure!(pending.remove(&b) && item.status.is_some_and(|s| s.code == 0) && item.compressor == 0
                        && Blob::bytes(&item.data) == b, "invalid batch object");
                let mut file = File::options().create_new(true).write(true).open(&files[&b]).await?;
                file.write_all(&item.data).await?;
                file.flush().await?;
                self.downloaded.fetch_add(b.size, Relaxed);
            }
            ensure!(pending.is_empty(), "incomplete batch");
            Ok(())
        }).buffer_unordered(WINDOW).try_collect::<Vec<_>>().await?;
        Ok(())
    }
    async fn download(&self, b: &Blob, dest: &Path) -> Result<()> {
        let resource = format!("{}/blobs/{}/{}", self.scope, b.hash, b.size);
        let mut chunks = self.grpc().await?.server_streaming(Request::new(p::Read { resource }),
            PathAndQuery::from_static("/google.bytestream.ByteStream/Read"),
            ProstCodec::<p::Read, p::Chunk>::default()).await?.into_inner();
        let mut file = File::options().create_new(true).write(true).open(dest).await?;
        let mut h = Sha256::new();
        let mut size = 0;
        while let Some(chunk) = chunks.message().await? {
            size += chunk.data.len() as u64;
            ensure!(size <= b.size && !chunk.data.is_empty(), "invalid stream");
            h.update(&chunk.data);
            file.write_all(&chunk.data).await?;
            self.downloaded.fetch_add(chunk.data.len() as u64, Relaxed);
        }
        ensure!(size == b.size && format!("{:x}", h.finalize()) == b.hash, "corrupt stream");
        file.flush().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn batch_limits_include_count_and_bytes() {
        let groups = batches((0..400).map(|i| Blob { hash: format!("{i:064x}"),
                            size: match i { 0..=200 => 5, 201..=398 => SMALL, _ => SMALL + 1 } }));
        assert_eq!(groups.iter().map(Vec::len).sum::<usize>(), 400);
        for group in groups {
            assert!(group.len() <= 128);
            assert!(group.len() == 1 || group.iter().map(|b| b.size).sum::<u64>() <= MAX_BATCH);
        }
    }
    #[test]
    fn index_binds_recipe_and_ignores_no_failure() {
        assert_ne!(index(&Blob::bytes(b"a")).0, index(&Blob::bytes(b"b")).0);
        assert!(extract(p::ActionResult { files: vec![], exit: 1 }).is_err());
    }
}
