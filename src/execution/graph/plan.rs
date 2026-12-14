use super::{
    super::{action, wire},
    Variant,
};
use crate::Blob;
use anyhow::{ensure, Result};
use prost::Message;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Unit {
    Leaf,
    Middle,
    Shared,
    Left,
    Right,
    Answer,
}
use Unit::*;
pub(super) const ALL: [Unit; 6] = [Leaf, Middle, Shared, Left, Right, Answer];
pub(super) type Outputs = BTreeMap<Unit, Blob>;

impl Unit {
    pub fn name(self) -> &'static str {
        match self {
            Leaf => "leaf",
            Middle => "middle",
            Shared => "shared",
            Left => "left",
            Right => "right",
            Answer => "answer",
        }
    }
    pub fn direct(self) -> &'static [Unit] {
        match self {
            Leaf | Shared => &[],
            Middle => &[Leaf],
            Left => &[Middle, Shared],
            Right => &[Shared],
            Answer => &[Left, Right],
        }
    }
    pub fn closure(self) -> BTreeSet<Unit> {
        let mut deps = BTreeSet::new();
        for &d in self.direct() {
            deps.insert(d);
            deps.extend(d.closure());
        }
        deps
    }
    // Longest downstream chain, assuming equal compile cost. Prefer the least slack on a ready frontier.
    pub fn priority(self) -> usize {
        1 + ALL
            .into_iter()
            .filter(|n| n.direct().contains(&self))
            .map(Unit::priority)
            .max()
            .unwrap_or(0)
    }
    pub fn changed(self) -> bool {
        self == Leaf || self.closure().contains(&Leaf)
    }
    pub fn output(self) -> String {
        if self == Answer {
            "answer.o".into()
        } else {
            format!("lib{}.rlib", self.name())
        }
    }
    fn source(self, variant: Variant) -> &'static [u8] {
        match self {
            Leaf if variant == Variant::Leaf => include_bytes!("fixture/leaf_changed.rs"),
            Leaf => include_bytes!("fixture/leaf.rs"),
            Middle => include_bytes!("fixture/middle.rs"),
            Shared => include_bytes!("fixture/shared.rs"),
            Left => include_bytes!("fixture/left.rs"),
            Right => include_bytes!("fixture/right.rs"),
            Answer => include_bytes!("fixture/answer.rs"),
        }
    }
}

/// The map contains sources/metadata to stage, NOT the referenced rlib payloads.
/// Transitive rlibs are discoverable via -Ldependency; only direct edges receive --extern.
pub(super) fn assemble(
    unit: Unit,
    variant: Variant,
    platform: &wire::Platform,
    deps: &Outputs,
) -> Result<action::Inputs> {
    ensure!(
        deps.keys().copied().collect::<BTreeSet<_>>() == unit.closure(),
        "incomplete operand set"
    );
    let mut blobs = BTreeMap::new();
    let file = |name, b: &Blob| wire::Node {
        name,
        digest: Some(b.into()),
    };
    let source = action::insert(&mut blobs, unit.source(variant).to_vec());
    let mut dirs = vec![];
    if !deps.is_empty() {
        let mut files: Vec<_> = deps.iter().map(|(d, b)| file(d.output(), b)).collect();
        files.sort_by(|a, b| a.name.cmp(&b.name));
        let dep_dir = action::insert(
            &mut blobs,
            wire::Directory {
                files,
                directories: vec![],
            }
            .encode_to_vec(),
        );
        dirs.push(file("deps".into(), &dep_dir));
    }
    let root = action::insert(
        &mut blobs,
        wire::Directory {
            files: vec![file("lib.rs".into(), &source)],
            directories: dirs,
        }
        .encode_to_vec(),
    );
    let mut argv: Vec<String> = [
        "/opt/rust/bin/rustc",
        "--sysroot=/opt/rust",
        "--edition=2021",
        "--crate-type=rlib",
        "--target=aarch64-unknown-linux-gnu",
        "-Cpanic=abort",
        "-Cdebuginfo=0",
        "-Copt-level=1",
        "-Cmetadata=kiri_graph_v1",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    argv.push(format!("--crate-name={}", unit.name()));
    if !deps.is_empty() {
        argv.push("-Ldependency=deps".into());
    }
    for &d in unit.direct() {
        argv.extend([
            "--extern".into(),
            format!("{}=deps/{}", d.name(), d.output()),
        ]);
    }
    if unit == Answer {
        argv.push("--emit=obj".into());
    }
    argv.extend(["lib.rs".into(), "-o".into(), unit.output()]);
    Ok(action::finish(blobs, root, argv, &unit.output(), platform))
}
