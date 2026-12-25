//! The nearest `k` against the Lean model (`verify/Drsg/Nearest.lean`): what
//! `top_k` keeps of any items, and what `ranked_live` answers of a ranking some
//! of whose hits are dropped. Beside them, that an index and a scan, both ending
//! in `top_k`, answer alike.

use super::*;
use crate::storage::hnsw::HnswIndex;
use crate::storage::vector::{BruteForceIndex, VectorIndex};
use dr_strange_lean::{Rng, agree, cases};

/// Ids as the oracle writes them.
fn list(ids: impl IntoIterator<Item = u64>) -> String {
    let words: Vec<String> = ids.into_iter().map(|id| id.to_string()).collect();
    if words.is_empty() {
        return "-".into();
    }
    words.join(" ")
}

/// A distance, often one another item has too. No metric answers a NaN.
fn distance(rng: &mut Rng) -> f32 {
    match rng.below(10) {
        0 => 0.0,
        1 => -0.0,
        2 => f32::INFINITY,
        3 => f32::from_bits(1),
        4 => -f32::MAX,
        5 => 1.0 + f32::EPSILON * rng.below(3) as f32,
        6 => match f32::from_bits(rng.bits() as u32) {
            d if d.is_nan() => 1.0,
            d => d,
        },
        _ => rng.below(4) as f32 - 1.0,
    }
}

/// How many are asked for: around how many there are, or past any memory.
fn wanted(rng: &mut Rng, n: u64) -> usize {
    match rng.below(12) {
        0 => usize::MAX,
        1 => 1 << 40,
        _ => rng.below(n + 3) as usize,
    }
}

#[test]
fn the_nearest_k_agree_with_the_lean_model() {
    let mut rng = Rng::seeded(0x4EA8);
    let (mut requests, mut rust) = (Vec::new(), Vec::new());
    for _ in 0..cases(20_000) {
        let n = rng.below(14);
        // An odd multiplier permutes the low bits, so ids differ and come in no order.
        let (by, from) = (rng.bits() | 1, rng.bits());
        let items: Vec<(u64, f32)> = (0..n)
            .map(|i| {
                let id = i.wrapping_mul(by).wrapping_add(from) % 1024;
                (id, distance(&mut rng))
            })
            .collect();
        let k = wanted(&mut rng, n);
        let words: String = items
            .iter()
            .map(|(id, d)| format!(" {id}:{}", f64::from(*d).to_bits()))
            .collect();
        requests.push(format!("topk {k}{words}"));
        rust.push(list(top_k(items.into_iter(), k).iter().map(|h| h.id)));
    }
    agree(&requests, &rust);
}

#[test]
fn what_a_filter_leaves_agrees_with_the_lean_model() {
    let mut rng = Rng::seeded(0x11FE);
    let (mut requests, mut rust) = (Vec::new(), Vec::new());
    for _ in 0..cases(20_000) {
        let n = rng.below(40);
        let kept = rng.below(5);
        let ranked: Vec<(u64, bool)> = (0..n).map(|i| (i, rng.below(5) < kept)).collect();
        let about = [5, n][rng.below(2) as usize];
        let k = wanted(&mut rng, about);
        let more = rng.below(4) != 0;
        let words: String = ranked
            .iter()
            .map(|(id, keep)| format!(" {}{id}", if *keep { '+' } else { '-' }))
            .collect();
        requests.push(format!("live {k} {}{words}", if more { 't' } else { 'f' }));
        let hits = ranked_live(
            k,
            more,
            |want| Ok(ranked.iter().copied().take(want).collect()),
            |hits| Ok(hits.into_iter().filter(|h| h.1).collect()),
        );
        rust.push(list(hits.unwrap().into_iter().map(|h| h.0)));
    }
    agree(&requests, &rust);
}

/// A vector whose norm is whole, so that the index's cached norms and the
/// scan's differences give one distance, or one no metric can score.
fn vector(rng: &mut Rng) -> Vec<f32> {
    let sign = [1.0, -1.0][rng.below(2) as usize];
    match rng.below(16) {
        0 => vec![f32::NAN, sign],
        1 => vec![sign, f32::INFINITY],
        2 | 3 => vec![3e38, sign * 3e38],
        4 => vec![0.0, sign, 0.0],
        5 | 6 => vec![0.0, 0.0],
        7..=9 => vec![sign, 0.0],
        10..=12 => vec![0.0, sign],
        13 => vec![3.0 * sign, 4.0],
        14 => vec![4.0, 3.0 * sign],
        _ => vec![-5.0, 0.0],
    }
}

#[test]
fn an_index_and_a_scan_answer_alike() {
    let mut rng = Rng::seeded(0x5CA9);
    for case in 0..cases(4_000).min(40_000) {
        let metric = [Metric::Cosine, Metric::Dot, Metric::L2][case % 3];
        let (mut index, mut scan) = (HnswIndex::new(metric), BruteForceIndex::new(metric));
        // Few enough that the graph links and the beam holds them all.
        for id in 0..rng.below(16) {
            let v = vector(&mut rng);
            index.insert(id ^ 5, &v).unwrap();
            scan.insert(id ^ 5, &v).unwrap();
        }
        let query = vector(&mut rng);
        let k = wanted(&mut rng, 16);
        let (a, b) = (
            index.search(&query, k, None).unwrap(),
            scan.search(&query, k, None).unwrap(),
        );
        assert!(b.iter().all(|h| !h.distance.is_nan()), "{b:?}");
        assert_eq!(a, b, "{metric:?} of {query:?}, k = {k}, over {scan:?}");
    }
}
