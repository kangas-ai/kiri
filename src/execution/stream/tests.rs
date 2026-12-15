use super::*;
use crate::proto::Status as RpcStatus;
use futures_util::stream;
use std::collections::VecDeque;

type Event = std::result::Result<w::Operation, Status>;

fn response() -> w::ExecuteResponse {
    w::ExecuteResponse {
        result: Some(w::ActionResult {
            files: vec![w::OutputFile {
                path: OUTPUT.into(),
                digest: Some((&Blob::bytes(b"obj")).into()),
                ..Default::default()
            }],
            ..Default::default()
        }),
        status: Some(w::ExecutionStatus::default()),
        cached_result: false,
    }
}
fn progress() -> w::Operation {
    w::Operation {
        name: "operations/123".into(),
        ..Default::default()
    }
}
fn done() -> w::Operation {
    w::Operation {
        done: true,
        response: Some(w::Any {
            type_url: format!("type.googleapis.com/{RESPONSE}"),
            value: response().encode_to_vec(),
        }),
        ..progress()
    }
}

struct Fake {
    replies: VecDeque<Vec<Event>>,
    calls: Vec<Call>,
}
impl Streams for Fake {
    type Updates = stream::Iter<std::vec::IntoIter<Event>>;
    async fn open(&mut self, call: Call) -> Result<Self::Updates> {
        self.calls.push(call);
        Ok(stream::iter(
            self.replies.pop_front().expect("unexpected RPC"),
        ))
    }
}

async fn script(replies: Vec<Vec<Event>>) -> (Result<Completion>, Vec<Call>) {
    let mut fake = Fake {
        replies: replies.into(),
        calls: vec![],
    };
    let result = drive(
        &mut fake,
        "trial/rustc-exec",
        &Blob::bytes(b"action"),
        Spec::single(Trial::Execute, &Blob::bytes(b"obj")),
    )
    .await;
    (result, fake.calls)
}

#[tokio::test]
async fn silent_stream_expires_without_inventing_an_operation() {
    let mut name = None;
    let error = drain(
        stream::pending::<Event>(),
        &mut name,
        &Blob::bytes(b"action"),
        Spec::single(Trial::Execute, &Blob::bytes(b"obj")),
        Duration::from_millis(2),
    )
    .await
    .unwrap_err();
    assert_eq!(
        error.downcast_ref::<Status>().unwrap().code(),
        Code::DeadlineExceeded
    );
    assert!(name.is_none());
}

// Keep the trailer pending independently of the terminal Operation. Dropping the
// observer is a local cancellation, not a request to cancel work on a worker.
#[tokio::test]
async fn graph_terminal_requires_clean_eof_and_cancellation_drops_the_observer() {
    use tokio::sync::mpsc;
    use tokio_stream::wrappers::ReceiverStream;

    struct Gated {
        rx: Option<mpsc::Receiver<Event>>,
        calls: Vec<Call>,
    }
    impl Streams for Gated {
        type Updates = ReceiverStream<Event>;
        async fn open(&mut self, call: Call) -> Result<Self::Updates> {
            self.calls.push(call);
            Ok(ReceiverStream::new(self.rx.take().expect("unexpected RPC")))
        }
    }

    enum End {
        Clean,
        CancelClient,
        CancelRpc,
    }
    let action = Blob::bytes(b"action");
    let pin = Blob::bytes(b"obj");
    let spec = Spec {
        path: OUTPUT,
        pin: &pin,
        skip: true,
        graph: true,
    };
    for end in [End::Clean, End::CancelClient, End::CancelRpc] {
        let (tx, rx) = mpsc::channel(1);
        let mut service = Gated {
            rx: Some(rx),
            calls: vec![],
        };
        tx.try_send(Ok(done())).unwrap();
        let mut observer = Box::pin(drive(&mut service, "trial/graph", &action, spec));
        assert!(futures_util::poll!(&mut observer).is_pending());
        assert_eq!(tx.capacity(), 1, "terminal result not consumed");
        match end {
            End::Clean => {
                drop(tx);
                let completion = observer.await.unwrap();
                assert_eq!(completion.output, pin);
                assert_eq!(completion.waits, 0);
                assert!(!completion.cached);
            }
            End::CancelClient => {
                drop(observer);
                assert!(tx.is_closed());
            }
            End::CancelRpc => {
                tx.try_send(Err(Status::cancelled("cancelled trailer")))
                    .unwrap();
                drop(tx);
                assert!(observer.await.is_err());
            }
        }
        assert!(matches!(service.calls.as_slice(), [Call::Execute(req)]
            if req.instance_name == "trial/graph" && req.skip_cache_lookup
                && req.action_digest == Some((&action).into())));
    }
}

