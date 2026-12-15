//! Parent-only artifact store, empty reader target, and a fresh verdict per edit.
//! Exercises `Plan::retained_from`, not Cargo, rustc, a CAS, or libtest. Every
//! unit is materialized in topological order (no root-hit pruning); compile calls
//! count simulated work, not time saved. The clean oracle shares the toy compiler
//! and graph, but has no access to parent artifacts, evidence, or reuse decisions.
use cargo_kiri::{Action, Blob, CapturedInputs, Coverage, Graph, InputView, Need, Plan};
use std::collections::BTreeMap;

const UNITS: [&str; 3] = ["left", "right", "app"];
// The two libraries return their source byte; the app adds its own byte.
fn plan(src: [u8; 3]) -> Plan {
    let graph: Graph = UNITS
        .into_iter()
        .zip(src)
        .map(|(id, byte)| {
            (
                id.into(),
                Action {
                    inputs: Blob::bytes(&[byte]),
                    deps: if id == "app" {
                        vec![Need::new("left", "out"), Need::new("right", "out")]
                    } else {
                        vec![]
                    },
                },
            )
        })
        .collect();
    Plan::new(graph, vec![Need::new("app", "out")]).unwrap()
}
fn view() -> InputView {
    InputView {
        features: Default::default(),
        target: "host".into(),
        values: Default::default(),
        sealed_envelope: None,
    }
}

#[derive(Default)]
struct Target {
    outputs: BTreeMap<&'static str, u8>,
    builds: Vec<&'static str>,
}

impl Target {
    fn compile(&mut self, plan: &Plan, id: &'static str, source: u8) {
        self.builds.push(id);
        let output = plan.operands(id).iter().fold(source, |value, dep| {
            value + self.outputs[dep.action.as_str()]
        });
        self.outputs.insert(id, output);
    }
}

fn clean(plan: &Plan, src: [u8; 3]) -> Target {
    let mut target = Target::default();
    for (id, source) in UNITS.into_iter().zip(src) {
        target.compile(plan, id, source);
    }
    target
}

#[test]
fn first_edit_reuses_only_verified_units_and_runs_the_test() {
    let src = [1, 2, 0];
    let parent = plan(src);
    let prior = || {
        UNITS
            .into_iter()
            .map(|id| {
                (
                    id.into(),
                    CapturedInputs {
                        recipe: parent.recipe(id).clone(),
                        coverage: Coverage::Complete,
                        view: view(),
                    },
                )
            })
            .collect()
    };
    // Freeze parent outputs and expected digests BEFORE selecting an edit.
    let store = clean(&parent, src).outputs;
    let digests = store
        .iter()
        .map(|(&id, &byte)| (id, Blob::bytes(&[byte])))
        .collect::<BTreeMap<_, _>>();
    for (
        name,
        edited,
        runtime_expected,
        missing_evidence,
        damaged,
        expected_builds,
        expected_pass,
    ) in [
        ("app edit", [1, 2, 1], 3, None, None, vec!["app"], false),
        (
            "library edit",
            [4, 2, 0],
            3,
            None,
            None,
            vec!["left", "app"],
            false,
        ),
        // The left and app edits cancel: even the stale executable passes.
        // Only checking the verdict or final byte would miss stale leaf output.
        (
            "compensating edits",
            [0, 2, 1],
            3,
            None,
            None,
            vec!["left", "app"],
            true,
        ),
        ("runtime-only edit", src, 4, None, None, vec![], false),
        ("unrelated edit", src, 3, None, None, vec![], true),
        (
            "missing parent evidence",
            src,
            3,
            Some("left"),
            None,
            vec!["left", "app"],
            true,
        ),
        (
            "damaged parent library plus app edit",
            [1, 2, 1],
            3,
            None,
            Some("left"),
            vec!["left", "app"],
            false,
        ),
        (
            "damaged executable",
            src,
            3,
            None,
            Some("app"),
            vec!["app"],
            true,
        ),
    ] {
        let mut evidence: BTreeMap<String, CapturedInputs> = prior();
        if let Some(id) = missing_evidence {
            evidence.remove(id);
        }
        let current = UNITS.into_iter().map(|id| (id.into(), view())).collect();
        let reader = plan(edited);
        let kept = reader.retained_from(&evidence, &current);
        let mut target = Target::default();
        for (id, source) in UNITS.into_iter().zip(edited) {
            let mut byte = store[id];
            if damaged == Some(id) {
                byte ^= 0xff;
            }
            if kept.contains_key(id) && Blob::bytes(&[byte]) == digests[id] {
                target.outputs.insert(id, byte);
            } else {
                target.compile(&reader, id, source);
            }
        }
        assert_eq!(
            target.outputs,
            clean(&reader, edited).outputs,
            "{name}: stale artifact"
        );
        // Evaluate the materialized executable with the CURRENT runtime input.
        assert_eq!(
            target.outputs["app"] == runtime_expected,
            expected_pass,
            "{name}"
        );
        assert_eq!(
            target.builds, expected_builds,
            "{name}: unexpected compiler work"
        );
    }
}
