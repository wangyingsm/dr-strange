//! The `sum` accumulator against the Lean model (`verify/Drsg/Sum.lean`): the
//! same rows, and the same total, `Null`, or a float.

use super::*;
use crate::compute::expr::lean_tests::int;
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