#[tokio::test]
async fn interruption_reconnects_with_wait_not_execute() {
    let (result, calls) = script(vec![
        vec![Ok(progress()), Err(Status::unavailable("drop"))],
        vec![Ok(done())],
    ])
    .await;
    assert_eq!(result.unwrap().waits, 1);
    assert!(
        matches!(calls.as_slice(), [Call::Execute(req), Call::Wait(wait)]
        if wait.name == "operations/123" && req.skip_cache_lookup && req.instance_name == "trial/rustc-exec"
            && req.action_digest == Some((&Blob::bytes(b"action")).into()))
    );
}

#[tokio::test]
async fn refused_unknown_lost_and_exhausted_operations_never_resubmit() {
    for first in [
        vec![],
        vec![Err(Status::unavailable("ambiguous"))],
        vec![Ok(progress()), Err(Status::permission_denied("refused"))],
        vec![Ok(done()), Err(Status::permission_denied("trailers"))],
    ] {
        let (result, calls) = script(vec![first]).await;
        assert!(result.is_err());
        assert_eq!(calls.len(), 1);
    }
    let (result, calls) = script(vec![
        vec![Ok(progress())],
        vec![Err(Status::not_found("gone"))],
    ])
    .await;
    assert!(result.is_err());
    assert_eq!(calls.len(), 2);
    let mut replies = vec![vec![Ok(progress())]];
    replies.extend((0..MAX_WAITS).map(|_| vec![]));
    let (result, calls) = script(replies).await;
    assert!(result.is_err());
    assert_eq!(
        calls
            .iter()
            .filter(|c| matches!(c, Call::Execute(_)))
            .count(),
        1
    );
    assert_eq!(calls.len(), MAX_WAITS as usize + 1);
}

#[tokio::test]
async fn rejects_inconsistent_operation_envelopes() {
    let any = done().response.unwrap();
    for op in [
        w::Operation {
            name: "switched".into(),
            ..done()
        },
        w::Operation {
            done: true,
            ..progress()
        },
        w::Operation {
            error: Some(RpcStatus { code: 13 }),
            ..done()
        },
        w::Operation {
            done: false,
            ..done()
        },
        w::Operation {
            response: Some(w::Any {
                type_url: "unexpected".into(),
                ..any.clone()
            }),
            ..done()
        },
        w::Operation {
            metadata: Some(w::Any {
                type_url: format!("type.googleapis.com/{METADATA}"),
                value: w::OperationMetadata {
                    action_digest: Some((&Blob::bytes(b"wrong")).into()),
                }
                .encode_to_vec(),
            }),
            ..done()
        },
    ] {
        assert!(script(vec![vec![Ok(progress()), Ok(op)]]).await.0.is_err());
    }
    assert!(script(vec![vec![Ok(done()), Ok(done())]]).await.0.is_err());
}

