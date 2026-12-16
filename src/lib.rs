#![recursion_limit = "256"]
//! Cargo-native build planning, session dispatch and verified result storage.
//!
//! [`Plan::new`] computes recipe identities bottom-up. [`Plan::ready`] then
//! asks for work top-down: a final hit never requests intermediate products.
//! Feed each result to [`Plan::observe`] before requesting the next wave.
//! The caller verifies payloads and executes tests; a manifest is not a verdict.
extern crate self as cargo_kiri;

mod checkout;
pub mod session;
#[cfg(target_os = "linux")]
include!("linux.rs");

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;

pub mod session_action;

#[cfg(target_os = "linux")]
pub mod artifacts;
#[cfg(target_os = "linux")]
pub mod auth;
#[cfg(all(
    target_os = "linux",
    feature = "remote-execution",
    not(feature = "offline-proof")
))]
pub mod execution;
#[cfg(target_os = "linux")]
pub mod native_session;
#[cfg(target_os = "linux")]
mod proto;
#[cfg(target_os = "linux")]
pub mod remote;
#[cfg(unix)]
pub mod session_adapter;
#[cfg(target_os = "linux")]
pub mod session_issuer;
#[cfg(target_os = "linux")]
pub mod session_store;

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Blob {
    pub hash: String,
    pub size: u64,
}

impl Blob {
    pub fn bytes(bytes: &[u8]) -> Self {
        Self {
            hash: format!("{:x}", Sha256::digest(bytes)),
            size: bytes.len() as u64,
        }
    }
    pub fn read(mut input: impl Read) -> Result<Self> {
        let mut h = Sha256::new();
        let size = std::io::copy(&mut input, &mut h)?;
        Ok(Self {
            hash: format!("{:x}", h.finalize()),
            size,
        })
    }
    pub fn of(value: &impl Serialize) -> Result<Self> {
        Ok(Self::bytes(&serde_json::to_vec(value)?))
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.size <= 64 << 30
                && self.hash.len() == 64
                && self
                    .hash
                    .bytes()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
            "invalid digest"
        );
        Ok(())
    }
}

pub fn safe(name: &str) -> Result<()> {
    ensure!(
        name.len() <= 4096
            && !name.contains('\\')
            && !name.chars().any(char::is_control)
            && name.split('/').all(|s| !matches!(s, "" | "." | "..")),
        "unsafe output path"
    );
    Ok(())
}

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize)]
pub struct Need {
    pub action: String,
    pub output: String,
}
impl Need {
    pub fn new(action: &str, output: &str) -> Self {
        Self {
            action: action.to_owned(),
            output: output.to_owned(),
        }
    }
}

#[derive(Debug)]
pub struct Action {
    pub inputs: Blob,
    pub deps: Vec<Need>,
}
pub type Graph = BTreeMap<String, Action>;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub recipe: Blob,
    pub execution: Blob,
    pub outputs: BTreeMap<String, Blob>,
}

