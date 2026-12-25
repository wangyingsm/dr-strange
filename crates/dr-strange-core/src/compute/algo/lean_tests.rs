//! `toposort` and `cycles` against the Lean model (`verify/Drsg/Cycles.lean`),
//! `shortest_path` against its own (`verify/Drsg/Shortest.lean`) and
//! `connected_components` against its own (`verify/Drsg/Components.lean`), over
//! small graphs whose nodes scan in any order and whose edges may be said twice,
//! close on themselves, or leave the scanned nodes.

use std::sync::Arc;

use super::*;
use crate::types::{EdgeRecord, Neighbor, NodeRecord, PlaneId, PropDesc, Properties};
use dr_strange_lean::{Rng, agree, cases};

/// A graph as an algorithm reads it: each node with the targets of its edges.
/// An edge's id is its node's place times [`FAN`], and its place among the
/// node's edges.
struct Small(Vec<(u64, Vec<u64>)>);

/// More edges than a node of a [`Small`] graph has.
const FAN: u64 = 32;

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
        let i = self.0.iter().position(|(v, _)| *v == id.0).unwrap();
        let edges = self.0[i].1.iter().zip(i as u64 * FAN..);
        Ok(edges
            .map(|(&u, e)| Neighbor {
                node: NodeId(u),
                edge: EdgeId(e),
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

#[test]
fn the_components_agree_with_the_lean_model() {
    let mut rng = Rng::seeded(0xC0B0);
    let (mut requests, mut rust) = (Vec::new(), Vec::new());
    for _ in 0..cases(20_000) {
        let mut graph = Small::random(&mut rng);
        // Few enough edges that a graph often falls apart.
        for (_, to) in &mut graph.0 {
            to.truncate(rng.below(3) as usize);
        }
        requests.push(format!("components{}", graph.words()));
        let (rows, count) = connected_components(&graph, None).unwrap();
        let row = |(v, c): &(NodeId, NodeId)| format!(" {}:{}", v.0, c.0);
        rust.push(count.to_string() + &rows.iter().map(row).collect::<String>());
    }
    agree(&requests, &rust);
}

/// A graph whose edges have weights, by edge id: each what the property holds,
/// if there is one, or an edge that is gone.
struct Weighted(Small, AHashMap<u64, Option<Properties>>);

impl GraphReader for Weighted {
    fn plane(&self) -> PlaneId {
        self.0.plane()
    }
    fn node(&self, id: NodeId) -> Result<Option<Arc<NodeRecord>>> {
        self.0.node(id)
    }
    fn edge(&self, id: EdgeId) -> Result<Option<Arc<EdgeRecord>>> {
        Ok(self.1[&id.0].clone().map(|properties| {
            Arc::new(EdgeRecord {
                id,
                plane: self.plane(),
                src: NodeId(0),
                dst: NodeId(0),
                ty: "E".into(),
                properties,
            })
        }))
    }
    fn neighbors(&self, id: NodeId, dir: Dir, ty: Option<&str>) -> Result<Arc<[Neighbor]>> {
        self.0.neighbors(id, dir, ty)
    }
    fn scan_all(&self) -> Result<Vec<NodeId>> {
        self.0.scan_all()
    }
    fn scan_label(&self, label: &str) -> Result<Vec<NodeId>> {
        self.0.scan_label(label)
    }
    fn node_id_by_key(&self, key: &str) -> Result<Option<NodeId>> {
        self.0.node_id_by_key(key)
    }
    fn keyword_search(&self, l: &str, p: &str, q: &str, k: usize) -> Result<Vec<(NodeId, f32)>> {
        self.0.keyword_search(l, p, q, k)
    }
}

/// A weight as an edge holds it, and as the oracle reads it: whole, so that its
/// sums are exact in both, and often one another way costs too.
fn weight(rng: &mut Rng) -> (Option<Properties>, String) {
    let whole = rng.below(6);
    let (value, word) = match rng.below(16) {
        0 => return (None, "gone".into()),
        1 => return (Some(Properties::new()), "missing".into()),
        2 => (PropValue::Str("3".into()), "text".into()),
        3 => (PropValue::Int(-3), "negative".into()),
        4 => (PropValue::Float(-0.5), "negative".into()),
        5 => (PropValue::Float(f64::NAN), "nan".into()),
        6 => (PropValue::Float(f64::NEG_INFINITY), "negative".into()),
        7 | 8 => (PropValue::Float(f64::INFINITY), "inf".into()),
        9 => (PropValue::Float(-0.0), "0".into()),
        10 | 11 => (PropValue::Float(whole as f64), whole.to_string()),
        _ => (PropValue::Int(whole as i64), whole.to_string()),
    };
    let held = [("w".to_string(), PropDesc::new(value))];
    (Some(held.into_iter().collect()), word)
}

#[test]
fn a_shortest_path_agrees_with_the_lean_model() {
    let mut rng = Rng::seeded(0xD1CE);
    let (mut requests, mut rust) = (Vec::new(), Vec::new());
    for case in 0..cases(20_000) {
        let graph = Small::random(&mut rng);
        let weighed = rng.below(4) != 0;
        // The search runs on places in the scan, and settles ties by them.
        let place = |v: u64| graph.0.iter().position(|(u, _)| *u == v).unwrap_or(64);
        // Each edge as `(from, to, id, weight)`, in the order they are read.
        let mut edges = Vec::new();
        let mut held = AHashMap::new();
        for ((_, to), i) in graph.0.iter().zip(0..) {
            for (&u, e) in to.iter().zip(i * FAN..) {
                let (properties, word) = weight(&mut rng);
                held.insert(e, properties);
                edges.push((
                    i as usize,
                    place(u),
                    e,
                    if weighed { word } else { "1".into() },
                ));
            }
        }
        let dir = [Dir::Out, Dir::In, Dir::Both][case % 3];
        let mut asked = String::new();
        for v in 0..graph.0.len() {
            let out = edges.iter().filter(|e| e.0 == v && dir != Dir::In);
            let into = edges.iter().filter(|e| e.1 == v && dir != Dir::Out);
            let arcs: Vec<String> = out
                .map(|(_, u, e, w)| format!("{u}/{e}/{w}"))
                .chain(into.map(|(u, _, e, w)| format!("{u}/{e}/{w}")))
                .collect();
            let arcs = if arcs.is_empty() {
                "-".into()
            } else {
                arcs.join(",")
            };
            asked += &format!(" {v}:{arcs}");
        }
        // Now and then an end no node has.
        let end = |rng: &mut Rng| match graph.0.len() as u64 {
            n if n > 0 && rng.below(16) != 0 => graph.0[rng.below(n) as usize].0,
            _ => 64,
        };
        let (s, t) = (end(&mut rng), end(&mut rng));
        requests.push(format!("path {} {}{asked}", place(s), place(t)));
        let opts = ShortestPathOptions {
            dir,
            weight: weighed.then(|| "w".into()),
        };
        let read = Weighted(Small(graph.0.clone()), held);
        let path = shortest_path(&read, None, NodeId(s), NodeId(t), &opts).unwrap();
        rust.push(path.map_or("none".into(), |p| {
            let list = |ids: Vec<String>| match ids.is_empty() {
                true => "-".into(),
                false => ids.join(","),
            };
            let nodes = list(p.nodes.iter().map(|v| place(v.0).to_string()).collect());
            let edges = list(p.edges.iter().map(|e| e.0.to_string()).collect());
            format!("{} {nodes} {edges}", p.cost)
        }));
    }
    agree(&requests, &rust);
}

/// Sums that round keep the laws the proof asks of costs.
#[test]
fn rounded_sums_keep_the_laws_of_costs() {
    let mut rng = Rng::seeded(0xF10A);
    let cost = |rng: &mut Rng| match rng.below(8) {
        0 => 0.0,
        1 => f64::INFINITY,
        2 => f64::MAX,
        3 => f64::from_bits(rng.below(4)),
        4 => 1.0 + f64::EPSILON * rng.below(4) as f64,
        5 => (1u64 << 53) as f64 + 2.0 * rng.below(3) as f64,
        _ => match f64::from_bits(rng.bits() >> 1) {
            c if c.is_nan() => 1.0,
            c => c,
        },
    };
    for _ in 0..cases(20_000) {
        let (a, b, w) = (cost(&mut rng), cost(&mut rng), cost(&mut rng));
        let (a, b) = if a <= b { (a, b) } else { (b, a) };
        assert!(a <= a + w, "{a} + {w}");
        assert!(a + w <= b + w, "{a} and {b}, + {w}");
    }
}
