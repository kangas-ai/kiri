use cargo_kiri::{Action, Blob, Graph, Manifest, Need, Plan, Work};
use std::collections::{BTreeMap, BTreeSet};

#[path = "common/dag.rs"]
mod dag;

fn action(name: &str, deps: &[(&str, &str)]) -> Action {
    Action {
        inputs: Blob::bytes(name.as_bytes()),
        deps: deps
            .iter()
            .map(|(node, path)| Need::new(node, path))
            .collect(),
    }
}

fn diamond() -> Graph {
    BTreeMap::from([
        ("common".into(), action("common", &[])),
        ("left".into(), action("left", &[("common", "meta")])),
        ("right".into(), action("right", &[("common", "meta")])),
        (
            "suite".into(),
            action(
                "suite",
                &[("left", "lib"), ("right", "lib"), ("common", "lib")],
            ),
        ),
    ])
}

fn product(name: &str, output: &str) -> Blob {
    Blob::bytes(format!("{name}/{output}").as_bytes())
}

fn hit(plan: &Plan, name: &str) -> Manifest {
    Manifest {
        recipe: plan.recipe(name).clone(),
        execution: if plan.operands(name).is_empty() {
            plan.execution(name).unwrap().unwrap()
        } else {
            Blob::bytes(b"opaque cached execution")
        },
        outputs: ["lib", "meta", "tests"]
            .into_iter()
            .map(|p| (p.to_string(), product(name, p)))
            .collect(),
    }
}

fn plan() -> Plan {
    Plan::new(diamond(), vec![Need::new("suite", "tests")]).unwrap()
}

// Independent oracle: these equations describe the diamond above, not the
// planner's traversal. Every combination of hits must give the same answer
// regardless of wave size or the order in which replies arrive.
#[test]
fn every_diamond_cache_state_has_one_demand_frontier() {
    for mask in 0u8..16 {
        let cached: BTreeSet<_> = ["suite", "left", "right", "common"]
            .into_iter()
            .enumerate()
            .filter_map(|(i, name)| (mask & (1 << i) != 0).then_some(name))
            .collect();
        let mut expected = BTreeSet::from([Need::new("suite", "tests")]);
        if !cached.contains("suite") {
            expected.extend([
                Need::new("left", "lib"),
                Need::new("right", "lib"),
                Need::new("common", "lib"),
            ]);
            if !cached.contains("left") || !cached.contains("right") {
                expected.insert(Need::new("common", "meta"));
            }
        }
        check_frontier(plan, &cached, &expected, "diamond");
    }
}

fn check_frontier(
    plan: impl Fn() -> Plan,
    cached: &BTreeSet<&str>,
    expected: &BTreeSet<Need>,
    case: &str,
) {
    let actions: BTreeSet<_> = expected.iter().map(|n| n.action.clone()).collect();
    let builds: BTreeSet<_> = actions
        .iter()
        .filter(|n| !cached.contains(n.as_str()))
        .cloned()
        .collect();
    let downloads: BTreeMap<_, _> = expected
        .iter()
        .filter(|n| cached.contains(n.action.as_str()))
        .map(|n| (n.clone(), product(&n.action, &n.output)))
        .collect();
    let mut executions = BTreeMap::new();
    for limit in [1, 2, 4] {
        for reverse in [false, true] {
            let case = format!("{case}, hits {cached:?}, limit {limit}, reverse {reverse}");
            let mut p = plan();
            let mut looked_up = BTreeSet::new();
            let mut built = BTreeSet::new();
            loop {
                let mut wave = p.ready(limit).unwrap();
                assert!(wave.len() <= limit, "{case}");
                if wave.is_empty() {
                    break;
                }
                if reverse {
                    wave.reverse();
                }
                for work in wave {
                    let (name, reply) = match work {
                        Work::Lookup(name) => {
                            assert!(
                                looked_up.insert(name.clone()),
                                "duplicate lookup {name}: {case}"
                            );
                            let reply = cached.contains(name.as_str()).then(|| hit(&p, &name));
                            (name, reply)
                        }
                        Work::Build(name, execution) => {
                            assert!(built.insert(name.clone()), "duplicate build {name}: {case}");
                            let first = executions
                                .entry(name.clone())
                                .or_insert_with(|| execution.clone());
                            assert_eq!(
                                execution, *first,
                                "order-dependent build key for {name}: {case}"
                            );
                            let reply = Manifest {
                                execution,
                                ..hit(&p, &name)
                            };
                            (name, Some(reply))
                        }
                    };
                    p.observe(&name, reply)
                        .unwrap_or_else(|e| panic!("{name}: {e}: {case}"));
                }
            }
            assert_eq!(looked_up, actions, "{case}");
            assert_eq!(built, builds, "{case}");
            assert_eq!(p.downloads().unwrap(), downloads, "{case}");
        }
    }
}

