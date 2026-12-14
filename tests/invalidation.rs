//! Planner-only simulation. No Cargo child, tracing service, filesystem, or cache.
use cargo_kiri::{
    Action, Basis, Blob, CapturedInputs, Coverage, Graph, Input, InputView, Need, Plan,
};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

#[path = "common/dag.rs"]
mod dag;

type Id = &'static str;
const NODES: [Id; 4] = ["script", "expansion", "pure", "app"];
type Kept = BTreeSet<Id>;
type Map = BTreeMap<Id, Id>;

#[derive(Clone, Serialize)]
struct World {
    files: Map,
    env: Map,
    feature: bool, // resolved feature of the build-script unit
    target: Id,    // compilation target of the crate invoking the proc macro
    program: Id,   // static identity of the build script itself
    ambient: Id,   // value read by an unclassified operation
}

impl Default for World {
    fn default() -> Self {
        Self {
            files: Map::from([("schema", "one"), ("detail", "A")]),
            env: Map::new(),
            feature: false,
            target: "host",
            program: "v1",
            ambient: "a",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Trace {
    Complete,
    InsideEnvelope,
    OutsideEnvelope,
    NoRecord,
    NoCurrentAnswer,
}

// Reference interpreter: output is the sequence of values the little program
// actually sees. None (absent) is different from Some(""). No recipe, digest,
// observation list, invalidation rule, or Plan is used here.
fn execute(w: &World, trace: Trace) -> BTreeMap<Id, Vec<Option<Id>>> {
    let file = |k| w.files.get(k).copied();
    let env = |k| w.env.get(k).copied();
    let mut script = vec![
        Some(w.program),
        Some(if w.feature { "on" } else { "off" }),
        file("optional"),
        env("MODE"),
    ];
    if file("optional").is_some() {
        script.push(file("detail"));
    }
    if matches!(trace, Trace::InsideEnvelope | Trace::OutsideEnvelope) {
        script.push(Some(w.ambient));
    }
    let expansion = vec![Some(w.target), file("schema"), env("MACRO")];
    let pure = vec![Some("pure")];
    let app = [script.as_slice(), expansion.as_slice(), pure.as_slice()].concat();
    BTreeMap::from([
        ("script", script),
        ("expansion", expansion),
        ("pure", pure),
        ("app", app),
    ])
}

fn graph(w: &World) -> Graph {
    NODES
        .into_iter()
        .map(|id| {
            let inputs = Blob::bytes(if id == "script" {
                w.program.as_bytes()
            } else {
                id.as_bytes()
            });
            let deps = if id == "app" {
                ["script", "expansion", "pure"]
                    .map(|n| Need::new(n, "out"))
                    .to_vec()
            } else {
                vec![]
            };
            (id.to_owned(), Action { inputs, deps })
        })
        .collect()
}

// Supply a prior run's trace, never a trace inferred from the reader's branch.
// This adapter is separate from execute(): it doesn't inspect simulated outputs.
fn fixture(
    old: &World,
    new: &World,
    trace: Trace,
    sealed: bool,
) -> (
    Plan,
    BTreeMap<String, CapturedInputs>,
    BTreeMap<String, InputView>,
) {
    let plan = |w| Plan::new(graph(w), vec![Need::new("app", "out")]).unwrap();
    let a = plan(old);
    let mut prior = BTreeMap::new();
    let mut current = BTreeMap::new();
    for id in NODES {
        let file = |k: &str| Input::File(k.to_owned());
        let env = |k: &str| Input::Env(k.to_owned());
        let mut reads = match id {
            "script" => vec![file("optional"), env("MODE")],
            "expansion" => vec![file("schema"), env("MACRO")],
            _ => vec![],
        };
        if id == "script" && old.files.contains_key("optional") {
            reads.push(file("detail"));
        }
        let view = |w: &World| InputView {
            features: if id == "script" && w.feature {
                BTreeSet::from(["fast".into()])
            } else {
                BTreeSet::new()
            },
            target: if id == "expansion" { w.target } else { "host" }.to_owned(),
            values: reads
                .iter()
                .map(|input| {
                    let value = match input {
                        Input::File(k) => w.files.get(k.as_str()),
                        Input::Env(k) => w.env.get(k.as_str()),
                    };
                    (input.clone(), value.map(|s| Blob::bytes(s.as_bytes())))
                })
                .collect(),
            sealed_envelope: sealed.then(|| Blob::of(w).unwrap()),
        };
        let mut now = view(new);
        let coverage = match (id, trace) {
            ("script", Trace::NoRecord) => {
                current.insert(id.into(), now);
                continue;
            }
            ("script", Trace::InsideEnvelope) => Coverage::UnknownInsideEnvelope,
            ("script", Trace::OutsideEnvelope) => Coverage::Unbounded,
            ("script", Trace::NoCurrentAnswer) => {
                now.values.remove(&file("optional"));
                Coverage::Complete
            }
            _ => Coverage::Complete,
        };
        prior.insert(
            id.into(),
            CapturedInputs {
                recipe: a.recipe(id).clone(),
                coverage,
                view: view(old),
            },
        );
        current.insert(id.into(), now);
    }
    (plan(new), prior, current)
}

fn retained(old: &World, new: &World, trace: Trace, sealed: bool) -> Kept {
    let (plan, prior, current) = fixture(old, new, trace, sealed);
    let kept = plan.retained_from(&prior, &current);
    NODES
        .into_iter()
        .filter(|id| kept.contains_key(*id))
        .collect()
}

#[test]
fn edits_drop_exactly_the_candidates_with_a_path_to_changed_input() {
    // Each unit reads its own optional file. An edit creates that file;
    // recipes stay identical, so recipe changes can't mask lost propagation.
    let view = |id: &str, edits: u8| InputView {
        features: BTreeSet::new(),
        target: "host".into(),
        values: BTreeMap::from([(
            Input::File(id.into()),
            (dag::bit(id) & edits != 0).then(|| Blob::bytes(b"")),
        )]),
        sealed_envelope: None,
    };
    for shape in dag::SHAPES {
        let graph = dag::graph(shape);
        let footprints = dag::NODES.map(|id| {
            let reads = dag::paths(&graph, &Need::new(id, "lib"))
                .iter()
                .fold(0, |reads, (_, end)| reads | dag::bit(&end.action));
            (id, reads)
        });
        let p = Plan::new(graph, vec![Need::new("app", "tests")]).unwrap();
        let prior = dag::NODES
            .into_iter()
            .map(|id| {
                (
                    id.into(),
                    CapturedInputs {
                        recipe: p.recipe(id).clone(),
                        coverage: Coverage::Complete,
                        view: view(id, 0),
                    },
                )
            })
            .collect();
        for edits in dag::MASKS {
            let current = dag::NODES
                .into_iter()
                .map(|id| (id.into(), view(id, edits)))
                .collect();
            let expected = footprints
                .into_iter()
                .filter(|(_, reads)| reads & edits == 0)
                .map(|(id, _)| (id, Basis::Observations))
                .collect::<BTreeMap<_, _>>();
            assert_eq!(
                p.retained_from(&prior, &current),
                expected,
                "shape {shape:06b}, edits {edits:04b}"
            );
        }
    }
}

#[test]
fn equal_envelope_cannot_overrule_contradictory_evidence() {
    let w = World::default();
    let (plan, prior, mut current) = fixture(&w, &w, Trace::NoCurrentAnswer, true);
    let kept = plan.retained_from(&prior, &current);
    assert_eq!(kept["script"], Basis::WholeEnvelope);
    assert_eq!(kept["expansion"], Basis::Observations);
    let script = current.get_mut("script").unwrap();
    script
        .values
        .insert(Input::Env("MODE".into()), Some(Blob::bytes(b"")));
    let kept = plan.retained_from(&prior, &current);
    assert!(!kept.contains_key("script") && !kept.contains_key("app"));
    assert!(kept.contains_key("expansion"));
}

#[test]
fn missing_reader_evidence_propagates_past_an_intermediate_candidate() {
    let w = World::default();
    let (_, mut prior, mut current) = fixture(&w, &w, Trace::Complete, false);
    let mut g = graph(&w);
    g.get_mut("expansion")
        .unwrap()
        .deps
        .push(Need::new("script", "out"));
    g.get_mut("app")
        .unwrap()
        .deps
        .retain(|d| d.action != "script");
    let plan = Plan::new(g, vec![Need::new("app", "out")]).unwrap();
    for (id, record) in &mut prior {
        record.recipe = plan.recipe(id).clone();
    }
    assert_eq!(plan.retained_from(&prior, &current).len(), NODES.len());
    current.remove("script");
    assert_eq!(
        plan.retained_from(&prior, &current),
        BTreeMap::from([("pure", Basis::Observations)])
    );
}

fn variants() -> Vec<World> {
    let base = World::default();
    let mut out = vec![base.clone()];
    for (name, value) in [
        ("optional", Some("")),
        ("optional", Some("enabled")),
        ("detail", Some("B")),
        ("schema", None),
        ("schema", Some("two")),
        ("README", Some("edited")),
    ] {
        let mut w = base.clone();
        if let Some(v) = value {
            w.files.insert(name, v);
        } else {
            w.files.remove(name);
        }
        out.push(w);
    }
    let mut switched = base.clone();
    switched
        .files
        .extend([("optional", "enabled"), ("detail", "B")]);
    out.push(switched);
    for (key, value) in [
        ("MODE", ""),
        ("MODE", "release"),
        ("MACRO", ""),
        ("MACRO", "alt"),
        ("OTHER", "noise"),
    ] {
        let mut w = base.clone();
        w.env.insert(key, value);
        out.push(w);
    }
    out.extend([
        World {
            feature: true,
            ..base.clone()
        },
        World {
            target: "cross",
            ..base.clone()
        },
        World {
            program: "v2",
            ..base.clone()
        },
        World {
            ambient: "b",
            ..base
        },
    ]);
    out
}

#[test]
fn complete_reads_match_fresh_execution_across_directed_edits() {
    let worlds = variants();
    for (i, old) in worlds.iter().enumerate() {
        let before = execute(old, Trace::Complete);
        for (j, new) in worlds.iter().enumerate() {
            let after = execute(new, Trace::Complete);
            let kept = retained(old, new, Trace::Complete, true);
            let expected: Kept = NODES
                .into_iter()
                .filter(|id| before[id] == after[id])
                .collect();
            // First distinguish stale reuse from unnecessarily dropping a sound candidate.
            assert!(
                kept.is_subset(&expected),
                "stale simulated bytes on edit {i}->{j}: {kept:?} vs {expected:?}"
            );
            assert_eq!(kept, expected, "unnecessary invalidation on edit {i}->{j}");
        }
    }
}

#[test]
fn unknown_reads_need_an_equal_closed_envelope_or_a_rebuild() {
    let base = World::default();
    let mut other = base.clone();
    other.files.insert("unrelated", "changed");
    let hidden = World {
        ambient: "b",
        ..base.clone()
    };
    assert_ne!(
        execute(&base, Trace::InsideEnvelope)["app"],
        execute(&hidden, Trace::InsideEnvelope)["app"]
    );
    let unaffected = Kept::from(["expansion", "pure"]);
    for trace in [Trace::InsideEnvelope, Trace::NoCurrentAnswer] {
        assert_eq!(retained(&base, &base, trace, true), Kept::from(NODES));
        for changed in [&other, &hidden] {
            assert_eq!(retained(&base, changed, trace, true), unaffected);
        }
        assert_eq!(retained(&base, &base, trace, false), unaffected);
    }
    for trace in [Trace::OutsideEnvelope, Trace::NoRecord] {
        assert_eq!(retained(&base, &base, trace, true), unaffected);
    }
}
