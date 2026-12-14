use super::{action::OUTPUT, wire as w, Trial};
use crate::{proto::Digest, Blob};
use anyhow::{anyhow, ensure, Context, Result};
use futures_util::{Stream, StreamExt};
use prost::Message;
use std::time::Duration;
use tokio::time::{sleep, timeout};
use tonic::{
    client::Grpc, codec::ProstCodec, codegen::http::uri::PathAndQuery, transport::Channel, Code,
    Request, Status, Streaming,
};

const EXECUTE: &str = "/build.bazel.remote.execution.v2.Execution/Execute";
const WAIT: &str = "/build.bazel.remote.execution.v2.Execution/WaitExecution";
const MAX_WAITS: u32 = 3;
const IDLE: Duration = Duration::from_secs(20);
pub(super) const SESSION: Duration = Duration::from_secs(120);
const RESPONSE: &str = "build.bazel.remote.execution.v2.ExecuteResponse";
const METADATA: &str = "build.bazel.remote.execution.v2.ExecuteOperationMetadata";

enum Call {
    Execute(w::Execute),
    Wait(w::Wait),
}
trait Streams {
    type Updates: Stream<Item = std::result::Result<w::Operation, Status>> + Unpin;
    async fn open(&mut self, call: Call) -> Result<Self::Updates>;
}

async fn open<I: Message + Send + Sync + 'static>(
    channel: Channel,
    path: &'static str,
    input: I,
) -> Result<Streaming<w::Operation>> {
    let mut grpc = Grpc::new(channel).max_decoding_message_size(256 << 10);
    grpc.ready()
        .await
        .map_err(|_| Status::unavailable("not ready"))?;
    let mut request = Request::new(input);
    request.set_timeout(SESSION);
    Ok(grpc
        .server_streaming(
            request,
            PathAndQuery::from_static(path),
            ProstCodec::<I, w::Operation>::default(),
        )
        .await?
        .into_inner())
}
impl Streams for Channel {
    type Updates = Streaming<w::Operation>;
    async fn open(&mut self, call: Call) -> Result<Self::Updates> {
        match call {
            Call::Execute(req) => open(self.clone(), EXECUTE, req).await,
            Call::Wait(req) => open(self.clone(), WAIT, req).await,
        }
    }
}

pub(super) struct Completion {
    pub name_digest: Blob,
    pub cached: bool,
    pub output: Blob,
    pub waits: u32,
}

fn unpack<M: Message + Default>(any: w::Any, ty: &str) -> Result<M> {
    ensure!(
        any.type_url
            .rsplit_once('/')
            .is_some_and(|(_, name)| name == ty),
        "unexpected Any type"
    );
    Ok(M::decode(any.value.as_slice())?)
}

#[derive(Clone, Copy)]
pub(super) struct Spec<'a> {
    pub path: &'a str,
    pub pin: &'a Blob,
    pub skip: bool,
    pub graph: bool,
    pub executable: bool,
}
impl<'a> Spec<'a> {
    pub(super) fn single(trial: Trial, pin: &'a Blob) -> Self {
        Self {
            path: OUTPUT,
            pin,
            skip: matches!(trial, Trial::Execute),
            executable: false,
            graph: false,
        }
    }
}

/// A REAPI missing-input report is only a hint. Graph recovery also requires an
/// exact match to this action's closure and an independent FindMissingBlobs response.
#[derive(Debug)]
pub(super) struct MissingInputs(pub std::collections::BTreeSet<Blob>);
impl std::fmt::Display for MissingInputs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("missing action inputs")
    }
}
impl std::error::Error for MissingInputs {}
fn missing_inputs(status: w::ExecutionStatus) -> Result<MissingInputs> {
    ensure!(
        status.code == 9 && !status.details.is_empty(),
        "not a missing-input report"
    );
    let mut keys = std::collections::BTreeSet::new();
    for detail in status.details {
        let pre: w::PreconditionFailure = unpack(detail, "google.rpc.PreconditionFailure")?;
        ensure!(!pre.violations.is_empty(), "empty failure detail");
        for v in pre.violations {
            ensure!(v.kind == "MISSING", "unrelated precondition");
            let (hash, size) = v
                .subject
                .strip_prefix("blobs/")
                .and_then(|s| s.split_once('/'))
                .context("invalid missing resource")?;
            let b = Blob {
                hash: hash.into(),
                size: size.parse()?,
            };
            b.validate()?;
            ensure!(
                b.size.to_string() == size && keys.insert(b) && keys.len() <= 128,
                "invalid missing set"
            );
        }
    }
    Ok(MissingInputs(keys))
}

fn accepted(response: w::ExecuteResponse, spec: Spec<'_>) -> Result<(bool, Blob)> {
    // Proto3 default OK status is sometimes omitted. Absence of the *result* is never success.
    if let Some(status) = response.status {
        if spec.graph && status.code == 9 && response.result.is_none() {
            return Err(missing_inputs(status)?.into());
        }
        ensure!(status.code == 0, "execution service failed");
    }
    ensure!(
        !spec.skip || !response.cached_result,
        "cached reply to forced execute"
    );
    Ok((
        response.cached_result,
        verified(response.result.context("missing result")?, spec)?,
    ))
}

