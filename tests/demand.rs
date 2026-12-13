use cargo_kiri::{Action, Blob, Graph, Manifest, Need, Plan, Work};
use std::collections::BTreeMap;

fn action(name: &str, deps: &[(&str, &str)]) -> Action {
    Action {
        inputs: Blob::bytes(name.as_bytes()),
        deps: deps.iter().map(|(node, path)| Need::new(node, path)).collect(),
    }
}

fn diamond() -> Graph {
    BTreeMap::from([
        ("common".into(), action("common", &[])),
        ("left".into(), action("left", &[("common", "meta")])),
        ("right".into(), action("right", &[("common", "meta")])),
        ("suite".into(), action("suite", &[("left", "lib"), ("right", "lib"), ("common", "lib")])),
    ])
}

fn hit(plan: &Plan, name: &str) -> Manifest {
    Manifest {
        recipe: plan.recipe(name).clone(),
        execution: Blob::bytes(b"exec"),
        outputs: ["lib", "meta", "tests"].into_iter().map(|p| (p.to_string(), Blob::bytes(p.as_bytes()))).collect(),
    }
}

fn plan() -> Plan {
    Plan::new(diamond(), vec![Need::new("suite", "tests")]).unwrap()
}

#[test]
fn a_final_hit_only_reads_its_requested_output() {
    let mut p = plan();
    assert_eq!(p.ready(4).unwrap(), [Work::Lookup("suite".into())]);
    p.observe("suite", Some(hit(&p, "suite"))).unwrap();
    let requested = p.downloads().unwrap();
    assert_eq!(requested.len(), 1);
    assert_eq!(requested[&Need::new("suite", "tests")], Blob::bytes(b"tests"));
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
    for name in ["suite", "left"] { assert_ne!(old.recipe(name), new.recipe(name)); }
    for name in ["right", "common"] { assert_eq!(old.recipe(name), new.recipe(name)); }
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
    graph.get_mut("common").unwrap().deps.push(Need::new("suite", "tests"));
    assert!(Plan::new(graph, vec![Need::new("suite", "tests")]).is_err());
    let mut p = plan();
    assert!(p.observe("suite", Some(hit(&p, "left"))).is_err());
    let mut bad = hit(&p, "suite");
    bad.outputs.remove("tests");
    assert!(p.observe("suite", Some(bad)).is_err());
    assert!(p.ready(0).is_err());
}
