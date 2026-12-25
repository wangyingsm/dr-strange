//! A plane's summary counters against the Lean model
//! (`verify/Drsg/Counters.lean`): the same mutations, and the same stored row
//! after each transaction, which a scan of the plane must also write.

use super::*;
use dr_strange_lean::{Rng, agree, cases};

const LABELS: [&str; 5] = ["0", "1", "2", "3", "4"];
const TYPES: [&str; 3] = ["0", "1", "2"];

/// Up to four labels, often one of them twice.
fn labels(rng: &mut Rng) -> Vec<&'static str> {
    (0..rng.below(5))
        .map(|_| LABELS[rng.below(5) as usize])
        .collect()
}

/// A label list as a request writes it.
fn list(labels: &[&str]) -> String {
    if labels.is_empty() {
        return "-".into();
    }
    labels.join(",")
}

/// A counter map as the oracle writes it.
fn counts(map: &BTreeMap<String, u64>) -> String {
    if map.is_empty() {
        return "-".into();
    }
    let words: Vec<String> = map.iter().map(|(k, v)| format!("{k}={v}")).collect();
    words.join(",")
}

/// The ids a history has allotted: the model names a node or an edge by its
/// position here.
#[derive(Clone, Default)]
struct Named {
    nodes: Vec<NodeId>,
    edges: Vec<EdgeId>,
}

impl Named {
    /// A node of the history, deleted ones included.
    fn node(&self, rng: &mut Rng) -> Option<(usize, NodeId)> {
        let i = rng.below(self.nodes.len().max(1) as u64) as usize;
        self.nodes.get(i).map(|id| (i, *id))
    }

    /// An edge of the history, deleted ones included.
    fn edge(&self, rng: &mut Rng) -> Option<(usize, EdgeId)> {
        let i = rng.below(self.edges.len().max(1) as u64) as usize;
        self.edges.get(i).map(|id| (i, *id))
    }
}

/// The external key of the node at a position.
fn key(i: usize) -> String {
    format!("k{i}")
}

/// A bulk load of new nodes and at most one live one, whose labels it replaces.
fn bulk(w: &mut WriteTxn<'_>, rng: &mut Rng, named: &mut Named, words: &mut Vec<String>) {
    let mut batch: Vec<(usize, Vec<&str>)> = Vec::new();
    if let Some((i, id)) = named.node(rng) {
        let plane = w.plane;
        if graph::get_node(w.txn(), plane, id).unwrap().is_some() {
            batch.push((i, labels(rng)));
        }
    }
    let first = named.nodes.len();
    for i in 0..1 + rng.below(3) as usize {
        batch.push((first + i, labels(rng)));
    }
    for (i, ls) in &batch {
        if *i >= first {
            words.push(format!("n:{}", list(ls)));
        } else if !ls.is_empty() {
            words.push(format!("l:{i}:{}", list(ls)));
        }
    }
    let keys: Vec<String> = batch.iter().map(|(i, _)| key(*i)).collect();
    let nodes = batch
        .iter()
        .zip(&keys)
        .map(|((_, ls), k)| BulkNode {
            external_key: Some(k),
            labels: ls,
            props: Properties::new(),
        })
        .collect();
    let stats = w.bulk_upsert(nodes, vec![], OnConflict::Update).unwrap();
    for ((i, _), id) in batch.iter().zip(&stats.node_ids) {
        if *i >= first {
            named.nodes.push(*id);
        }
    }
}

/// One random mutation, run on `w` and written to `words`.
fn mutate(w: &mut WriteTxn<'_>, rng: &mut Rng, named: &mut Named, words: &mut Vec<String>) {
    let ty = TYPES[rng.below(3) as usize];
    match rng.below(12) {
        0..3 => {
            let ls = labels(rng);
            let k = key(named.nodes.len());
            let id = w.create_node_with_key(&k, &ls, Properties::new()).unwrap();
            named.nodes.push(id);
            words.push(format!("n:{}", list(&ls)));
        }
        3..7 => {
            let (Some((i, a)), Some((j, b))) = (named.node(rng), named.node(rng)) else {
                return;
            };
            if let Ok(id) = w.create_edge(a, b, ty, Properties::new()) {
                named.edges.push(id);
            }
            words.push(format!("e:{i}:{j}:{ty}"));
        }
        7 => bulk(w, rng, named, words),
        8 => {
            if let Some((i, id)) = named.node(rng) {
                let ls = labels(rng);
                let _absent = w.set_labels(id, &ls);
                words.push(format!("l:{i}:{}", list(&ls)));
            }
        }
        9 => {
            if let Some((i, id)) = named.edge(rng) {
                let _absent = w.set_edge_type(id, ty);
                words.push(format!("t:{i}:{ty}"));
            }
        }
        10 => {
            if let Some((i, id)) = named.node(rng) {
                w.delete_node(id).unwrap();
                words.push(format!("d:{i}"));
            }
        }
        _ => {
            if let Some((i, id)) = named.edge(rng) {
                w.delete_edge(id).unwrap();
                words.push(format!("x:{i}"));
            }
        }
    }
}

#[test]
fn a_planes_counters_agree_with_the_lean_model() {
    let mut rng = Rng::seeded(0xc0_0c7);
    let mut requests = Vec::new();
    let mut rust = Vec::new();
    for _ in 0..cases(1_000) {
        let db = Database::in_memory().unwrap();
        let plane = db.plane("startup").unwrap();
        let mut named = Named::default();
        let mut words = vec!["history".to_string()];
        let mut rows = Vec::new();
        for _ in 0..1 + rng.below(6) {
            let before = named.clone();
            let mut w = plane.write().unwrap();
            for _ in 0..rng.below(10) {
                mutate(&mut w, &mut rng, &mut named, &mut words);
            }
            if rng.below(5) == 0 {
                drop(w);
                named = before;
                words.push("r".into());
            } else {
                w.commit().unwrap();
                words.push("c".into());
            }
            let row = plane.counters().unwrap();
            let scan = plane
                .with_read(|txn| catalog::count(txn, plane.id))
                .unwrap();
            assert_eq!(
                row,
                scan,
                "the row is not a scan after `{}`",
                words.join(" ")
            );
            rows.push(format!(
                "{}/{}/{}/{}",
                row.nodes,
                row.edges,
                counts(&row.labels),
                counts(&row.edge_types)
            ));
        }
        requests.push(words.join(" "));
        rust.push(rows.join(" "));
    }
    agree(&requests, &rust);
}
