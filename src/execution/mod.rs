//! Feature-gated, fixed rustc fixture only. No Cargo request can select this path.
mod action;
mod cache;
mod cargo_budget;
mod cargo_final;
mod graph;
pub use graph::{run_graph, Variant};
mod stream;
mod wire;

use crate::{auth, remote::Remote, Blob};
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::time::timeout;
use tonic::codegen::http::Uri;

const ROOT: &str = "/etc/kiri-rustc-re";
const IO_LIMIT: Duration = Duration::from_secs(30);

#[derive(Clone, Copy)]
pub enum Trial {
    Execute,
    Warm,
    ExpectCacheHit,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    endpoint: String,
    domain: String,
    instance: String,
    worker_image: Option<String>,
    worker_sdk_sha256: Option<String>,
    expected_object: Blob,
    graph: Option<graph::Pins>,
    cargo_final: Option<CargoPins>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CargoPins {
    // Independently reviewed frozen recipe inventory; never learned from a worker.
    ring_objects: Option<BTreeMap<String, String>>,
    observation: Blob,
    // Absent while preparing independent controls; neither alone authorizes execution.
    action: Option<Blob>,
    executable: Option<Blob>,
}

// Independently installed by the operator only after verifying the immutable SDK and
// exact-match scheduler route. This is a local prerequisite, not remote attestation.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SdkRoute {
    endpoint: String,
    domain: String,
    instance: String,
    verified_sdk_sha256: String,
    properties: Vec<wire::Property>,
}

impl Policy {
    fn validate(&self, route: Option<&SdkRoute>) -> Result<wire::Platform> {
        let uri: Uri = self.endpoint.parse()?;
        ensure!(
            uri.scheme_str() == Some("https")
                && uri.host() == Some(self.domain.as_str())
                && !self.domain.is_empty()
                && !self.endpoint.contains('@')
                && uri.query().is_none()
                && matches!(uri.path(), "" | "/"),
            "dedicated TLS authority required"
        );
        let segment = |s: &str| {
            !matches!(s, "" | "." | "..")
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        };
        ensure!(
            self.instance.len() <= 255 && self.instance.split('/').all(segment),
            "invalid execution instance"
        );
        let platform = match (
            self.worker_image.as_deref(),
            self.worker_sdk_sha256.as_deref(),
        ) {
            (Some(image), None) => {
                ensure!(
                    self.instance.ends_with("/rustc-exec"),
                    "dedicated OCI instance required"
                );
                let (repo, digest) = image
                    .strip_prefix("docker://")
                    .and_then(|s| s.split_once("@sha256:"))
                    .context("immutable worker image required")?;
                ensure!(
                    repo.len() <= 255 && repo.contains('/') && repo.split('/').all(segment),
                    "invalid worker image"
                );
                Blob {
                    hash: digest.to_owned(),
                    size: 0,
                }
                .validate()?;
                wire::Platform::oci(image)
            }
            (None, Some(digest)) => {
                Blob {
                    hash: digest.into(),
                    size: 0,
                }
                .validate()?;
                ensure!(
                    self.instance.ends_with("/rustc-sdk-exec"),
                    "separate SDK execution instance required"
                );
                let platform = wire::Platform::sdk(digest);
                let route = route.context("missing verified SDK route")?;
                ensure!(
                    route.endpoint == self.endpoint
                        && route.domain == self.domain
                        && route.instance == self.instance
                        && route.verified_sdk_sha256 == digest
                        && route.properties == platform.properties,
                    "SDK route mismatch"
                );
                platform
            }
            _ => anyhow::bail!("exactly one worker identity required"),
        };
        self.expected_object.validate()?;
        ensure!(
            (1..=512 * 1024).contains(&self.expected_object.size),
            "invalid control object size"
        );
        Ok(platform)
    }
}

fn operator_file(name: &str) -> Result<Vec<u8>> {
    auth::operator_file(Path::new(ROOT), name)
}

fn load_policy() -> Result<(Policy, wire::Platform)> {
    ensure!(
        cfg!(all(target_os = "linux", target_arch = "aarch64")) && unsafe { libc::geteuid() } != 0,
        "requires unprivileged Linux/aarch64"
    );
    let policy: Policy =
        serde_json::from_slice(&operator_file("policy.json").context("load execution policy")?)
            .context("decode execution policy")?;
    let route = if policy.worker_sdk_sha256.is_some() {
        Some(
            serde_json::from_slice(
                &operator_file("sdk-route.json").context("load provisioned SDK route")?,
            )
            .context("decode provisioned SDK route")?,
        )
    } else {
        None
    };
    let platform = policy
        .validate(route.as_ref())
        .context("validate execution policy and route")?;
    Ok((policy, platform))
}