#[test]
fn multi_root_demand_matches_unblocked_paths() {
    let roots = [Need::new("app", "tests"), Need::new("left", "meta")];
    for shape in dag::SHAPES {
        let graph = dag::graph(shape);
        let paths: Vec<_> = roots.iter().flat_map(|r| dag::paths(&graph, r)).collect();
        for hits in dag::MASKS {
            let cached = dag::NODES
                .into_iter()
                .filter(|n| dag::bit(n) & hits != 0)
                .collect();
            // A hit at the endpoint still demands its output. Only hits strictly
            // earlier on the path hide it; one unblocked path suffices.
            let expected = paths
                .iter()
                .filter(|(prefix, _)| prefix & hits == 0)
                .map(|(_, end)| end.clone())
                .collect();
            check_frontier(
                || Plan::new(dag::graph(shape), roots.to_vec()).unwrap(),
                &cached,
                &expected,
                &format!("shape {shape:06b}"),
            );
        }
    }
}

// Use two real Build requests as the producer's records, not a second
// implementation of the identity hash. Even identical output bytes don't make
// an old execution valid under a newly advertised recipe.
#[test]
fn a_leaf_hit_must_match_the_build_for_this_recipe() -> anyhow::Result<()> {
    let leaf = |input| {
        Plan::new(
            Graph::from([("unit".into(), action(input, &[]))]),
            vec![Need::new("unit", "artifact")],
        )
    };
    let build = |input| -> anyhow::Result<Manifest> {
        let mut p = leaf(input)?;
        p.observe("unit", None)?;
        let Some(Work::Build(_, execution)) = p.ready(1)?.pop() else {
            panic!("expected leaf build");
        };
        Ok(Manifest {
            recipe: p.recipe("unit").clone(),
            execution,
            outputs: BTreeMap::from([("artifact".into(), Blob::bytes(b"same product"))]),
        })
    };
    let old = build("before")?;
    let current = build("after")?;
    assert_ne!(old.recipe, current.recipe);
    assert_ne!(old.execution, current.execution);
    let mut reader = leaf("after")?;
    let stale = Manifest {
        execution: old.execution,
        ..current.clone()
    };
    assert!(reader.observe("unit", Some(stale)).is_err());
    assert_eq!(reader.ready(1)?, [Work::Lookup("unit".into())]);
    assert!(reader.downloads()?.is_empty());
    reader.observe("unit", Some(current))?;
    assert!(reader.ready(1)?.is_empty());
    Ok(())
}

#[test]
fn missing_late_operand_rejects_the_miss_without_opening_other_edges() {
    let mut graph = diamond();
    graph.insert("extra".into(), action("extra", &[]));
    // The unopened edge comes first: validating while mutating would leak it.
    graph
        .get_mut("left")
        .unwrap()
        .deps
        .insert(0, Need::new("extra", "lib"));
    let mut p = Plan::new(graph, vec![Need::new("suite", "tests")]).unwrap();
    p.observe("suite", None).unwrap();
    let mut common = hit(&p, "common");
    // Even an as-yet undemanded member must not admit a malformed blob.
    common.outputs.get_mut("meta").unwrap().hash.clear();
    assert!(p.observe("common", Some(common.clone())).is_err());
    common.outputs.remove("meta");
    p.observe("common", Some(common)).unwrap();
    let before = p.ready(4).unwrap();
    assert!(p.observe("left", None).is_err());
    assert_eq!(p.ready(4).unwrap(), before);
    p.observe("left", Some(hit(&p, "left"))).unwrap();
}

#[test]
fn a_final_hit_only_reads_its_requested_output() {
    let mut p = plan();
    assert_eq!(p.ready(4).unwrap(), [Work::Lookup("suite".into())]);
    p.observe("suite", Some(hit(&p, "suite"))).unwrap();
    let requested = p.downloads().unwrap();
    assert_eq!(requested.len(), 1);
    assert_eq!(
        requested[&Need::new("suite", "tests")],
        product("suite", "tests")
    );
    assert!(p.ready(4).unwrap().is_empty());
}

