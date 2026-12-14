//! Fixed multi-crate proof. Only this adapter knows how to submit graph actions.
mod plan;
mod schedule;
#[cfg(test)]
mod tests;

use super::{action::Inputs, cache, connect, load_policy, stage, stream, Policy, IO_LIMIT};
use crate::{
    remote::{MissingRead, Remote},
    Blob,
};
use anyhow::{bail, ensure, Context, Result};
use plan::{assemble, Outputs, Unit, ALL};
use schedule::{Evicted, Record, Worker};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::Duration,
};
use tokio::time::timeout;
use tonic::transport::Channel;

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Variant {
    Base,
    Warm,
    Leaf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Pins {
    base: Outputs,
    leaf: Outputs,
}
impl Pins {
    fn select(&self, variant: Variant) -> Result<&Outputs> {
        for map in [&self.base, &self.leaf] {
            ensure!(map.len() == ALL.len(), "incomplete graph controls");
            for unit in ALL {
                let b = map.get(&unit).context("missing graph pin")?;
                b.validate()?;
                ensure!((1..=512 * 1024).contains(&b.size), "invalid control size");
            }
        }
        for unit in ALL {
            ensure!(
                (self.base[&unit] != self.leaf[&unit]) == unit.changed(),
                "wrong changed control closure"
            );
        }
        Ok(if variant == Variant::Leaf {
            &self.leaf
        } else {
            &self.base
        })
    }
}

struct Live<'a> {
    policy: &'a Policy,
    platform: &'a super::wire::Platform,
    variant: Variant,
    pins: &'a Outputs,
    tmp: &'a Path,
    cas: Remote,
    channel: Channel,
    execute_calls: Cell<u32>,
    final_reads: Cell<(u64, u64)>,
}

// Translate a confirmed set into producers. Locally available action/tree/source
// blobs need restaging only (empty producer set is a valid repair request).
fn confirmed(keys: &BTreeSet<Blob>, deps: &Outputs, local: &BTreeSet<Blob>) -> Result<Evicted> {
    ensure!(!keys.is_empty(), "eviction not confirmed");
    let mut producers = BTreeSet::new();
    for key in keys {
        if let Some((&unit, _)) = deps.iter().find(|(_, b)| *b == key) {
            producers.insert(unit);
        } else {
            ensure!(local.contains(key), "missing input outside action");
        }
    }
    Ok(Evicted(producers))
}

