//! `toposort` and `cycles` against the Lean model (`verify/Drsg/Cycles.lean`),
//! over small graphs whose nodes scan in any order and whose edges may be said
//! twice, close on themselves, or leave the scanned nodes.

use std::sync::Arc;

use super::*;
use crate::types::{EdgeRecord, Neighbor, NodeRecord, PlaneId};
use dr_strange_lean::{Rng, agree, cases};

/// A graph as an algorithm reads it: each node with the targets of its edges.
struct Small(Vec<(u64, Vec<u64>)>);

impl GraphReader for Small {
    fn plane(&self) -> PlaneId {
        PlaneId(0)
    }
    fn node(&self, _: NodeId) -> Result<Option<Arc<NodeRecord>>> {
        unreachable!("an order reads no record")
    }
    fn edge(&self, _: EdgeId) -> Result<Option<Arc<EdgeRecord>>> {
        unreachable!("an order reads no record")
    }
    fn neighbors(&self, id: NodeId, dir: Dir, _: Option<&str>) -> Result<Arc<[Neighbor]>> {
        assert_eq!(dir, Dir::Out);
        let of = self.0.iter().find(|(v, _)| *v == id.0).unwrap();
        Ok(of
            .1
            .iter()
            .map(|&u| Neighbor {
                node: NodeId(u),
                edge: EdgeId(0),
            })
            .collect())
    }
    fn scan_all(&self) -> Result<Vec<NodeId>> {
        Ok(self.0.iter().map(|(v, _)| NodeId(*v)).collect())
    }
    fn scan_label(&self, _: &str) -> Result<Vec<NodeId>> {
        unreachable!("the whole graph is scanned")
    }
    fn node_id_by_key(&self, _: &str) -> Result<Option<NodeId>> {
        unreachable!("no key is asked for")
    }
    fn keyword_search(&self, _: &str, _: &str, _: &str, _: usize) -> Result<Vec<(NodeId, f32)>> {
        unreachable!("nothing is searched")
    }
}

impl Small {
    /// Up to nine nodes, sparse enough that about half have no cycle.
    fn random(rng: &mut Rng) -> Self {
        let n = rng.below(10);
        // An odd multiplier permutes the low bits, so ids differ and come in no order.
        let (by, from) = (rng.bits() | 1, rng.bits());
        let id = |i: u64| i.wrapping_mul(by).wrapping_add(from) % 64;
        let mut graph = Self((0..n).map(|i| (id(i), Vec::new())).collect());
        let forward = rng.below(3) == 0;
        for _ in 0..if n == 0 { 0 } else { rng.below(2 * n + 1) } {
            // One past the nodes is a target outside them.
            let (a, b) = (rng.below(n), rng.below(n + 1));
            let (a, b) = if forward && b < a { (b, a) } else { (a, b) };
            if !forward || a != b {
                graph.0[a as usize].1.push(id(b));
            }
        }
        graph
    }

    /// The same edges, each the other way round.
    fn reversed(&self) -> Self {
        let from = |u: u64| {
            let into = self.0.iter();
            into.flat_map(|(v, to)| to.iter().filter(move |&&t| t == u).map(move |_| *v))
                .collect()
        };
        Self(self.0.iter().map(|&(u, _)| (u, from(u))).collect())
    }

    /// The graph as the oracle reads it.
    fn words(&self) -> String {
        self.0
            .iter()
            .map(|(v, to)| {
                let to: Vec<String> = to.iter().map(u64::to_string).collect();
                let to = if to.is_empty() {
                    "-".into()
                } else {
                    to.join(",")
                };
                format!(" {v}:{to}")
            })
            .collect()
    }
}

#[test]
fn an_order_agrees_with_the_lean_model() {
    let mut rng = Rng::seeded(0x70B0);
    let (mut requests, mut rust) = (Vec::new(), Vec::new());
    for case in 0..cases(20_000) {
        let graph = Small::random(&mut rng);
        let (dir, asked) = match case % 2 {
            0 => (Dir::Out, graph.words()),
            _ => (Dir::In, graph.reversed().words()),
        };
        requests.push(format!("order{asked}"));
        let edge_type = None;
        rust.push(
            match toposort(&graph, None, &TopoSortOptions { dir, edge_type }).unwrap() {
                TopoOrder::Sorted(order) => order
                    .iter()
                    .map(|t| format!(",{}:{}", t.node.0, t.generation))
                    .fold("sorted".into(), |all: String, t| all + &t),
                TopoOrder::Cyclic(v) => format!("cyclic {}", v.0),
            },
        );
    }
    agree(&requests, &rust);
}

#[test]
fn the_cycles_found_agree_with_the_lean_model() {
    let mut rng = Rng::seeded(0xC1C1);
    let (mut requests, mut rust) = (Vec::new(), Vec::new());
    for _ in 0..cases(20_000) {
        let graph = Small::random(&mut rng);
        let limit = [1, 2, 3, usize::MAX][rng.below(4) as usize];
        requests.push(format!("cycles {limit}{}", graph.words()));
        let edge_type = None;
        let found = cycles(&graph, None, &CyclesOptions { edge_type, limit }).unwrap();
        let cycle = |c: &Vec<NodeId>| {
            let ids: Vec<String> = c.iter().map(|v| v.0.to_string()).collect();
            ids.join(",")
        };
        rust.push(match found.is_empty() {
            true => "-".into(),
            false => found.iter().map(cycle).collect::<Vec<_>>().join(" "),
        });
    }
    agree(&requests, &rust);
}
