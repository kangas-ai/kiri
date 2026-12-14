use cargo_kiri::{Action, Blob, Graph, Need};

// Four vertices in dependency-first (not lexical) order: six possible edges.
// Enumerating their subsets includes disconnected graphs, chains and joins.
pub const NODES: [&str; 4] = ["base", "right", "left", "app"];
pub const SHAPES: std::ops::Range<u8> = 0..64;
pub const MASKS: std::ops::Range<u8> = 0..16;

pub fn bit(name: &str) -> u8 {
    1 << NODES.iter().position(|&n| n == name).unwrap()
}

pub fn graph(mut edges: u8) -> Graph {
    let mut graph = Graph::new();
    for (i, name) in NODES.into_iter().enumerate() {
        let mut deps = Vec::new();
        for dep in &NODES[..i] {
            if edges & 1 != 0 {
                deps.push(Need::new(dep, if name == "app" { "lib" } else { "meta" }));
            }
            edges >>= 1;
        }
        graph.insert(
            name.into(),
            Action {
                inputs: Blob::bytes(name.as_bytes()),
                deps,
            },
        );
    }
    graph
}

// List *all* paths before considering a single cache reply or input edit.
// Each ends at a named output and carries the bits of its strict ancestors
// along this path (consumers, not dependencies). The root path is empty.
pub fn paths(graph: &Graph, root: &Need) -> Vec<(u8, Need)> {
    let mut out = vec![(0, root.clone())];
    for dep in &graph[&root.action].deps {
        for (prefix, end) in paths(graph, dep) {
            out.push((bit(&root.action) | prefix, end));
        }
    }
    out
}
