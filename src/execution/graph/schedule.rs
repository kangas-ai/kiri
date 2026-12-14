use super::plan::{Outputs, Unit, ALL};
use crate::Blob;
use anyhow::{ensure, Context, Result};
use futures_util::{stream::FuturesUnordered, StreamExt};
use serde::Serialize;
use std::{cmp::Reverse, collections::BTreeSet};

pub(super) const WIDTH: usize = 2;
const REPAIR_LIMIT: usize = 2;

// Only the CAS confirmation path constructs this. Other errors abort the graph.
#[derive(Debug)]
pub(super) struct Evicted(pub BTreeSet<Unit>);
impl std::fmt::Display for Evicted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("confirmed missing CAS operands")
    }
}
impl std::error::Error for Evicted {}

#[derive(Serialize)]
pub(super) struct Record {
    pub unit: Unit,
    pub operands: Outputs,
    pub action: Blob,
    pub input_root: Blob,
    pub output: Blob,
    pub resolution: super::super::cache::Evidence,
}
#[derive(Default, Serialize)]
pub(super) struct Report {
    pub jobs: Vec<Record>,
    pub peak_in_flight: usize,
    pub repairs: Vec<BTreeSet<Unit>>,
}

pub(super) trait Worker {
    async fn compile(&self, unit: Unit, deps: Outputs, force: bool) -> Result<Record>;
    async fn download_final(&self, output: &Blob) -> Result<()>;
}

/// One owner of the frontier. Never enqueue two consumers' requests for the same
/// producer independently. A completion immediately opens slots; there is no layer barrier.
pub(super) async fn schedule(worker: &impl Worker) -> Result<Report> {
    let mut report = Report::default();
    let mut outputs = Outputs::new();
    let mut force = BTreeSet::new();
    let mut busy = BTreeSet::new();
    let mut active = FuturesUnordered::new();
    let mut repair: Option<BTreeSet<Unit>> = None;
    loop {
        if active.is_empty() {
            if repair.is_none() && outputs.len() == ALL.len() {
                match worker.download_final(&outputs[&Unit::Answer]).await {
                    Ok(()) => return Ok(report),
                    Err(e) => repair = Some(e.downcast::<Evicted>()?.0),
                }
            }
            if let Some(lost) = repair.take() {
                ensure!(
                    report.repairs.len() < REPAIR_LIMIT,
                    "graph eviction budget exhausted"
                );
                for unit in &lost {
                    ensure!(outputs.remove(unit).is_some(), "missing unknown producer");
                    force.insert(*unit); // Never replay the stale AC result to repair a missing payload.
                }
                report.repairs.push(lost);
            }
        }
        while repair.is_none() && active.len() < WIDTH {
            let next = ALL
                .into_iter()
                .filter(|n| {
                    !outputs.contains_key(n)
                        && !busy.contains(n)
                        && n.closure().iter().all(|d| outputs.contains_key(d))
                })
                .min_by_key(|n| (Reverse(n.priority()), *n));
            let Some(unit) = next else { break };
            let deps = unit
                .closure()
                .into_iter()
                .map(|d| (d, outputs[&d].clone()))
                .collect();
            let rebuild = force.contains(&unit);
            busy.insert(unit);
            active.push(async move { (unit, worker.compile(unit, deps, rebuild).await) });
            report.peak_in_flight = report.peak_in_flight.max(active.len());
        }
        let (unit, result) = active.next().await.context("graph stalled")?;
        busy.remove(&unit);
        match result {
            Ok(record) => {
                outputs.insert(unit, record.output.clone());
                force.remove(&unit);
                report.jobs.push(record);
            }
            // Stop admitting jobs, drain other in-flight results (hard failures still abort), then repair.
            Err(e) => repair
                .get_or_insert_with(BTreeSet::new)
                .extend(e.downcast::<Evicted>()?.0),
        }
    }
}