pub(super) fn verified(mut result: w::ActionResult, spec: Spec<'_>) -> Result<Blob> {
    ensure!(result.exit_code == 0, "rustc failed");
    ensure!(
        result.files.len() == 1
            && result.directories.is_empty()
            && result.links.is_empty()
            && result.file_links.is_empty()
            && result.directory_links.is_empty(),
        "unexpected outputs"
    );
    let file = result.files.pop().unwrap();
    ensure!(
        file.path == spec.path && file.is_executable == spec.executable,
        "unexpected output file"
    );
    let digest = Digest::parse(file.digest)?;
    ensure!(&digest == spec.pin, "output differs from pinned control");
    ensure!(
        file.contents.is_empty() || (!spec.graph && Blob::bytes(&file.contents) == digest),
        "bad inline data"
    );
    Ok(digest)
}

async fn drain(
    mut updates: impl Stream<Item = std::result::Result<w::Operation, Status>> + Unpin,
    name: &mut Option<String>,
    action: &Blob,
    spec: Spec<'_>,
    idle: Duration,
) -> Result<(bool, Blob)> {
    let mut terminal = None;
    loop {
        let next = timeout(idle, updates.next()).await;
        if spec.graph && terminal.is_some() {
            // A terminal message plus a failed/missing trailer is ambiguous, not evidence for a new Execute.
            ensure!(
                matches!(&next, Ok(None)),
                "graph result without clean completion"
            );
        }
        let event = next.map_err(|_| Status::deadline_exceeded("idle"))?;
        let Some(op) = event.transpose()? else {
            return terminal.unwrap_or_else(|| {
                Err(Status::unavailable("stream ended before completion").into())
            });
        };
        ensure!(terminal.is_none(), "update after completion");
        ensure!(
            !op.name.is_empty() && op.name.len() <= 1024 && !op.name.chars().any(char::is_control),
            "bad operation name"
        );
        ensure!(
            name.as_ref().is_none_or(|n| n == &op.name),
            "operation changed"
        );
        if let Some(any) = op.metadata {
            let metadata: w::OperationMetadata = unpack(any, METADATA)?;
            ensure!(
                Digest::parse(metadata.action_digest)? == *action,
                "operation action mismatch"
            );
        }
        *name = Some(op.name);
        ensure!(op.error.is_none(), "operation returned an error");
        if op.done {
            let reply = unpack(op.response.context("no ExecuteResponse")?, RESPONSE)?;
            let verdict = accepted(reply, spec);
            match verdict {
                Err(err) if !err.is::<MissingInputs>() => return Err(err),
                result => terminal = Some(result),
            }
            // Require clean gRPC stream termination too (including trailers).
        } else {
            ensure!(op.response.is_none(), "premature result");
        }
    }
}

async fn drive(
    service: &mut impl Streams,
    scope: &str,
    action: &Blob,
    spec: Spec<'_>,
) -> Result<Completion> {
    let mut name = None::<String>;
    let mut waits = 0;
    loop {
        let call = match &name {
            None => Call::Execute(w::Execute {
                instance_name: scope.into(),
                skip_cache_lookup: spec.skip,
                action_digest: Some(action.into()),
            }),
            Some(op) => {
                waits += 1;
                sleep(Duration::from_millis(100 * u64::from(waits))).await;
                Call::Wait(w::Wait { name: op.clone() })
            }
        };
        let result = match timeout(IDLE, service.open(call)).await {
            Ok(Ok(stream)) => drain(stream, &mut name, action, spec, IDLE).await,
            Ok(Err(error)) => Err(error),
            Err(_) => Err(Status::deadline_exceeded("opening stream").into()),
        };
        match result {
            Ok((cached, output)) => {
                return Ok(Completion {
                    name_digest: Blob::bytes(name.context("missing operation")?.as_bytes()),
                    cached,
                    output,
                    waits,
                })
            }
            Err(err)
                if name.is_some()
                    && waits < MAX_WAITS
                    && err.downcast_ref::<Status>().is_some_and(|s| {
                        matches!(s.code(), Code::Unavailable | Code::DeadlineExceeded)
                    }) =>
            {
                continue
            }
            Err(err)
                if spec.graph
                    && waits == 0
                    && err
                        .downcast_ref::<Status>()
                        .is_some_and(|s| s.code() == Code::FailedPrecondition) =>
            {
                let status = err.downcast_ref::<Status>().unwrap();
                let details = w::ExecutionStatus::decode(status.details())?;
                return Err(missing_inputs(details)?.into());
            }
            Err(err) => return Err(err), // Never resubmit Execute, including on ambiguous delivery or lost operation.
        }
    }
}

pub(super) async fn execute_spec(
    mut channel: Channel,
    scope: &str,
    action: &Blob,
    spec: Spec<'_>,
) -> Result<Completion> {
    timeout(SESSION, drive(&mut channel, scope, action, spec))
        .await
        .map_err(|_| anyhow!("session deadline"))?
}

#[cfg(test)]
mod tests;