impl Manifest {
    pub fn validate(&self, expected: &Blob) -> Result<()> {
        ensure!(
            &self.recipe == expected && !self.outputs.is_empty() && self.outputs.len() <= 200_000,
            "manifest mismatch"
        );
        self.execution.validate()?;
        let mut total = 0u64;
        for (name, blob) in &self.outputs {
            safe(name)?;
            blob.validate()?;
            total += blob.size;
            ensure!(total <= 64 << 30, "manifest too large");
        }
        Ok(())
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum Work {
    Lookup(String),
    Build(String, Blob),
}

/// Identity of a read in the unit's bound namespace. File names must resolve the
/// same way on both sides (including cwd and mount identity in the static recipe).
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Input {
    File(String),
    Env(String),
}

/// One unit's snapshot. A map entry of `None` is a witnessed absence; a missing
/// entry is *unknown*. A present digest covers the observable result of the read.
/// A content digest alone cannot describe metadata, enumeration or link traversal.
pub struct InputView {
    pub features: BTreeSet<String>,
    pub target: String,
    pub values: BTreeMap<Input, Option<Blob>>,
    /// Supplied only for a sealed, deterministic input universe. A workspace tree
    /// digest alone does not cover environment, host tools or ambient effects.
    pub sealed_envelope: Option<Blob>,
}

/// Coverage is evidence from the producer of these specific outputs, not a
/// build script's declarations or a list of files mentioned in dep-info.
/// `Complete` requires a deterministic action with every dynamic observation
/// represented. Uncontrolled clocks, races or mutable external state are unbounded.
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Coverage {
    Complete,
    UnknownInsideEnvelope,
    Unbounded,
}

pub struct CapturedInputs {
    pub recipe: Blob,
    pub coverage: Coverage,
    pub view: InputView,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Basis {
    Observations,
    WholeEnvelope,
}

impl CapturedInputs {
    fn basis(&self, recipe: &Blob, now: &InputView) -> Option<Basis> {
        let then = &self.view;
        if self.coverage == Coverage::Unbounded
            || &self.recipe != recipe
            || then.target != now.target
            || then.features != now.features
        {
            return None;
        }
        let mut coarse = self.coverage == Coverage::UnknownInsideEnvelope;
        for (read, old) in &then.values {
            if let Some(value) = old {
                value.validate().ok()?;
            }
            match now.values.get(read) {
                Some(value) if value != old => return None,
                Some(_) => (),
                None => coarse = true,
            }
        }
        if !coarse {
            return Some(Basis::Observations);
        }
        let envelope = then.sealed_envelope.as_ref()?;
        envelope.validate().ok()?;
        (now.sealed_envelope.as_ref() == Some(envelope)).then_some(Basis::WholeEnvelope)
    }
}

/// One build request. Dependencies stay ordered in the graph for hashing;
/// demand groups output names so each action is scheduled only once.
pub struct Plan {
    graph: Graph,
    ids: BTreeMap<String, Blob>,
    wanted: BTreeMap<String, BTreeSet<String>>,
    misses: BTreeSet<String>,
    available: BTreeMap<String, Manifest>,
}

fn demand(wanted: &mut BTreeMap<String, BTreeSet<String>>, need: Need) {
    wanted.entry(need.action).or_default().insert(need.output);
}

impl Plan {
    pub fn new(graph: Graph, roots: Vec<Need>) -> Result<Self> {
        ensure!(!roots.is_empty() && graph.len() <= 100_000, "invalid graph");
        let mut ids = BTreeMap::new();
        let mut incoming = BTreeMap::new();
        let mut outgoing = BTreeMap::<&str, Vec<&str>>::new();
        let mut queue = Vec::new();
        for (name, a) in &graph {
            a.inputs.validate()?;
            incoming.insert(name.as_str(), a.deps.len());
            if a.deps.is_empty() {
                queue.push(name.as_str());
            }
            for dep in &a.deps {
                safe(&dep.output)?;
                outgoing.entry(&dep.action).or_default().push(name);
            }
        }
        while let Some(name) = queue.pop() {
            let a = &graph[name];
            let deps: Vec<_> = a.deps.iter().map(|d| (d, &ids[&d.action])).collect();
            let id = Blob::of(&("kiri/recipe/1", name, &a.inputs, deps))?;
            ids.insert(name.to_owned(), id);
            for &next in outgoing.get(name).into_iter().flatten() {
                let missing = incoming.get_mut(next).context("unknown edge")?;
                *missing -= 1;
                if *missing == 0 {
                    queue.push(next);
                }
            }
        }
        ensure!(ids.len() == graph.len(), "cycle or missing dependency");
        let mut wanted = BTreeMap::new();
        for root in roots {
            ensure!(graph.contains_key(&root.action), "missing root");
            safe(&root.output)?;
            demand(&mut wanted, root);
        }
        Ok(Self {
            graph,
            ids,
            wanted,
            misses: BTreeSet::new(),
            available: BTreeMap::new(),
        })
    }

    pub fn recipe(&self, name: &str) -> &Blob {
        &self.ids[name]
    }
    /// Materialize exactly the named operands used to compute this execution.
    pub fn operands(&self, name: &str) -> &[Need] {
        &self.graph[name].deps
    }

    /// Invalidation comparison against a *single concrete prior run*. The caller
    /// supplies evidence paired with those outputs (also for ordinary/static nodes),
    /// the complete dependency graph, and immutable reader snapshots. For a proc
    /// macro, attribute reads to the invocation using it, not just its library.
    /// No record or no current view means rebuild. Propagate that decision before
    /// offering even a root candidate: a final recipe lookup would skip its children.
    ///
    /// This reports the local basis for retaining each candidate. It does not
    /// construct reusable keys from old read sets, authorize lookup/publication,
    /// or change `ready`. After a rebuild a new run may observe different reads.
    pub fn retained_from(
        &self,
        prior: &BTreeMap<String, CapturedInputs>,
        current: &BTreeMap<String, InputView>,
    ) -> BTreeMap<&str, Basis> {
        let mut kept = BTreeMap::new();
        let mut dependents = BTreeMap::<&str, Vec<&str>>::new();
        let mut dirty = Vec::new();
        for (id, unit) in &self.graph {
            for dep in &unit.deps {
                dependents.entry(dep.action.as_str()).or_default().push(id);
            }
            match prior
                .get(id)
                .zip(current.get(id))
                .and_then(|(old, now)| old.basis(self.recipe(id), now))
            {
                Some(basis) => {
                    kept.insert(id.as_str(), basis);
                }
                None => dirty.push(id.as_str()),
            }
        }
        while let Some(node) = dirty.pop() {
            for &user in dependents.get(node).into_iter().flatten() {
                if kept.remove(user).is_some() {
                    dirty.push(user);
                }
            }
        }
        kept
    }

    pub fn observe(&mut self, name: &str, hit: Option<Manifest>) -> Result<()> {
        let outputs = self.wanted.get(name).context("unexpected response")?;
        ensure!(!self.available.contains_key(name), "unexpected response");
        if let Some(item) = hit {
            item.validate(self.recipe(name))?;
            for output in outputs {
                ensure!(
                    item.outputs.contains_key(output),
                    "missing requested output"
                );
            }
            // A build consumes this plan's concrete operands. A leaf has none,
            // so its execution is equally knowable on a lookup. A non-leaf
            // hit describes the cache producer's run: do not open its pruned
            // edges or substitute operands observed through another branch.
            if self.misses.contains(name) || self.operands(name).is_empty() {
                ensure!(
                    self.execution(name)?.as_ref() == Some(&item.execution),
                    "wrong execution"
                );
            }
            self.available.insert(name.to_owned(), item);
        } else {
            ensure!(!self.misses.contains(name), "repeated miss");
            for dep in &self.graph[name].deps {
                if let Some(item) = self.available.get(&dep.action) {
                    ensure!(
                        item.outputs.contains_key(&dep.output),
                        "missing shared output"
                    );
                }
            }
            self.misses.insert(name.to_owned());
            for dep in &self.graph[name].deps {
                demand(&mut self.wanted, dep.clone());
            }
        }
        Ok(())
    }

    /// Known once all operands have manifests (including on a leaf lookup).
    pub fn execution(&self, name: &str) -> Result<Option<Blob>> {
        let mut operands = Vec::new();
        for dep in &self.graph[name].deps {
            let Some(item) = self.available.get(&dep.action) else {
                return Ok(None);
            };
            operands.push((
                dep,
                item.outputs.get(&dep.output).context("absent operand")?,
            ));
        }
        Ok(Some(Blob::of(&(
            "kiri/execute/1",
            self.recipe(name),
            operands,
        ))?))
    }

    /// Deterministic bounded wave. Apply all observations before requesting the next wave.
    pub fn ready(&self, limit: usize) -> Result<Vec<Work>> {
        ensure!((1..=256).contains(&limit), "invalid parallelism");
        let mut wave = Vec::new();
        for name in self.wanted.keys() {
            if self.available.contains_key(name) {
                continue;
            }
            if !self.misses.contains(name) {
                wave.push(Work::Lookup(name.clone()));
            } else if let Some(exec) = self.execution(name)? {
                wave.push(Work::Build(name.clone(), exec));
            }
            if wave.len() == limit {
                break;
            }
        }
        if wave.is_empty() && self.wanted.len() != self.available.len() {
            bail!("blocked graph");
        }
        Ok(wave)
    }

    pub fn downloads(&self) -> Result<BTreeMap<Need, Blob>> {
        let mut out = BTreeMap::new();
        for (name, outputs) in &self.wanted {
            if self.misses.contains(name) {
                continue;
            }
            let Some(item) = self.available.get(name) else {
                continue;
            };
            for output in outputs {
                let blob = item.outputs.get(output).context("missing output")?;
                out.insert(Need::new(name, output), blob.clone());
            }
        }
        Ok(out)
    }
}
