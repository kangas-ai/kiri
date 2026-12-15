use super::*;
use crate::{
    execution::wire,
    proto::{Command, Digest},
};
use prost::Message;
use std::cell::RefCell;
use tokio::sync::oneshot;
use Unit::*;

fn artifact(unit: Unit) -> Blob {
    Blob::bytes(unit.name().as_bytes())
}

#[test]
fn action_uses_sorted_transitive_cas_references_but_only_direct_externs() -> Result<()> {
    let deps: Outputs = Answer
        .closure()
        .into_iter()
        .map(|u| (u, artifact(u)))
        .collect();
    let inputs = assemble(Answer, Variant::Base, &wire::Platform::oci("image"), &deps)?;
    for key in deps.values() {
        assert!(!inputs.blobs.contains_key(key));
    }
    let root = wire::Directory::decode(inputs.blobs[&inputs.root].as_slice())?;
    assert_eq!(root.directories.len(), 1);
    assert_eq!(root.directories[0].name, "deps");
    let d = Digest::parse(root.directories[0].digest.clone())?;
    let dir = wire::Directory::decode(inputs.blobs[&d].as_slice())?;
    let mut names = Vec::new();
    for f in dir.files {
        let (&unit, _) = deps.iter().find(|(u, _)| u.output() == f.name).unwrap();
        assert_eq!(Digest::parse(f.digest)?, deps[&unit]);
        names.push(f.name);
    }
    let mut expected: Vec<_> = deps.keys().map(|u| u.output()).collect();
    expected.sort();
    assert_eq!(names, expected);
    let cmd = Command::decode(inputs.blobs[&inputs.command].as_slice())?;
    let direct: Vec<_> = cmd
        .arguments
        .windows(2)
        .filter(|a| a[0] == "--extern")
        .map(|a| a[1].as_str())
        .collect();
    assert_eq!(
        direct,
        ["left=deps/libleft.rlib", "right=deps/libright.rlib"]
    );
    let mut different = deps.clone();
    different.insert(Leaf, Blob::bytes(b"new leaf"));
    assert_ne!(
        inputs.action,
        assemble(
            Answer,
            Variant::Base,
            &wire::Platform::oci("image"),
            &different
        )?
        .action
    );
    different.remove(&Shared);
    assert!(assemble(
        Answer,
        Variant::Base,
        &wire::Platform::oci("image"),
        &different
    )
    .is_err());
    Ok(())
}

#[test]
fn every_graph_action_binds_the_selected_worker_property() -> Result<()> {
    let sdk = wire::Platform::sdk(&"a".repeat(64));
    let other = wire::Platform::sdk(&"b".repeat(64));
    for unit in ALL {
        let deps = unit
            .closure()
            .into_iter()
            .map(|d| (d, artifact(d)))
            .collect();
        let plan = assemble(unit, Variant::Warm, &sdk, &deps)?;
        let actual = wire::Action::decode(plan.blobs[&plan.action].as_slice())?;
        assert_eq!(actual.platform.as_ref(), Some(&sdk));
        for p in [&other, &wire::Platform::oci("image")] {
            let different = assemble(unit, Variant::Warm, p, &deps)?;
            assert_ne!(plan.action, different.action);
            assert_eq!(plan.command, different.command);
            assert_eq!(plan.root, different.root);
        }
    }
    Ok(())
}

