use super::wire as w;
use crate::{proto, Blob};
use prost::Message;
use std::collections::BTreeMap;

pub(super) const OUTPUT: &str = "fixture.o";
const LIB: &[u8] = include_bytes!("fixture/src/lib.rs");
const VALUE: &[u8] = include_bytes!("fixture/src/value.rs");

pub(super) struct Inputs {
    pub blobs: BTreeMap<Blob, Vec<u8>>,
    pub command: Blob,
    pub root: Blob,
    pub action: Blob,
}

pub(super) fn insert(blobs: &mut BTreeMap<Blob, Vec<u8>>, bytes: Vec<u8>) -> Blob {
    let digest = Blob::bytes(&bytes);
    blobs.insert(digest.clone(), bytes);
    digest
}

fn node(name: &str, digest: &Blob) -> w::Node {
    w::Node {
        name: name.into(),
        digest: Some(digest.into()),
    }
}

pub(super) fn fixture(platform: &w::Platform) -> Inputs {
    // No directory walk, environment forwarding, Cargo configuration or untrusted argv.
    build(
        platform,
        BTreeMap::from([("lib.rs", LIB), ("value.rs", VALUE)]),
    )
}

fn build(platform: &w::Platform, sources: BTreeMap<&str, &[u8]>) -> Inputs {
    let mut blobs = BTreeMap::new();
    let files = sources
        .into_iter()
        .map(|(name, bytes)| node(name, &insert(&mut blobs, bytes.to_vec())))
        .collect();
    let src = insert(
        &mut blobs,
        w::Directory {
            files,
            directories: vec![],
        }
        .encode_to_vec(),
    );
    let root = insert(
        &mut blobs,
        w::Directory {
            files: vec![],
            directories: vec![node("src", &src)],
        }
        .encode_to_vec(),
    );
    let arguments = [
        "/opt/rust/bin/rustc",
        "--sysroot=/opt/rust",
        "--edition=2021",
        "--crate-name=kiri_fixture",
        "--crate-type=lib",
        "--target=aarch64-unknown-linux-gnu",
        "-Cpanic=abort",
        "-Cdebuginfo=0",
        "-Copt-level=1",
        "-Cmetadata=kiri_fixture_v1",
        "--emit=obj",
        "src/lib.rs",
        "-o",
        OUTPUT,
    ]
    .into_iter()
    .map(String::from)
    .collect();
    finish(blobs, root, arguments, OUTPUT, platform)
}

pub(super) fn finish(
    mut blobs: BTreeMap<Blob, Vec<u8>>,
    root: Blob,
    arguments: Vec<String>,
    output: &str,
    platform: &w::Platform,
) -> Inputs {
    let command = insert(
        &mut blobs,
        proto::Command {
            arguments,
            output_paths: vec![output.into()],
        }
        .encode_to_vec(),
    );
    let action = insert(
        &mut blobs,
        w::Action {
            command_digest: Some((&command).into()),
            input_root_digest: Some((&root).into()),
            timeout: Some(w::Duration { seconds: 30 }),
            platform: Some(platform.clone()),
        }
        .encode_to_vec(),
    );
    Inputs {
        blobs,
        command,
        root,
        action,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_property_is_in_the_exact_action_not_the_command_or_input_tree() {
        let digest = "a".repeat(64);
        let old = w::Platform {
            properties: vec![w::Property {
                name: "container-image".into(),
                value: "image".into(),
            }],
        };
        let oci = fixture(&w::Platform::oci("image"));
        assert_eq!(oci.action, fixture(&old).action);
        let sdk = w::Platform::sdk(&digest);
        let p = fixture(&sdk);
        let a = w::Action::decode(p.blobs[&p.action].as_slice()).unwrap();
        assert_eq!(a.platform.unwrap(), sdk);
        assert_eq!(p.command, oci.command);
        assert_eq!(p.root, oci.root);
        assert_ne!(p.action, oci.action);
        assert_ne!(p.action, fixture(&w::Platform::sdk(&"b".repeat(64))).action);
    }

    #[test]
    fn closure_is_canonical_and_resolves_to_rustc_and_only_the_fixture() {
        let plan = fixture(&w::Platform::oci("image-a"));
        assert_eq!(
            plan.action,
            build(
                &w::Platform::oci("image-a"),
                BTreeMap::from([("value.rs", VALUE), ("lib.rs", LIB)])
            )
            .action
        );
        assert_ne!(plan.action, fixture(&w::Platform::oci("image-b")).action);
        assert_ne!(
            plan.root,
            build(
                &w::Platform::oci("image-a"),
                BTreeMap::from([("value.rs", LIB), ("lib.rs", LIB)])
            )
            .root
        );
        for (digest, bytes) in &plan.blobs {
            assert_eq!(digest, &Blob::bytes(bytes));
        }
        assert_eq!(plan.blobs.len(), 6);
        let action = w::Action::decode(plan.blobs[&plan.action].as_slice()).unwrap();
        assert_eq!(
            proto::Digest::parse(action.input_root_digest).unwrap(),
            plan.root
        );
        assert_eq!(
            proto::Digest::parse(action.command_digest).unwrap(),
            plan.command
        );
        assert_eq!(action.platform.unwrap().properties[0].value, "image-a");
        let cmd = proto::Command::decode(plan.blobs[&plan.command].as_slice()).unwrap();
        assert_eq!(cmd.arguments[0], "/opt/rust/bin/rustc");
        assert_eq!(cmd.output_paths, [OUTPUT]);
        let root = w::Directory::decode(plan.blobs[&plan.root].as_slice()).unwrap();
        assert!(root.files.is_empty());
        assert_eq!(root.directories.len(), 1);
        assert_eq!(root.directories[0].name, "src");
        let src = proto::Digest::parse(root.directories[0].digest.clone()).unwrap();
        let dir = w::Directory::decode(plan.blobs[&src].as_slice()).unwrap();
        assert!(dir.directories.is_empty());
        assert_eq!(dir.files.len(), 2);
        for (file, (name, bytes)) in dir.files.iter().zip([("lib.rs", LIB), ("value.rs", VALUE)]) {
            assert_eq!(file.name, name);
            let b = proto::Digest::parse(file.digest.clone()).unwrap();
            assert_eq!(plan.blobs[&b], bytes);
        }
    }
}