async fn connect(policy: &Policy) -> Result<tonic::transport::Channel> {
    timeout(
        IO_LIMIT,
        auth::channel(
            &policy.endpoint,
            &policy.domain,
            operator_file("ca.pem").context("load execution CA")?,
            operator_file("client.pem").context("load execution identity")?,
            operator_file("client.key").context("load execution key")?,
        ),
    )
    .await
    .context("connect deadline")?
    .context("connect execution endpoint")
}

async fn stage(cas: &Remote, dir: &Path, inputs: &action::Inputs) -> Result<()> {
    upload(cas, staged_paths(dir, &inputs.blobs)?).await
}

fn staged_paths(dir: &Path, blobs: &BTreeMap<Blob, Vec<u8>>) -> Result<BTreeMap<Blob, PathBuf>> {
    let mut files = BTreeMap::new();
    for (blob, bytes) in blobs {
        let path = dir.join(&blob.hash);
        fs::write(&path, bytes)?;
        files.insert(blob.clone(), path);
    }
    Ok(files)
}

async fn upload(cas: &Remote, files: BTreeMap<Blob, PathBuf>) -> Result<()> {
    timeout(IO_LIMIT, cas.put(&files))
        .await
        .context("upload deadline")?
}

pub async fn run(trial: Trial) -> Result<Value> {
    let (policy, platform) = load_policy()?;
    let inputs = action::fixture(&platform);
    let spec = stream::Spec::single(trial, &policy.expected_object);
    resolve_single(
        &policy,
        platform,
        inputs,
        spec,
        matches!(trial, Trial::ExpectCacheHit),
    )
    .await
}

/// One final link only. Plan is local and never connects; execute has no fallback.
pub async fn cargo_final(execute: bool) -> Result<Value> {
    let (policy, platform) = load_policy()?;
    let sdk = policy
        .worker_sdk_sha256
        .as_deref()
        .context("Cargo requires verified SDK route")?;
    let pins = policy
        .cargo_final
        .as_ref()
        .context("missing Cargo approval")?;
    let bytes =
        operator_file("cargo-observation.json").context("load reviewed Cargo observation")?;
    ensure!(
        Blob::bytes(&bytes) == pins.observation,
        "Cargo observation mismatch"
    );
    let observation: cargo_final::Observation =
        serde_json::from_slice(&bytes).context("decode Cargo observation")?;
    drop(bytes);
    observation
        .approve_objects(pins.ring_objects.as_ref())
        .context("verify seeded ring object catalogue")?;
    let inputs = observation
        .build_bounded(&platform, sdk, |digest, cap| {
            auth::trusted_bytes(
                &Path::new(ROOT).join("cargo-blobs").join(digest),
                cap as u64,
                false,
            )
        })
        .context("construct reviewed Cargo action")?;
    if !execute {
        return Ok(
            json!({"scope":"cargo-final-link-plan", "command":inputs.command, "action":inputs.action, "input_root":inputs.root,
            "arguments":observation.arguments(sdk)?, "observation":pins.observation, "action_platform":platform.properties}),
        );
    }
    ensure!(
        pins.action.as_ref() == Some(&inputs.action),
        "Cargo action not approved"
    );
    let pin = pins
        .executable
        .as_ref()
        .context("missing executable control")?;
    pin.validate()?;
    ensure!(
        (1..=256 << 20).contains(&pin.size),
        "invalid executable size"
    );
    let spec = stream::Spec {
        path: cargo_final::OUTPUT,
        pin,
        skip: true,
        graph: false,
        executable: true,
    };
    let mut result = resolve_single(&policy, platform, inputs, spec, false).await?;
    result["scope"] = json!("cargo-final-link-prebuilt-dependencies");
    result["observation"] = json!(pins.observation);
    Ok(result)
}

