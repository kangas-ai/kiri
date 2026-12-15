use super::*;
use crate::execution::wire::{ActionResult, OutputFile};
use std::cell::{Cell, RefCell};

struct Fake {
    reply: RefCell<Option<Result<Option<ActionResult>>>>,
    availability: RefCell<Option<Result<bool>>>,
    seen: RefCell<Vec<Blob>>,
    probes: Cell<usize>,
}
impl Store for Fake {
    async fn get(&self, action: &Blob) -> Result<Option<ActionResult>> {
        self.seen.borrow_mut().push(action.clone());
        self.reply
            .borrow_mut()
            .take()
            .expect("unexpected repeated lookup")
    }
    async fn usable(&self, out: &Blob) -> Result<bool> {
        assert_eq!(out, &Blob::bytes(b"control"));
        self.probes.set(self.probes.get() + 1);
        self.availability
            .borrow_mut()
            .take()
            .expect("unexpected CAS probe")
    }
}
fn store(reply: Result<Option<ActionResult>>, availability: Option<Result<bool>>) -> Fake {
    Fake {
        reply: RefCell::new(Some(reply)),
        availability: RefCell::new(availability),
        seen: Default::default(),
        probes: Cell::new(0),
    }
}
fn good() -> ActionResult {
    ActionResult {
        files: vec![OutputFile {
            path: "out".into(),
            digest: Some((&Blob::bytes(b"control")).into()),
            ..Default::default()
        }],
        ..Default::default()
    }
}
async fn trial(store: &Fake, forced: bool, cached: bool, submits: &Cell<u32>) -> Result<Evidence> {
    let action = Blob::bytes(b"executable action, not recipe index");
    let pin = Blob::bytes(b"control");
    let spec = Spec {
        path: "out",
        pin: &pin,
        skip: forced,
        graph: true,
    };
    let result = resolve(store, &action, spec, |submitted| {
        // Observe what reaches the submitter, not just what the receipt reports.
        assert_eq!(submitted.skip, forced || store.probes.get() != 0);
        submits.set(submits.get() + 1);
        std::future::ready(Ok(Completion {
            name_digest: Blob::bytes(b"operation"),
            cached,
            output: pin.clone(),
            waits: 0,
        }))
    })
    .await;
    if forced {
        assert!(store.seen.borrow().is_empty());
    } else {
        assert_eq!(store.seen.borrow().as_slice(), &[action]);
    }
    result.map(|(_, info)| info)
}

#[tokio::test]
async fn exact_client_hit_never_submits_and_is_not_a_server_cached_result() -> Result<()> {
    let s = store(Ok(Some(good())), Some(Ok(true)));
    let calls = Cell::new(0);
    let i = trial(&s, false, false, &calls).await?;
    assert_eq!(calls.get(), 0);
    assert_eq!(s.probes.get(), 1);
    assert_eq!(i.client_ac, Lookup::Hit);
    assert_eq!(i.outcome(), "client-ac-hit");
    assert!(
        i.skip_cache_lookup.is_none()
            && i.server_cached_result.is_none()
            && i.operation_name_sha256.is_none()
    );
    Ok(())
}

#[tokio::test]
async fn miss_can_report_either_server_disposition_but_eviction_and_forced_run_skip_cache(
) -> Result<()> {
    for cached in [false, true] {
        let calls = Cell::new(0);
        let s = store(Ok(None), None);
        let i = trial(&s, false, cached, &calls).await?;
        assert_eq!((calls.get(), s.probes.get()), (1, 0));
        assert_eq!(i.client_ac, Lookup::Miss);
        assert_eq!(i.skip_cache_lookup, Some(false));
        assert_eq!(i.server_cached_result, Some(cached));
        assert_eq!(
            i.outcome(),
            if cached {
                "server-cache-hit"
            } else {
                "reported-execution"
            }
        );
        assert!(i.operation_name_sha256.is_some());
    }
    for forced in [true, false] {
        let calls = Cell::new(0);
        let s = store(Ok(Some(good())), Some(Ok(false)));
        let i = trial(&s, forced, false, &calls).await?;
        assert_eq!(calls.get(), 1);
        assert_eq!(
            i.client_ac,
            if forced {
                Lookup::Bypassed
            } else {
                Lookup::Evicted
            }
        );
        assert_eq!(i.skip_cache_lookup, Some(true));
        assert_eq!(s.probes.get(), if forced { 0 } else { 1 });
        assert!(trial(
            &store(Ok(Some(good())), Some(Ok(false))),
            forced,
            true,
            &Cell::new(0)
        )
        .await
        .is_err());
    }
    Ok(())
}

