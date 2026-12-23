//! Integer `arith` against the Lean model (`verify/Drsg/Sum.lean`): the same
//! operands, and the same result or `Null`.

use super::*;
use dr_strange_lean::{Rng, agree, cases};

/// An `i64`, mostly at or near either end, zero or one.
pub(crate) fn int(rng: &mut Rng) -> i64 {
    let edge = [
        i64::MIN,
        i64::MIN + 1,
        -1,
        0,
        1,
        i64::MAX - 1,
        i64::MAX,
        1 << 32,
        -(1 << 31),
    ];
    match rng.below(4) {
        0 => edge[rng.below(edge.len() as u64) as usize],
        1 => rng.bits() as i64,
        2 => (rng.bits() as i64) >> 32,
        _ => rng.below(7) as i64 - 3,
    }
}

#[test]
fn integer_arithmetic_agrees_with_the_lean_model() {
    let mut rng = Rng::seeded(0x5_0a7);
    let ops = [
        (ArithOp::Add, "+"),
        (ArithOp::Sub, "-"),
        (ArithOp::Mul, "*"),
        (ArithOp::Div, "/"),
    ];
    let mut requests = Vec::new();
    let mut rust = Vec::new();
    for _ in 0..cases(20_000) {
        let (op, name) = ops[rng.below(4) as usize];
        let (x, y) = (int(&mut rng), int(&mut rng));
        requests.push(format!("arith {name} {x} {y}"));
        rust.push(match arith(op, &PropValue::Int(x), &PropValue::Int(y)) {
            PropValue::Int(z) => z.to_string(),
            PropValue::Null => "null".into(),
            other => format!("{other:?}"),
        });
    }
    agree(&requests, &rust);
}