#[test]
fn partial_hits_do_not_fetch_their_own_children_but_direct_transitive_edges_count() {
    let mut p = plan();
    p.observe("suite", None).unwrap();
    assert_eq!(p.ready(2).unwrap().len(), 2);
    for id in ["common", "left", "right"] {
        p.observe(id, Some(hit(&p, id))).unwrap();
    }
    let wanted = p.downloads().unwrap();
    assert_eq!(wanted.len(), 3);
    assert!(wanted.contains_key(&Need::new("common", "lib")));
    assert!(!wanted.contains_key(&Need::new("common", "meta")));
    assert!(matches!(p.ready(1).unwrap().as_slice(), [Work::Build(id, _)] if id == "suite"));
}

#[test]
fn recipe_propagates_only_through_dependent_nodes() {
    let old = plan();
    let mut graph = diamond();
    graph.get_mut("left").unwrap().inputs = Blob::bytes(b"added sibling");
    let new = Plan::new(graph, vec![Need::new("suite", "tests")]).unwrap();
    for name in ["suite", "left"] {
        assert_ne!(old.recipe(name), new.recipe(name));
    }
    for name in ["right", "common"] {
        assert_eq!(old.recipe(name), new.recipe(name));
    }
}

#[test]
fn execution_includes_concrete_dependency_outputs() {
    let run = |payload: &[u8]| {
        let mut p = plan();
        p.observe("suite", None).unwrap();
        for id in ["common", "left", "right"] {
            let mut item = hit(&p, id);
            item.outputs.insert("lib".into(), Blob::bytes(payload));
            p.observe(id, Some(item)).unwrap();
        }
        p.ready(1).unwrap()
    };
    assert_ne!(run(b"A"), run(b"B"));
}

#[test]
fn rejects_cycles_wrong_recipe_and_absent_outputs() {
    let mut graph = diamond();
    graph
        .get_mut("common")
        .unwrap()
        .deps
        .push(Need::new("suite", "tests"));
    assert!(Plan::new(graph, vec![Need::new("suite", "tests")]).is_err());
    let mut p = plan();
    assert!(p.observe("suite", Some(hit(&p, "left"))).is_err());
    let mut bad = hit(&p, "suite");
    bad.outputs.remove("tests");
    assert!(p.observe("suite", Some(bad)).is_err());
    assert!(p.ready(0).is_err());
}

/// Remove the direct edge from the diamond. A shared ancestor is not a
/// download just because it contributed to the recipe of a cache hit.
#[test]
fn trace_a_pruned_diamond() -> anyhow::Result<()> {
    for left_hits in [true, false] {
        let mut graph = diamond();
        graph
            .get_mut("suite")
            .unwrap()
            .deps
            .retain(|d| d.action != "common");
        let mut p = Plan::new(graph, vec![Need::new("suite", "tests")])?;
        println!("suite misses; right hits; left hits = {left_hits}");
        let mut lookups = Vec::new();
        let mut builds = Vec::new();
        loop {
            let wave = p.ready(2)?;
            if wave.is_empty() {
                break;
            }
            for work in wave {
                match work {
                    Work::Lookup(name) => {
                        let cached = match name.as_str() {
                            "suite" => false,
                            "left" => left_hits,
                            _ => true,
                        };
                        println!("  lookup {name}: {}", if cached { "hit" } else { "miss" });
                        p.observe(&name, cached.then(|| hit(&p, &name)))?;
                        lookups.push(name);
                    }
                    Work::Build(name, execution) => {
                        println!("  build {name}");
                        let mut result = hit(&p, &name);
                        result.execution = execution;
                        p.observe(&name, Some(result))?;
                        builds.push(name);
                    }
                }
            }
        }
        let downloads: Vec<_> = p
            .downloads()?
            .into_keys()
            .map(|n| format!("{}/{}", n.action, n.output))
            .collect();
        println!("  cached inputs: {}", downloads.join(", "));
        if left_hits {
            assert_eq!(lookups, ["suite", "left", "right"]);
            assert_eq!(builds, ["suite"]);
            assert_eq!(downloads, ["left/lib", "right/lib"]);
        } else {
            assert_eq!(lookups, ["suite", "left", "right", "common"]);
            assert_eq!(builds, ["left", "suite"]);
            assert_eq!(downloads, ["common/meta", "right/lib"]);
        }
    }
    Ok(())
}