#[tokio::test]
async fn incomplete_or_ambiguous_ac_result_neither_hits_nor_submits() {
    let mut no_digest = good();
    no_digest.files[0].digest = None;
    let mut extra = good();
    extra.files.extend(good().files);
    let mut linked = good();
    linked.links.push(Default::default());
    let mut truncated = good();
    truncated.files[0].digest.as_mut().unwrap().size -= 1;
    for result in [ActionResult::default(), no_digest, extra, linked, truncated] {
        let s = store(Ok(Some(result)), None);
        let calls = Cell::new(0);
        assert!(trial(&s, false, false, &calls).await.is_err());
        assert_eq!((calls.get(), s.probes.get()), (0, 0));
    }
}

#[tokio::test]
async fn read_race_requires_exact_item_and_confirmed_absence() {
    let out = Blob::bytes(b"control");
    let missing = || anyhow::Error::from(MissingRead(out.clone()));
    for (error, recheck, expect_probes, evicted) in [
        (missing(), Ok(true), 1, true),
        (missing(), Ok(false), 1, false),
        (missing(), Err(anyhow::anyhow!("CAS unavailable")), 1, false),
        (
            MissingRead(Blob::bytes(b"other")).into(),
            Ok(true),
            0,
            false,
        ),
        (tonic::Status::not_found("RPC").into(), Ok(true), 0, false),
        (anyhow::anyhow!("corrupt payload"), Ok(true), 0, false),
    ] {
        let probes = Cell::new(0);
        let usable = after_read_error(&out, error, async {
            probes.set(probes.get() + 1);
            recheck
        })
        .await;
        assert_eq!(probes.get(), expect_probes);
        let s = store(Ok(Some(good())), Some(usable));
        let calls = Cell::new(0);
        let resolution = trial(&s, false, false, &calls).await;
        if evicted {
            let info = resolution.unwrap();
            assert_eq!(info.client_ac, Lookup::Evicted);
            assert_eq!(info.skip_cache_lookup, Some(true));
            assert_eq!(calls.get(), 1);
        } else {
            assert!(resolution.is_err());
            assert_eq!(calls.get(), 0);
        }
    }
}

#[tokio::test]
async fn errors_never_authorize_execution() {
    let mut path = good();
    path.files[0].path = "../out".into();
    let mut wrong = good();
    wrong.files[0].digest = Some((&Blob::bytes(b"wrong")).into());
    let mut inline = good();
    inline.files[0].contents = b"control".to_vec();
    for s in [
        store(Err(tonic::Status::permission_denied("AC").into()), None),
        store(Err(tonic::Status::unavailable("AC").into()), None),
        store(Ok(Some(path)), None),
        store(Ok(Some(wrong)), None),
        store(Ok(Some(inline)), None),
        store(
            Ok(Some(ActionResult {
                exit_code: 1,
                ..good()
            })),
            None,
        ),
        store(
            Ok(Some(good())),
            Some(Err(tonic::Status::permission_denied("CAS").into())),
        ),
        store(
            Ok(Some(good())),
            Some(Err(anyhow::anyhow!("corrupt payload"))),
        ),
    ] {
        let calls = Cell::new(0);
        assert!(trial(&s, false, false, &calls).await.is_err());
        assert_eq!(calls.get(), 0);
    }
}
