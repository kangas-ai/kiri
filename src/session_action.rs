//! Tool-independent policy for **one** intercepted action. Final recipe misses
//! are handled by the outer session: this cannot promote a strict reader to a
//! writer, grant publication authority, or decide whether a test passed.
use anyhow::{bail, Result};
use serde::Serialize;
use std::{convert::Infallible, sync::Mutex};

/// Selected by the session owner, never by the requesting tool.
#[derive(Clone, Copy)]
pub enum Policy {
    RestoreOnly,
    LocalOrRestore,
    LocalOrWorkerOrRestore,
}

/// A miss is only the absence of the expected action, not the absence of a
/// referenced blob. The artifact layer must return Err for any post-hit error.
/// `R` is the installed-product receipt; `W` is an already qualified route
/// for this exact offer, not an endpoint supplied by the wrapper.
pub enum Lookup<R, W> {
    Unsupported,
    Miss(Option<W>),
    Installed(R),
}

/// A successful worker RPC is not necessarily a worker execution. The caller
/// must validate its result and install the products before constructing this.
pub enum WorkerResult<R> {
    Cached(R),
    Executed(R),
}

pub enum Decision<R> {
    Local,
    Installed(R),
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Counts {
    pub offers: u64,
    pub unsupported: u64,
    pub action_misses: u64,
    pub verified_restores: u64,
    pub local_delegations: u64,
    pub worker_requests: u64,
    pub worker_cached: u64,
    pub worker_executed: u64,
    pub refusals: u64,
}

pub struct SessionActions {
    policy: Policy,
    counts: Mutex<Counts>,
}

impl SessionActions {
    pub fn new(policy: Policy) -> Self {
        Self {
            policy,
            counts: Mutex::default(),
        }
    }

    pub fn counts(&self) -> Counts {
        *self.counts.lock().unwrap()
    }

    fn record(&self, update: impl FnOnce(&mut Counts)) {
        update(&mut self.counts.lock().unwrap());
    }

    /// The stock session has no general-purpose remote compiler route. An
    /// uninhabited route makes worker submission impossible for this caller.
    pub fn without_worker<R>(
        &self,
        lookup: impl FnOnce() -> Result<Lookup<R, Infallible>>,
    ) -> Result<Decision<R>> {
        self.resolve(lookup, |never| match never {})
    }

    /// Run lookup before considering execution. No session-wide lock is held
    /// during lookup or dispatch. A refusal after dispatch is not a license to
    /// retry locally: the worker may already have executed the action.
    pub fn resolve<R, W>(
        &self,
        lookup: impl FnOnce() -> Result<Lookup<R, W>>,
        worker: impl FnOnce(W) -> Result<WorkerResult<R>>,
    ) -> Result<Decision<R>> {
        self.record(|c| c.offers += 1);
        let result = (|| {
            match lookup()? {
                Lookup::Installed(receipt) => {
                    self.record(|c| c.verified_restores += 1);
                    return Ok(Decision::Installed(receipt));
                }
                Lookup::Unsupported => self.record(|c| c.unsupported += 1),
                Lookup::Miss(route) => {
                    self.record(|c| c.action_misses += 1);
                    if let (Policy::LocalOrWorkerOrRestore, Some(route)) = (self.policy, route) {
                        self.record(|c| c.worker_requests += 1);
                        let receipt = match worker(route)? {
                            WorkerResult::Cached(r) => {
                                self.record(|c| c.worker_cached += 1);
                                r
                            }
                            WorkerResult::Executed(r) => {
                                self.record(|c| c.worker_executed += 1);
                                r
                            }
                        };
                        return Ok(Decision::Installed(receipt));
                    }
                }
            }
            if matches!(self.policy, Policy::RestoreOnly) {
                bail!("action execution not authorized");
            }
            // An authorization to delegate is not evidence that exec succeeded.
            self.record(|c| c.local_delegations += 1);
            Ok(Decision::Local)
        })();
        if result.is_err() {
            self.record(|c| c.refusals += 1);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, path::PathBuf};

    #[test]
    fn installed_result_preempts_dispatch_and_missing_payload_is_fatal() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let blob = dir.path().join("producer.out");
        let output = dir.path().join("installed");
        let bytes = b"verified generated output";
        let digest = crate::Blob::bytes(bytes);
        fs::write(&blob, bytes)?;
        let actions = SessionActions::new(Policy::LocalOrWorkerOrRestore);
        let restore = || -> Result<Lookup<PathBuf, ()>> {
            // In production R is supplied by the artifact verifier. This small
            // test uses a real file and checks that any verification/I/O error
            // cannot be transformed into a miss by the placement decision.
            let data = fs::read(&blob)?;
            anyhow::ensure!(crate::Blob::bytes(&data) == digest, "corrupt payload");
            fs::write(&output, data)?;
            Ok(Lookup::Installed(output.clone()))
        };
        assert!(
            matches!(actions.resolve(restore, |_| panic!("hit dispatched"))?, Decision::Installed(p) if fs::read(&p)? == bytes)
        );
        fs::remove_file(&output)?;
        fs::write(&blob, b"other")?;
        assert!(actions
            .resolve(restore, |_| panic!("corruption dispatched"))
            .is_err());
        fs::remove_file(&blob)?;
        assert!(actions
            .resolve(restore, |_| panic!("missing blob dispatched"))
            .is_err());
        assert!(!output.exists());
        assert_eq!(
            actions.counts(),
            Counts {
                offers: 3,
                verified_restores: 1,
                refusals: 2,
                ..Counts::default()
            }
        );
        Ok(())
    }

    #[test]
    fn worker_request_is_not_proof_of_execution() -> Result<()> {
        let actions = SessionActions::new(Policy::LocalOrWorkerOrRestore);
        for reply in [WorkerResult::Cached(1), WorkerResult::Executed(2)] {
            assert!(matches!(
                actions.resolve(|| Ok(Lookup::Miss(Some(()))), |_| Ok(reply))?,
                Decision::Installed(_)
            ));
        }
        assert!(actions
            .resolve::<(), _>(
                || Ok(Lookup::Miss(Some(()))),
                |_| bail!("worker unavailable")
            )
            .is_err());
        assert!(matches!(
            actions.without_worker::<()>(|| Ok(Lookup::Miss(None)))?,
            Decision::Local
        ));
        assert!(matches!(
            actions.without_worker::<()>(|| Ok(Lookup::Unsupported))?,
            Decision::Local
        ));
        assert_eq!(
            actions.counts(),
            Counts {
                offers: 5,
                action_misses: 4,
                unsupported: 1,
                worker_requests: 3,
                worker_cached: 1,
                worker_executed: 1,
                local_delegations: 2,
                refusals: 1,
                ..Counts::default()
            }
        );
        Ok(())
    }

    #[test]
    fn configured_reader_cannot_fallback_and_local_permission_is_not_remote_permission(
    ) -> Result<()> {
        let reader = SessionActions::new(Policy::RestoreOnly);
        for lookup in [Lookup::<(), ()>::Unsupported, Lookup::Miss(Some(()))] {
            assert!(reader
                .resolve(|| Ok(lookup), |_| panic!("reader dispatched"))
                .is_err());
        }
        let local = SessionActions::new(Policy::LocalOrRestore);
        assert!(matches!(
            local.resolve::<(), _>(
                || Ok(Lookup::Miss(Some(()))),
                |_| panic!("local policy dispatched")
            )?,
            Decision::Local
        ));
        assert_eq!(reader.counts().local_delegations, 0);
        Ok(())
    }
}