impl Live<'_> {
    async fn missing(&self, keys: &BTreeSet<Blob>) -> Result<BTreeSet<Blob>> {
        timeout(IO_LIMIT, self.cas.missing(keys))
            .await
            .context("CAS probe deadline")?
    }
    fn reads(&self) -> Result<(u64, u64)> {
        let stats = self.cas.stats();
        Ok((
            stats["read_attempts"]
                .as_u64()
                .context("missing read counter")?,
            stats["cas_download_bytes"]
                .as_u64()
                .context("missing byte counter")?,
        ))
    }
    async fn submit(
        &self,
        inputs: &Inputs,
        deps: &Outputs,
        spec: stream::Spec<'_>,
    ) -> Result<stream::Completion> {
        let keys = deps.values().cloned().collect();
        let missing = self.missing(&keys).await?;
        if !missing.is_empty() {
            return Err(confirmed(&missing, deps, &BTreeSet::new())?.into());
        }
        let scratch = tempfile::tempdir_in(self.tmp)?; // No parallel staging-path collisions.
        stage(&self.cas, scratch.path(), inputs).await?;
        self.execute_calls.set(self.execute_calls.get() + 1);
        let done = match stream::execute_spec(
            self.channel.clone(),
            &self.policy.instance,
            &inputs.action,
            spec,
        )
        .await
        {
            Ok(done) => done,
            Err(err) => {
                let hint = err.downcast::<stream::MissingInputs>()?.0;
                let local = inputs.blobs.keys().cloned().collect();
                let lost = confirmed(&hint, deps, &local)?;
                ensure!(
                    self.missing(&hint).await? == hint,
                    "missing inputs not confirmed by CAS"
                );
                return Err(lost.into());
            }
        };
        Ok(done)
    }
}
impl Worker for Live<'_> {
    async fn compile(&self, unit: Unit, deps: Outputs, force: bool) -> Result<Record> {
        let inputs = assemble(unit, self.variant, self.platform, &deps)?;
        let path = unit.output();
        let spec = stream::Spec {
            path: &path,
            pin: &self.pins[&unit],
            executable: false,
            graph: true,
            skip: force || self.variant == Variant::Base,
        };
        let view = cache::View {
            cas: &self.cas,
            final_path: None,
        }; // Check CAS residency; never download an rlib.
        let (output, resolution) = cache::resolve(&view, &inputs.action, spec, |s| {
            self.submit(&inputs, &deps, s)
        })
        .await?;
        if self.variant == Variant::Leaf && !force && resolution.client_ac != cache::Lookup::Evicted
        {
            ensure!(
                unit.changed() == (resolution.server_cached_result == Some(false)),
                "unexpected changed-leaf disposition"
            );
        }
        Ok(Record {
            unit,
            operands: deps,
            action: inputs.action,
            input_root: inputs.root,
            output,
            resolution,
        })
    }
    async fn download_final(&self, b: &Blob) -> Result<()> {
        let keys = BTreeSet::from([b.clone()]);
        let lost = || Evicted(BTreeSet::from([Unit::Answer]));
        if self.missing(&keys).await? == keys {
            return Err(lost().into());
        }
        let dest = BTreeMap::from([(b.clone(), self.tmp.join("answer.o"))]);
        let (reads, bytes) = self.reads()?;
        let result = timeout(IO_LIMIT, self.cas.fetch(&dest))
            .await
            .context("final read deadline")?;
        let (now_reads, now_bytes) = self.reads()?;
        let (r, n) = self.final_reads.get();
        self.final_reads
            .set((r + (now_reads - reads), n + (now_bytes - bytes)));
        match result {
            Ok(()) => Ok(()),
            Err(err) if err.downcast_ref::<MissingRead>().is_some_and(|e| &e.0 == b) => {
                if self.missing(&keys).await? == keys {
                    return Err(lost().into());
                }
                bail!("final object loss not confirmed")
            }
            Err(err) => Err(err),
        }
    }
}

pub async fn run_graph(variant: Variant) -> Result<Value> {
    let (policy, platform) = load_policy()?;
    let pins = policy
        .graph
        .as_ref()
        .context("graph not enabled in execution policy")?
        .select(variant)
        .context("validate graph controls")?;
    let tmp = tempfile::Builder::new()
        .prefix("kiri-graph-")
        .tempdir_in("/var/tmp")
        .context("allocate graph scratch")?;
    let channel = connect(&policy).await?;
    let worker = Live {
        policy: &policy,
        platform: &platform,
        pins,
        variant,
        tmp: tmp.path(),
        cas: Remote::from_channel(channel.clone(), &policy.instance, true),
        channel,
        execute_calls: Cell::new(0),
        final_reads: Cell::new((0, 0)),
    };
    let report = timeout(Duration::from_secs(600), schedule::schedule(&worker))
        .await
        .context("graph deadline")?
        .context("execute or verify graph")?;
    let (all_reads, all_bytes) = worker.reads()?;
    let (final_reads, final_bytes) = worker.final_reads.get();
    ensure!(
        final_reads >= 1
            && final_bytes == pins[&Unit::Answer].size
            && (all_reads, all_bytes) == (final_reads, final_bytes),
        "unexpected artifact transfer"
    );
    let client_hits = report
        .jobs
        .iter()
        .filter(|j| j.resolution.client_ac == cache::Lookup::Hit)
        .count();
    let server_hits = report
        .jobs
        .iter()
        .filter(|j| j.resolution.server_cached_result == Some(true))
        .count();
    let executions = report
        .jobs
        .iter()
        .filter(|j| j.resolution.server_cached_result == Some(false))
        .count();
    Ok(
        json!({"client_ac_hits":client_hits, "server_cache_hits":server_hits, "reported_executions":executions,
        "physical_worker_starts":null, "outcome":"graph-verified", "variant":variant, "worker_image":policy.worker_image, "action_platform":platform.properties,
        "instance":policy.instance, "schedule":report,
        "execute_calls":worker.execute_calls.get(), "parallel_limit":schedule::WIDTH, "verified_output":pins[&Unit::Answer],
        "final_read_attempts":final_reads, "intermediate_read_attempts":all_reads-final_reads,
        "intermediate_download_bytes":all_bytes-final_bytes, "cas":worker.cas.stats()}),
    )
}
