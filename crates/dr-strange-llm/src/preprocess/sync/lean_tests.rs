//! `diff_edges` against the Lean model of the edge plan
//! (`verify/Drsg/Sync.lean`): the same facts, standing edges and deleted or
//! re-created nodes, and the same edges to create and keys to delete, in order.

use super::*;
use dr_strange_lean::{Rng, agree, cases};

/// An edge's content, with a pipeline extra that is not part of it.
fn props(rng: &mut Rng, c: u64) -> Properties {
    let mut p = Properties::new();
    p.insert("c".into(), PropDesc::new(PropValue::Int(c as i64)));
    if rng.below(2) == 0 {
        let run = PropValue::Int(rng.below(9) as i64);
        p.insert("_run".into(), PropDesc::new(run));
    }
    p
}

/// A random edge key over four nodes and two types.
fn key(rng: &mut Rng) -> (String, String, String) {
    let n = |rng: &mut Rng| rng.below(4).to_string();
    (n(rng), rng.below(2).to_string(), n(rng))
}

/// The content an edge's properties hold.
fn content(p: &Properties) -> String {
    match p["c"].value {
        PropValue::Int(c) => c.to_string(),
        _ => unreachable!(),
    }
}

/// A list as the oracle reads it: comma-separated, `-` for none.
fn list(items: Vec<String>) -> String {
    if items.is_empty() {
        "-".into()
    } else {
        items.join(",")
    }
}

/// One random fold, as a `sync` request and `diff_edges`'s answer.
fn case(rng: &mut Rng) -> (String, String) {
    let mut standing = BTreeMap::new();
    for i in 0..rng.below(6) {
        let c = rng.below(3);
        standing.insert(key(rng), (EdgeId(i), props(rng, c)));
    }
    let facts: Vec<crate::digest::DigestEdge> = (0..rng.below(6))
        .map(|_| {
            let (src, ty, dst) = key(rng);
            let c = rng.below(3);
            crate::digest::DigestEdge {
                src,
                dst,
                ty,
                props: props(rng, c),
            }
        })
        .collect();
    let nodes = ["0", "1", "2", "3"];
    let (mut deleted, mut replaced) = (BTreeSet::new(), BTreeSet::new());
    for n in nodes {
        match rng.below(5) {
            0 => {
                deleted.insert(n);
            }
            1 => {
                replaced.insert(n);
            }
            _ => {}
        }
    }

    let x = list(
        deleted
            .iter()
            .chain(&replaced)
            .map(|n| n.to_string())
            .collect(),
    );
    let fs = list(
        facts
            .iter()
            .map(|e| format!("{}:{}:{}:{}", e.src, e.ty, e.dst, content(&e.props)))
            .collect(),
    );
    let st = list(
        standing
            .iter()
            .map(|((s, t, d), (_, p))| format!("{s}:{t}:{d}:{}", content(p)))
            .collect(),
    );
    let ids: BTreeMap<EdgeId, String> = standing
        .iter()
        .map(|((s, t, d), (id, _))| (*id, format!("{s}:{t}:{d}")))
        .collect();

    let (creates, deletes) = diff_edges(
        &facts,
        &mut standing,
        &deleted,
        &replaced,
        &mut SyncStats::default(),
    );
    let creates = creates
        .iter()
        .map(|e| format!("{}:{}:{}:{}", e.src, e.ty, e.dst, content(&e.props)))
        .collect();
    let deletes = deletes.iter().map(|id| ids[id].clone()).collect();
    (
        format!("sync {x} {fs} {st}"),
        format!("{} {}", list(creates), list(deletes)),
    )
}

#[test]
fn the_edge_plan_agrees_with_the_lean_model() {
    let mut rng = Rng::seeded(0x0B13);
    let (requests, rust): (Vec<_>, Vec<_>) = (0..cases(20_000)).map(|_| case(&mut rng)).unzip();
    agree(&requests, &rust);
}
