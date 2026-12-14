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
    let (limit, private) = operator_limits(file);
    trusted_bytes(&root.join(file), limit, private)
}

// Inclusive limits. Preserve the former strict <128 KiB for non-observations.
fn operator_limits(file: &str) -> (u64, bool) {
    if file == "cargo-observation.json" {
        (1 << 20, true)
    } else {
        ((128 << 10) - 1, file == "client.key")
    }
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
    ensure!(meta.is_file() && meta.len() <= limit, "bad policy input");
    if secret {
        ensure!(meta.mode() & 0o007 == 0, "public operator material");
    }
    // Never use read_to_end: growth after admission must not allocate or read
    // beyond the smaller of the remaining session budget and the per-file cap.
    let mut file = fs::File::open(path)?;
    let mut bytes = vec![0; usize::try_from(meta.len())?];
    std::io::Read::read_exact(&mut file, &mut bytes)?;
    ensure!(
        file.metadata()?.len() == meta.len(),
        "operator file changed"
    );
    Ok(bytes)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_observation_gets_a_larger_private_file_allowance() {
        assert_eq!(operator_limits("cargo-observation.json"), (1 << 20, true));
        assert_eq!(operator_limits("policy.json"), ((128 << 10) - 1, false));
        assert_eq!(operator_limits("client.key"), ((128 << 10) - 1, true));
    }
}
