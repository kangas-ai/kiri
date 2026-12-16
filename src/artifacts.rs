//! Session-owned artifact generations. Never discover members by walking Cargo's live target.
//!
//! The session supplies the authenticated manifest pin and the *independent* expected
//! action and declaration list. For inputs, `producer` identifies a validated completed
//! Cargo artifact receipt (or a successful build-script receipt and its exact native
//! slot); it is not a hash guessed from a file in `deps`. Input qualification and store
//! authority are outside this module. A missing blob after admission is always an error.
use crate::{safe, Blob};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::{self, File, Permissions},
    io::{Read, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};
use tempfile::TempDir;

mod image;
mod target_view;
use crate::publish;
pub use image::SealedImage;
pub use target_view::TargetView;

const FORMAT: &str = "kiri/artifact-generation/1";
const MAX_RECORD: usize = 4 << 20;
const MAX_MEMBERS: usize = 512;
const MAX_MEMBER: u64 = 512 << 20;
const MAX_TOTAL: u64 = 2 << 30;
const MAX_FRAMES: usize = 4096;
const MAX_PROTOCOL: usize = 1 << 20;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Space {
    Rust,
    Native,
    Output,
}

/// The producer and logical slot are both part of a declaration. `name` is a
/// single file name, not a path or a host-supplied output destination.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Declaration {
    pub producer: Blob,
    pub space: Space,
    pub name: String,
    pub mode: u32,
}

