//! Shared mTLS setup. Callers independently select a policy directory and role.
use anyhow::{ensure, Result};
use std::{fs, os::unix::fs::MetadataExt, path::Path, time::Duration};
use tonic::transport::{Certificate, Channel, ClientTlsConfig, Endpoint, Identity};

pub fn operator_file(root: &Path, file: &str) -> Result<Vec<u8>> {
    ensure!(
        matches!(file, "policy.json" | "ca.pem" | "client.pem" | "client.key")
            || (cfg!(all(
                feature = "remote-execution",
                not(feature = "offline-proof")
            )) && matches!(file, "sdk-route.json" | "cargo-observation.json")),
        "unknown operator file"
    );
    trusted_bytes(&root.join(file), 128 * 1024, file == "client.key")
}

pub(crate) fn trusted_bytes(path: &Path, limit: u64, secret: bool) -> Result<Vec<u8>> {
    ensure!(path.canonicalize()? == path, "policy alias");
    for node in path.ancestors() {
        let meta = node.symlink_metadata()?;
        ensure!(
            meta.uid() == 0 && meta.mode() & 0o022 == 0,
            "untrusted policy"
        );
    }
    let meta = path.metadata()?;
    ensure!(meta.is_file() && meta.len() < limit, "bad policy input");
    if secret {
        ensure!(meta.mode() & 0o007 == 0, "public key material");
    }
    Ok(fs::read(path)?)
}

pub(crate) async fn channel(
    endpoint: &str,
    domain: &str,
    ca: Vec<u8>,
    cert: Vec<u8>,
    private_key: Vec<u8>,
) -> Result<Channel> {
    ensure!(
        endpoint.starts_with("https://") && !endpoint.contains('@') && !domain.is_empty(),
        "authenticated endpoint required"
    );
    let tls = ClientTlsConfig::new()
        .domain_name(domain.to_owned())
        .ca_certificate(Certificate::from_pem(ca))
        .identity(Identity::from_pem(cert, private_key));
    Ok(Endpoint::from_shared(endpoint.to_string())?
        .connect_timeout(Duration::from_secs(12))
        .http2_adaptive_window(true)
        .tls_config(tls)?
        .connect()
        .await?)
}