#[test]
fn leaf_variant_changes_only_its_source_and_transitive_consumers() -> Result<()> {
    assert!(Leaf.priority() > Shared.priority());
    let base: Outputs = ALL.into_iter().map(|u| (u, artifact(u))).collect();
    let mut leaf = base.clone();
    for u in [Leaf, Middle, Left, Answer] {
        leaf.insert(u, Blob::bytes(&[u as u8]));
    }
    let pins = Pins { base, leaf };
    for u in ALL {
        let action = |variant| -> Result<_> {
            let map = pins.select(variant)?;
            let deps = u
                .closure()
                .into_iter()
                .map(|d| (d, map[&d].clone()))
                .collect();
            Ok(assemble(u, variant, &wire::Platform::oci("image"), &deps)?.action)
        };
        assert_eq!(action(Variant::Base)?, action(Variant::Warm)?);
        assert_eq!(
            action(Variant::Base)? != action(Variant::Leaf)?,
            u.changed()
        );
    }
    let mut bad = pins;
    bad.leaf.insert(Shared, Blob::bytes(b"changed shared"));
    assert!(bad.select(Variant::Leaf).is_err());
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
enum Fault {
    None,
    SharedOnce,
    FinalAlways,
    Denied,
    Corrupt,
}
// Gates let a test choose the completion order without sleeps or a live worker.
type Gate = (oneshot::Sender<()>, oneshot::Receiver<Result<()>>);

struct Fake {
    fault: Fault,
    gates: RefCell<BTreeMap<Unit, Gate>>,
    calls: RefCell<Vec<(Unit, bool)>>,
    available: RefCell<BTreeSet<Unit>>,
    reads: RefCell<Vec<Blob>>,
    concurrent: Cell<usize>,
    peak: Cell<usize>,
}
impl Fake {
    fn new(fault: Fault) -> Self {
        Self {
            fault,
            gates: Default::default(),
            calls: Default::default(),
            available: Default::default(),
            reads: Default::default(),
            concurrent: Cell::new(0),
            peak: Cell::new(0),
        }
    }

    fn hold(&self, unit: Unit) -> (oneshot::Receiver<()>, oneshot::Sender<Result<()>>) {
        let (entered, waiting) = oneshot::channel();
        let (release, outcome) = oneshot::channel();
        self.gates.borrow_mut().insert(unit, (entered, outcome));
        (waiting, release)
    }
}
impl Worker for Fake {
    async fn compile(&self, unit: Unit, deps: Outputs, force: bool) -> Result<Record> {
        self.calls.borrow_mut().push((unit, force));
        self.concurrent.set(self.concurrent.get() + 1);
        self.peak.set(self.peak.get().max(self.concurrent.get()));
        let gate = self.gates.borrow_mut().remove(&unit);
        if let Some((entered, outcome)) = gate {
            entered.send(()).unwrap();
            outcome.await??;
        }
        tokio::task::yield_now().await;
        self.concurrent.set(self.concurrent.get() - 1);
        if unit == Leaf && self.fault == Fault::Denied {
            return Err(tonic::Status::permission_denied("refused").into());
        }
        if unit == Leaf && self.fault == Fault::Corrupt {
            bail!("control mismatch");
        }
        assert_eq!(
            deps.keys().copied().collect::<BTreeSet<_>>(),
            unit.closure()
        );
        for (u, b) in &deps {
            assert_eq!(b, &artifact(*u));
        }
        let lost: BTreeSet<_> = deps
            .keys()
            .copied()
            .filter(|d| !self.available.borrow().contains(d))
            .collect();
        if !lost.is_empty() {
            return Err(Evicted(lost).into());
        }
        if self.fault != Fault::SharedOnce || unit != Shared || force {
            self.available.borrow_mut().insert(unit);
        }
        Ok(Record {
            unit,
            operands: deps,
            action: artifact(unit),
            input_root: artifact(unit),
            output: artifact(unit),
            resolution: cache::Evidence {
                client_ac: cache::Lookup::Bypassed,
                skip_cache_lookup: Some(true),
                server_cached_result: Some(false),
                wait_calls: 0,
                operation_name_sha256: Some(String::new()),
            },
        })
    }
    async fn download_final(&self, b: &Blob) -> Result<()> {
        self.reads.borrow_mut().push(b.clone());
        if self.fault == Fault::FinalAlways {
            return Err(Evicted(BTreeSet::from([Answer])).into());
        }
        assert_eq!(b, &artifact(Answer));
        Ok(())
    }
}

#[tokio::test]
async fn bounded_diamond_runs_shared_once_and_downloads_only_final() -> Result<()> {
    for fault in [Fault::None, Fault::SharedOnce] {
        let w = Fake::new(fault);
        let report = schedule::schedule(&w).await?;
        assert_eq!(w.peak.get(), 2);
        assert_eq!(report.peak_in_flight, 2);
        let repairs = if fault == Fault::SharedOnce { 1 } else { 0 };
        assert_eq!(report.repairs.len(), repairs);
        assert_eq!(report.jobs.len(), ALL.len() + repairs);
        let shared: Vec<_> = w
            .calls
            .borrow()
            .iter()
            .filter(|(u, _)| *u == Shared)
            .map(|(_, f)| *f)
            .collect();
        assert_eq!(
            shared,
            if repairs == 0 {
                vec![false]
            } else {
                vec![false, true]
            }
        );
        assert_eq!(w.reads.borrow().as_slice(), &[artifact(Answer)]);
    }
    Ok(())
}

#[tokio::test]
async fn middle_advances_past_held_shared_and_fatal_error_drops_pending_sibling() -> Result<()> {
    for fail_middle in [false, true] {
        let w = Fake::new(Fault::None);
        let (shared_entered, release_shared) = w.hold(Shared);
        let (middle_entered, release_middle) = w.hold(Middle);
        let controls = async move {
            shared_entered.await.unwrap();
            // Leaf's completion must admit Middle without waiting for Shared.
            middle_entered.await.unwrap();
            if fail_middle {
                release_middle
                    .send(Err(anyhow::anyhow!("bad middle output")))
                    .unwrap();
                Some(release_shared)
            } else {
                release_middle.send(Ok(())).unwrap();
                release_shared.send(Ok(())).unwrap();
                None
            }
        };
        // Watchdog for regressions that deadlock; channel events, not time, set the order.
        let (result, held) = timeout(Duration::from_secs(10), async {
            tokio::join!(schedule::schedule(&w), controls)
        })
        .await?;
        let mut calls = w.calls.borrow().clone();
        calls.sort();
        if let Some(release) = held {
            assert_eq!(result.err().unwrap().to_string(), "bad middle output");
            assert!(release.send(Ok(())).is_err(), "Shared future still alive");
            assert_eq!(calls, [(Leaf, false), (Middle, false), (Shared, false)]);
            assert!(w.reads.borrow().is_empty());
        } else {
            assert_eq!(result?.jobs.len(), ALL.len());
            assert_eq!(calls, ALL.map(|unit| (unit, false)));
            assert_eq!(w.reads.borrow().as_slice(), &[artifact(Answer)]);
        }
    }
    Ok(())
}

#[tokio::test]
async fn integrity_and_auth_stop_graph_and_repeated_eviction_exhausts_global_budget() {
    for fault in [Fault::Denied, Fault::Corrupt, Fault::FinalAlways] {
        let w = Fake::new(fault);
        assert!(schedule::schedule(&w).await.is_err());
        assert_eq!(
            w.calls.borrow().iter().filter(|(u, _)| *u == Leaf).count(),
            1
        );
        assert_eq!(
            w.reads.borrow().len(),
            if fault == Fault::FinalAlways { 3 } else { 0 }
        );
        assert_eq!(
            w.calls
                .borrow()
                .iter()
                .filter(|(_, forced)| *forced)
                .count(),
            if fault == Fault::FinalAlways { 2 } else { 0 }
        );
    }
}

#[test]
fn eviction_requires_only_known_operands_or_local_closure_bytes() -> Result<()> {
    let operands = Outputs::from([(Shared, artifact(Shared))]);
    let local = BTreeSet::from([Blob::bytes(b"command")]);
    assert!(confirmed(&BTreeSet::new(), &operands, &local).is_err());
    assert!(confirmed(&BTreeSet::from([artifact(Right)]), &operands, &local).is_err());
    assert!(confirmed(&local, &operands, &local)?.0.is_empty());
    assert_eq!(
        confirmed(&BTreeSet::from([artifact(Shared)]), &operands, &local)?.0,
        BTreeSet::from([Shared])
    );
    Ok(())
}