impl Declaration {
    fn slot(&self) -> Result<PathBuf> {
        self.producer.validate()?;
        safe(&self.name)?;
        ensure!(
            self.name.len() <= 255 && !self.name.contains('/'),
            "invalid generation slot"
        );
        ensure!(
            matches!(self.mode, 0o600 | 0o644 | 0o700 | 0o755),
            "invalid generation mode"
        );
        let prefix = match self.space {
            Space::Rust => "deps",
            Space::Native => "native",
            Space::Output => "",
        };
        Ok(Path::new(prefix).join(&self.name))
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Member {
    pub declaration: Declaration,
    pub contents: Blob,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stream {
    Stdout,
    Stderr,
}

/// Exact bytes, including any newline. No parse/reformat/reordering at handoff.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Frame {
    pub stream: Stream,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    format: String,
    action: Blob,
    members: Vec<Member>,
    frames: Vec<Frame>,
}

impl Record {
    fn validate(&self) -> Result<()> {
        ensure!(self.format == FORMAT, "unsupported generation");
        self.action.validate()?;
        ensure!(
            (1..=MAX_MEMBERS).contains(&self.members.len()),
            "invalid member count"
        );
        let outputs = self.members[0].declaration.space == Space::Output;
        let mut total = 0;
        let mut slots = BTreeSet::new();
        for member in &self.members {
            let decl = &member.declaration;
            ensure!(
                (decl.space == Space::Output) == outputs,
                "mixed input/output generation"
            );
            ensure!(slots.insert(decl.slot()?), "duplicate generation slot");
            member.contents.validate()?;
            ensure!(member.contents.size <= MAX_MEMBER, "member too large");
            total += member.contents.size;
            ensure!(total <= MAX_TOTAL, "generation too large");
        }
        ensure!(
            outputs || self.frames.is_empty(),
            "input generation emitted diagnostics"
        );
        ensure!(self.frames.len() <= MAX_FRAMES, "too many frames");
        ensure!(
            self.frames.iter().map(|f| f.bytes.len()).sum::<usize>() <= MAX_PROTOCOL,
            "diagnostics too large"
        );
        Ok(())
    }
}

/// Encode observed completed outputs (writer) or a closed set of completed
/// producer receipts for the consumer view. The session, not the record,
/// identifies the trusted issuer and whether it is permitted to publish.
pub fn encode(action: Blob, members: Vec<Member>, frames: Vec<Frame>) -> Result<Vec<u8>> {
    let record = Record {
        format: FORMAT.to_owned(),
        action,
        members,
        frames,
    };
    record.validate()?;
    let bytes = serde_json::to_vec(&record)?;
    ensure!(bytes.len() <= MAX_RECORD, "record too large");
    Ok(bytes)
}

/// A directory in a private, supervisor-owned parent, not yet visible to tools.
/// No path or writable handle to staged members is exposed. Cannot be cloned.
pub struct VerifiedGeneration {
    stage: TempDir,
    record: Record,
    pin: Blob,
}

impl VerifiedGeneration {
    /// `scratch` is session-private and on the destination filesystem for install.
    /// Payload acquisition is deliberately by digest only. The caller must bound
    /// the fetched record to MAX_RECORD before allocating network buffers.
    pub fn prepare<R: Read>(
        scratch: &Path,
        pin: &Blob,
        bytes: &[u8],
        action: &Blob,
        expected: &[Declaration],
        fetch: impl FnMut(&Blob) -> Result<R>,
    ) -> Result<Self> {
        Self::stage(
            scratch,
            pin,
            bytes,
            action,
            |members| {
                members[0].declaration.space == Space::Output
                    && members.iter().map(|m| &m.declaration).eq(expected)
            },
            fetch,
        )
    }

    /// Unlike output slots, completed operands already have known contents.
    /// Require exactly the digests from their independently verified producer receipts.
    pub fn prepare_inputs<R: Read>(
        scratch: &Path,
        pin: &Blob,
        bytes: &[u8],
        action: &Blob,
        issued: &[Member],
        fetch: impl FnMut(&Blob) -> Result<R>,
    ) -> Result<Self> {
        Self::stage(
            scratch,
            pin,
            bytes,
            action,
            |members| members[0].declaration.space != Space::Output && members == issued,
            fetch,
        )
    }

    fn stage<R: Read>(
        scratch: &Path,
        pin: &Blob,
        bytes: &[u8],
        action: &Blob,
        declarations_match: impl FnOnce(&[Member]) -> bool,
        mut fetch: impl FnMut(&Blob) -> Result<R>,
    ) -> Result<Self> {
        ensure!(
            bytes.len() <= MAX_RECORD && &Blob::bytes(bytes) == pin,
            "generation record mismatch"
        );
        let record: Record = serde_json::from_slice(bytes)?;
        record.validate()?;
        ensure!(&record.action == action, "generation action mismatch");
        ensure!(
            declarations_match(&record.members),
            "generation declarations mismatch"
        );
        let stage = tempfile::Builder::new()
            .prefix(".kiri-generation-")
            .tempdir_in(scratch)?;
        if record.members[0].declaration.space != Space::Output {
            fs::create_dir(stage.path().join("deps"))?;
            fs::create_dir(stage.path().join("native"))?;
        }
        for m in &record.members {
            let mut out = File::create_new(stage.path().join(m.declaration.slot()?))?;
            let mut reader = fetch(&m.contents)?.take(m.contents.size + 1);
            let mut hash = Sha256::new();
            let mut buf = [0; 32768];
            let mut nbytes = 0;
            loop {
                let n = reader.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                nbytes += n as u64;
                ensure!(nbytes <= m.contents.size, "long generation payload");
                hash.update(&buf[..n]);
                out.write_all(&buf[..n])?;
            }
            ensure!(
                nbytes == m.contents.size && format!("{:x}", hash.finalize()) == m.contents.hash,
                "generation payload mismatch"
            );
            out.set_permissions(Permissions::from_mode(m.declaration.mode))?;
        }
        Ok(Self {
            stage,
            record,
            pin: pin.clone(),
        })
    }

    /// Commit every output as one no-replace rename. This is a new exclusively
    /// owned directory, never a file-by-file merge into a writable Cargo deps tree.
    /// Emission of the returned frames must wait for the consumer's validated binding.
    pub fn install_new(self, destination: &Path) -> Result<Installed> {
        ensure!(
            self.record.members[0].declaration.space == Space::Output,
            "not an output generation"
        );
        publish::rename_new(self.stage.path(), destination).context("commit output generation")?;
        Ok(Installed {
            frames: self.record.frames,
            pin: self.pin,
        })
    }
}

/// Receipt of successful all-or-nothing publication in the supervisor namespace.
/// This does not itself attest that a downstream process has opened the product.
pub struct Installed {
    frames: Vec<Frame>,
    pin: Blob,
}
impl Installed {
    pub fn frames(&self) -> &[Frame] {
        &self.frames
    }
    pub fn manifest(&self) -> &Blob {
        &self.pin
    }
}

/// Permission to acknowledge the *actual* Cargo output slots to a particular
/// session. Unlike [`Installed`], this type has no issuer on the current native
/// backend: Cargo and its subprocesses share a writable directory and UID.
/// A completed file in an unrelated private directory is not this capability.
///
/// A future namespace owner must bind every declared slot as a unit, retain
/// custody through the last consumer (not just through writing the ACK), and
/// stop issuing ACKs on cancellation. It may release custody only after all
/// dependents have exited. Do not construct this receipt from a path check.
///
/// ```compile_fail
/// use cargo_kiri::artifacts::{Installed, ConsumerBound};
/// fn staged_is_not_bound(staged: Installed) -> ConsumerBound { staged }
/// ```
pub struct ConsumerBound {
    occurrence: Blob,
    lease: std::sync::Arc<TargetView>,
    installed: Installed,
}

impl ConsumerBound {
    pub(crate) fn frames_for(&self, offer: &Blob) -> Result<&[Frame]> {
        ensure!(offer == &self.occurrence, "wrong consumer receipt");
        self.lease.frames_allowed(offer)?;
        Ok(self.installed.frames())
    }
}

#[cfg(test)]
mod tests;