#[test]
fn requires_disposition_service_status_compiler_success_exact_output_and_control_pin() {
    let good = response();
    let obj = Blob::bytes(b"obj");
    let run = |r| accepted(r, Spec::single(Trial::Execute, &obj));
    assert!(run(good.clone()).is_ok());
    let hit = w::ExecuteResponse {
        cached_result: true,
        ..good.clone()
    };
    assert!(run(hit.clone()).is_err());
    assert!(accepted(hit, Spec::single(Trial::ExpectCacheHit, &obj)).is_ok());
    assert!(
        !accepted(good.clone(), Spec::single(Trial::ExpectCacheHit, &obj))
            .unwrap()
            .0
    );
    assert!(run(w::ExecuteResponse {
        result: None,
        ..good.clone()
    })
    .is_err());
    assert!(run(w::ExecuteResponse {
        status: Some(w::ExecutionStatus {
            code: 9,
            ..Default::default()
        }),
        ..good.clone()
    })
    .is_err());
    let result = good.result.clone().unwrap();
    let file = result.files[0].clone();
    let check = |r| {
        run(w::ExecuteResponse {
            result: Some(r),
            ..good.clone()
        })
    };
    for bad in [
        w::ActionResult {
            exit_code: 1,
            ..result.clone()
        },
        w::ActionResult {
            files: vec![file.clone(), file.clone()],
            ..result.clone()
        },
        w::ActionResult {
            links: vec![w::Marker {}],
            ..result.clone()
        },
        w::ActionResult {
            directories: vec![w::Marker {}],
            ..result.clone()
        },
    ] {
        assert!(check(bad).is_err());
    }
    for bad in [
        w::OutputFile {
            path: "../fixture.o".into(),
            ..file.clone()
        },
        w::OutputFile {
            is_executable: true,
            ..file.clone()
        },
        w::OutputFile {
            digest: None,
            ..file.clone()
        },
        w::OutputFile {
            digest: Some(Digest {
                hash: "x".into(),
                size: -1,
            }),
            ..file.clone()
        },
        w::OutputFile {
            digest: Some((&Blob::bytes(b"wrong")).into()),
            ..file.clone()
        },
        w::OutputFile {
            contents: b"bad".to_vec(),
            ..file
        },
    ] {
        assert!(check(w::ActionResult {
            files: vec![bad],
            ..result.clone()
        })
        .is_err());
    }
}

#[test]
fn graph_eviction_only_recognizes_structured_missing_and_refuses_inline_artifacts() {
    let obj = Blob::bytes(b"obj");
    let spec = Spec {
        path: OUTPUT,
        pin: &obj,
        skip: false,
        graph: true,
    };
    let subject = format!("blobs/{}/{}", obj.hash, obj.size);
    let failed = |code, kind: &str, subject: &str| w::ExecuteResponse {
        status: Some(w::ExecutionStatus {
            code,
            details: vec![w::Any {
                type_url: "type.googleapis.com/google.rpc.PreconditionFailure".into(),
                value: w::PreconditionFailure {
                    violations: vec![w::Violation {
                        kind: kind.into(),
                        subject: subject.into(),
                    }],
                }
                .encode_to_vec(),
            }],
        }),
        ..Default::default()
    };
    let err = accepted(failed(9, "MISSING", &subject), spec).unwrap_err();
    assert_eq!(
        err.downcast::<MissingInputs>().unwrap().0,
        std::collections::BTreeSet::from([obj.clone()])
    );
    for r in [
        failed(7, "MISSING", &subject),
        failed(9, "invalid", &subject),
        failed(9, "MISSING", "bad resource"),
        failed(9, "MISSING", &format!("blobs/{}/03", obj.hash)),
    ] {
        assert!(!accepted(r, spec).unwrap_err().is::<MissingInputs>());
    }
    let mut r = response();
    r.result.as_mut().unwrap().files[0].contents = b"obj".to_vec();
    assert!(accepted(r, spec).is_err());
}

#[test]
fn execution_wire_numbers_are_independent_of_storage_recipe_schema() {
    // ExecuteRequest(instance_name=1, skip_cache_lookup=3, action_digest=6).
    let req = w::Execute {
        instance_name: "i".into(),
        skip_cache_lookup: true,
        action_digest: Some(Digest {
            hash: "h".into(),
            size: 2,
        }),
    };
    assert_eq!(
        req.encode_to_vec(),
        [10, 1, b'i', 24, 1, 50, 5, 10, 1, b'h', 16, 2]
    );
    // Action(timeout=6, platform=10); ExecuteResponse(result=1, cached_result=2, status=3).
    let a = w::Action::decode(&[50, 2, 8, 30, 82, 0][..]).unwrap();
    assert_eq!(a.timeout.unwrap().seconds, 30);
    assert!(a.platform.is_some());
    let reply = w::ExecuteResponse::decode(&[10, 2, 32, 1, 16, 1, 26, 2, 8, 9][..]).unwrap();
    assert_eq!(reply.result.unwrap().exit_code, 1);
    assert!(reply.cached_result);
    assert_eq!(reply.status.unwrap().code, 9);
}
