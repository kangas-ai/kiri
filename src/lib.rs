//! Pure dependency planning: only a lookup miss opens that node's dependency edges.
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;

mod proto;
pub mod remote;

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Blob { pub hash: String, pub size: u64 }

impl Blob {
    pub fn bytes(bytes: &[u8]) -> Self {
        Self { hash: format!("{:x}", Sha256::digest(bytes)), size: bytes.len() as u64 }
    }
    pub fn read(mut input: impl Read) -> Result<Self> {
        let mut h = Sha256::new();
        let size = std::io::copy(&mut input, &mut h)?;
        Ok(Self { hash: format!("{:x}", h.finalize()), size })
    }
    pub fn of(value: &impl Serialize) -> Result<Self> {
        Ok(Self::bytes(&serde_json::to_vec(value)?))
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(self.size <= 64 << 30 && self.hash.len() == 64 &&
            self.hash.bytes().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()), "invalid digest");
        Ok(())
    }
}

pub fn safe(name: &str) -> Result<()> {
    ensure!(name.len() <= 4096 && !name.contains('\\') && !name.chars().any(char::is_control) &&
        name.split('/').all(|s| !matches!(s, "" | "." | "..")), "unsafe output path");
    Ok(())
}

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize)]
pub struct Need { pub action: String, pub output: String }
impl Need {
    pub fn new(action: &str, output: &str) -> Self {
        Self { action: action.to_owned(), output: output.to_owned() }
    }
}

#[derive(Debug)]
pub struct Action { pub inputs: Blob, pub deps: Vec<Need> }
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
        ensure!(&self.recipe == expected && !self.outputs.is_empty() && self.outputs.len() <= 200_000,
            "manifest mismatch");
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
pub enum Work { Lookup(String), Build(String, Blob) }

pub struct Plan {
    graph: Graph,
    ids: BTreeMap<String, Blob>,
    wanted: BTreeSet<Need>,
    misses: BTreeSet<String>,
    available: BTreeMap<String, Manifest>,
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
            if a.deps.is_empty() { queue.push(name.as_str()); }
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
                if *missing == 0 { queue.push(next); }
            }
        }
        ensure!(ids.len() == graph.len(), "cycle or missing dependency");
        for root in &roots {
            ensure!(graph.contains_key(&root.action), "missing root");
            safe(&root.output)?;
        }
        Ok(Self { graph, ids, wanted: roots.into_iter().collect(), misses: BTreeSet::new(),
                  available: BTreeMap::new() })
    }

    pub fn recipe(&self, name: &str) -> &Blob { &self.ids[name] }

    pub fn observe(&mut self, name: &str, hit: Option<Manifest>) -> Result<()> {
        ensure!(self.wanted.iter().any(|d| d.action == name) && !self.available.contains_key(name),
            "unexpected response");
        if let Some(item) = hit {
            item.validate(self.recipe(name))?;
            for edge in self.wanted.iter().filter(|n| n.action == name) {
                ensure!(item.outputs.contains_key(&edge.output), "missing requested output");
            }
            if self.misses.contains(name) {
                ensure!(self.execution(name)?.as_ref() == Some(&item.execution), "wrong execution");
            }
            self.available.insert(name.to_owned(), item);
        } else {
            ensure!(!self.misses.contains(name), "repeated miss");
            for dep in &self.graph[name].deps {
                if let Some(item) = self.available.get(&dep.action) {
                    ensure!(item.outputs.contains_key(&dep.output), "missing shared output");
                }
            }
            self.misses.insert(name.to_owned());
            self.wanted.extend(self.graph[name].deps.iter().cloned());
        }
        Ok(())
    }

    fn execution(&self, name: &str) -> Result<Option<Blob>> {
        let mut operands = Vec::new();
        for dep in &self.graph[name].deps {
            let Some(item) = self.available.get(&dep.action) else { return Ok(None) };
            operands.push((dep, item.outputs.get(&dep.output).context("absent operand")?));
        }
        Ok(Some(Blob::of(&("kiri/execute/1", self.recipe(name), operands))?))
    }

    /// Deterministic bounded wave. Apply all observations before requesting the next wave.
    pub fn ready(&self, limit: usize) -> Result<Vec<Work>> {
        ensure!((1..=256).contains(&limit), "invalid parallelism");
        let mut seen = BTreeSet::new();
        let mut wave = Vec::new();
        for need in &self.wanted {
            let name = &need.action;
            if !seen.insert(name) || self.available.contains_key(name) { continue; }
            if !self.misses.contains(name) {
                wave.push(Work::Lookup(name.clone()));
            } else if let Some(exec) = self.execution(name)? {
                wave.push(Work::Build(name.clone(), exec));
            }
            if wave.len() == limit { break; }
        }
        if wave.is_empty() && seen.len() != self.available.len() { bail!("blocked graph"); }
        Ok(wave)
    }

    pub fn downloads(&self) -> Result<BTreeMap<Need, Blob>> {
        let mut out = BTreeMap::new();
        for edge in &self.wanted {
            if self.misses.contains(&edge.action) { continue; }
            if let Some(item) = self.available.get(&edge.action) {
                out.insert(edge.clone(), item.outputs.get(&edge.output).context("missing output")?.clone());
            }
        }
        Ok(out)
    }
}
