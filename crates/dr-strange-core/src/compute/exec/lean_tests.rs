//! The `sum` accumulator and the projection tail against the Lean models
//! (`verify/Drsg/Sum.lean` and `Tail.lean`): the same rows, and the same total,
//! `Null` or float, and the same table.

use super::*;
use crate::cache::UncachedReader;
use crate::compute::expr::lean_tests::{answered, int, sent, value};
use crate::compute::plan::{AggFunc, TupleSortKey};
use crate::storage::engine::{StorageEngine, WriteTransaction};
use crate::storage::graph;
use crate::storage::memory::MemoryEngine;
use crate::types::{PlaneId, PropDesc, Properties};
use dr_strange_lean::{Rng, agree, cases};

#[test]
fn a_sum_agrees_with_the_lean_model() {
    let mut rng = Rng::seeded(0x5_0a8);
    let mut requests = Vec::new();
    let mut rust = Vec::new();
    for _ in 0..cases(10_000) {
        let mut acc = Acc::Sum {
            ints: 0,
            floats: 0.0,
            floated: false,
        };
        let mut words = vec!["sum".to_string()];
        for _ in 0..rng.below(9) {
            let (value, word) = match rng.below(12) {
                0 => (PropValue::Null, "n".into()),
                1 => (PropValue::Str("x".into()), "s".into()),
                2 if rng.below(4) == 0 => (PropValue::Float(0.5), "f".into()),
                _ => {
                    let i = int(&mut rng);
                    (PropValue::Int(i), i.to_string())
                }
            };
            acc.take(Some(&value));
            words.push(word);
        }
        requests.push(words.join(" "));
        rust.push(match acc.finish() {
            PropValue::Int(z) => z.to_string(),
            PropValue::Null => "null".into(),
            PropValue::Float(_) => "float".into(),
            other => format!("{other:?}"),
        });
    }
    agree(&requests, &rust);
}

/// A returned column over property `c<i>`, and the oracle's word for it.
fn item(rng: &mut Rng, i: usize, grouped: bool) -> (ProjItem, String) {
    let column = Expr::Property(format!("c{i}"));
    if !grouped || rng.below(2) == 0 {
        return (ProjItem::value(format!("c{i}"), column), "k".into());
    }
    let (func, letter) = [
        (AggFunc::Count, "c"),
        (AggFunc::Min, "i"),
        (AggFunc::Max, "a"),
        (AggFunc::Collect, "l"),
    ][rng.below(4) as usize];
    let star = rng.below(5) == 0;
    let agg = Agg {
        func,
        arg: (!star).then_some(column),
        distinct: rng.below(2) == 0,
    };
    let word = format!(
        "{letter}{}{}",
        if agg.distinct { "d" } else { "" },
        if star { "*" } else { "" }
    );
    (ProjItem::agg(format!("c{i}"), agg), word)
}

#[test]
fn a_projection_tail_agrees_with_the_lean_model() {
    let mut rng = Rng::seeded(0x7a_11ed);
    let mut requests = Vec::new();
    let mut rust = Vec::new();
    for _ in 0..cases(5_000) {
        let width = 1 + rng.below(3) as usize;
        let grouped = rng.below(2) == 0;
        let (items, words): (Vec<_>, Vec<_>) =
            (0..width).map(|i| item(&mut rng, i, grouped)).unzip();
        // Few values to a case, so rows share keys and sort keys tie.
        let pool: Vec<PropValue> = (0..1 + rng.below(4)).map(|_| value(&mut rng, 1)).collect();
        // An unstable sort of 20 rows or fewer happens to be stable.
        let most = if rng.below(8) == 0 { 40 } else { 9 };
        let rows: Vec<Vec<PropValue>> = (0..rng.below(most))
            .map(|_| {
                (0..width)
                    .map(|_| pool[rng.below(pool.len() as u64) as usize].clone())
                    .collect()
            })
            .collect();
        let order_by: Vec<TupleSortKey> = (0..rng.below(3))
            .map(|_| TupleSortKey {
                column: rng.below(width as u64 + 1) as usize,
                descending: rng.below(2) == 0,
            })
            .collect();
        let distinct = rng.below(2) == 0;
        let skip = (rng.below(2) == 0).then(|| rng.below(4));
        let limit = (rng.below(2) == 0).then(|| rng.below(5));

        let keys: Vec<String> = order_by
            .iter()
            .map(|k| format!("{}{}", if k.descending { "-" } else { "+" }, k.column))
            .collect();
        let mut request = vec![
            "tail".to_string(),
            words.join(","),
            if distinct { "d" } else { "a" }.into(),
            if keys.is_empty() {
                "-".into()
            } else {
                keys.join(",")
            },
            skip.unwrap_or(0).to_string(),
            limit.map_or("-".into(), |n| n.to_string()),
        ];
        request.extend(rows.iter().flatten().map(sent));
        requests.push(request.join(" "));

        let engine = MemoryEngine::new();
        let mut txn = engine.begin_write().unwrap();
        graph::init(&mut txn).unwrap();
        for row in &rows {
            let props: Properties = row
                .iter()
                .enumerate()
                .map(|(i, v)| (format!("c{i}"), PropDesc::new(v.clone())))
                .collect();
            graph::create_node(&mut txn, PlaneId::STARTUP, &["R"], &props).unwrap();
        }
        txn.commit().unwrap();
        let mut plan = LogicalPlan::new(Source::ScanLabel("R".into()));
        plan.project = Some(Projection {
            items,
            distinct,
            order_by,
            skip,
            limit,
        });
        let txn = engine.begin_read().unwrap();
        let reader = UncachedReader::new(&txn, PlaneId::STARTUP);
        let table = execute_table(&plan, &reader, None).unwrap();
        let lines: Vec<String> = table
            .rows
            .iter()
            .map(|r| r.iter().map(answered).collect::<Vec<_>>().join(" "))
            .collect();
        rust.push(if lines.is_empty() {
            "-".into()
        } else {
            lines.join("/")
        });
    }
    agree(&requests, &rust);
}