async fn resolve_single(
    policy: &Policy,
    platform: wire::Platform,
    inputs: action::Inputs,
    spec: stream::Spec<'_>,
    expect_hit: bool,
) -> Result<Value> {
    let tmp = tempfile::Builder::new()
        .prefix("kiri-re-")
        .tempdir_in("/var/tmp")
        .context("allocate scratch")?;
    let channel = connect(policy).await?;
    let cas = Remote::from_channel(channel.clone(), &policy.instance, true);
    let dest = tmp.path().join("verified-object");
    let view = cache::View {
        cas: &cas,
        final_path: Some(&dest),
    };
    let (storage, dir, action, scope) = (&cas, tmp.path(), &inputs.action, &policy.instance);
    let blobs = inputs.blobs;
    let (output, evidence) = cache::resolve(&view, &inputs.action, spec, |spec| async move {
        let files = staged_paths(dir, &blobs)?;
        drop(blobs); // put reads from disk; never retain the closure during upload.
        upload(storage, files).await?;
        stream::execute_spec(channel, scope, action, spec).await
    })
    .await
    .context("resolve execution action")?;
    let submitted = evidence.server_cached_result.is_some();
    if submitted {
        // A client hit was already fetched and verified in private scratch by View::usable.
        let files = BTreeMap::from([(output.clone(), dest)]);
        timeout(IO_LIMIT, cas.fetch(&files))
            .await
            .context("download deadline")?
            .context("verify CAS output")?;
    }
    ensure!(
        !expect_hit || evidence.server_cached_result != Some(false),
        "expected cache hit"
    );
    Ok(
        json!({"outcome":evidence.outcome(), "resolution":evidence, "execute_calls":u32::from(submitted),
              "physical_worker_starts":null, "worker_image":policy.worker_image, "instance":policy.instance,
              "action_platform":platform.properties,
              "command":inputs.command, "input_root":inputs.root, "action":inputs.action,
              "output_path":spec.path, "verified_output":output, "cas":cas.stats()}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> Policy {
        Policy {
            endpoint: "https://worker.example:443".into(),
            domain: "worker.example".into(),
            instance: "trial/rustc-exec".into(),
            worker_image: Some(format!(
                "docker://registry.example/sdk@sha256:{}",
                "a".repeat(64)
            )),
            worker_sdk_sha256: None,
            expected_object: Blob::bytes(b"control"),
            graph: None,
            cargo_final: None,
        }
    }

    #[test]
    fn sdk_selection_requires_exact_independently_provisioned_route() {
        let digest = "1".repeat(64);
        let p = Policy {
            instance: "trial/rustc-sdk-exec".into(),
            worker_image: None,
            worker_sdk_sha256: Some(digest.clone()),
            ..policy()
        };
        let route = || SdkRoute {
            endpoint: p.endpoint.clone(),
            domain: p.domain.clone(),
            instance: p.instance.clone(),
            verified_sdk_sha256: digest.clone(),
            properties: wire::Platform::sdk(&digest).properties,
        };
        let expected = vec![wire::Property {
            name: "kiri-sdk-sha256".into(),
            value: digest.clone(),
        }];
        assert_eq!(p.validate(Some(&route())).unwrap().properties, expected);
        assert!(p.validate(None).is_err());
        for bad in [
            SdkRoute {
                domain: "other.example".into(),
                ..route()
            },
            SdkRoute {
                endpoint: "https://worker.example:444".into(),
                ..route()
            },
            SdkRoute {
                instance: "another/rustc-sdk-exec".into(),
                ..route()
            },
            SdkRoute {
                verified_sdk_sha256: "2".repeat(64),
                ..route()
            },
            SdkRoute {
                properties: wire::Platform::oci(&digest).properties,
                ..route()
            },
            SdkRoute {
                properties: wire::Platform::sdk(&"2".repeat(64)).properties,
                ..route()
            },
            SdkRoute {
                properties: vec![expected[0].clone(), expected[0].clone()],
                ..route()
            },
        ] {
            assert!(p.validate(Some(&bad)).is_err());
        }
        let r = route();
        assert!(Policy {
            instance: "trial/rustc-sdk-exec".into(),
            ..policy()
        }
        .validate(None)
        .is_err());
        assert!(Policy {
            worker_sdk_sha256: Some(digest.clone()),
            ..policy()
        }
        .validate(Some(&r))
        .is_err());
        assert!(Policy {
            worker_image: None,
            ..policy()
        }
        .validate(None)
        .is_err());
        for name in ["trial/rustc-exec", "trial/cargo-demand", "rustc-sdk-exec"] {
            let wrong = Policy {
                instance: name.into(),
                worker_image: None,
                worker_sdk_sha256: Some(digest.clone()),
                ..policy()
            };
            assert!(wrong
                .validate(Some(&SdkRoute {
                    instance: name.into(),
                    ..route()
                }))
                .is_err());
        }
        assert!(Policy {
            worker_sdk_sha256: Some("sdk:latest".into()),
            ..p
        }
        .validate(Some(&r))
        .is_err());
    }

    #[test]
    fn execution_policy_rejects_storage_scope_mutable_worker_and_bad_control() {
        assert!(policy().validate(None).is_ok());
        for scope in [
            "trial/cargo-demand",
            "rustc-exec",
            "/rustc-exec",
            "trial/../rustc-exec",
            "a//rustc-exec",
        ] {
            assert!(Policy {
                instance: scope.into(),
                ..policy()
            }
            .validate(None)
            .is_err());
        }
        for image in [
            "rust:latest",
            "docker://registry.example/sdk:stable",
            "docker://registry.example/sdk@sha256:123",
        ] {
            assert!(Policy {
                worker_image: Some(image.into()),
                ..policy()
            }
            .validate(None)
            .is_err());
        }
        for uri in [
            "http://worker.example",
            "https://elsewhere",
            "https://u@worker.example",
            "https://worker.example/p",
            "https://worker.example/?q",
        ] {
            assert!(Policy {
                endpoint: uri.into(),
                ..policy()
            }
            .validate(None)
            .is_err());
        }
        assert!(Policy {
            expected_object: Blob::bytes(b""),
            ..policy()
        }
        .validate(None)
        .is_err());
    }
}
