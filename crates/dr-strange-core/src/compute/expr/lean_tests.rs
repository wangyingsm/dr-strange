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

/// An `f64`: near an integer by a few ulps, at an edge of `i64` or of exact
/// integers, a fraction, a zero, an infinity, a NaN of either sign, or any bits.
fn float(rng: &mut Rng, x: i64) -> f64 {
    let edge = [
        0.0,
        -0.0,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NAN,
        -f64::NAN,
        9_223_372_036_854_775_808.0,
        -9_223_372_036_854_775_808.0,
        9_007_199_254_740_992.0,
        -9_007_199_254_740_992.0,
        f64::MIN_POSITIVE,
        5e-324,
        0.5,
        -2.5,
    ];
    match rng.below(5) {
        0 => edge[rng.below(edge.len() as u64) as usize],
        1 => f64::from_bits(rng.bits()),
        _ => {
            let near = (x as f64).to_bits();
            f64::from_bits(near.wrapping_add(rng.below(7)).wrapping_sub(3))
        }
    }
}

/// An ordering as the oracle writes it.
fn word(o: std::cmp::Ordering) -> String {
    match o {
        std::cmp::Ordering::Less => "lt",
        std::cmp::Ordering::Equal => "eq",
        std::cmp::Ordering::Greater => "gt",
    }
    .into()
}

#[test]
fn an_int_against_a_float_agrees_with_the_lean_model() {
    let mut rng = Rng::seeded(0xc0_3a7e);
    let mut requests = Vec::new();
    let mut rust = Vec::new();
    for _ in 0..cases(20_000) {
        let x = int(&mut rng);
        let y = float(&mut rng, x);
        let (i, f) = (PropValue::Int(x), PropValue::Float(y));
        let total = cmp_int_float(x, y);
        assert_eq!(total_cmp(&i, &f), total);
        assert_eq!(total_cmp(&f, &i), total.reverse());
        let partial = cmp_int_float_partial(x, y);
        assert_eq!(partial_cmp(&i, &f), partial);
        assert_eq!(
            partial_cmp(&f, &i),
            partial.map(std::cmp::Ordering::reverse)
        );
        let bits = y.to_bits();
        requests.push(format!("cmpif {x} {bits}"));
        rust.push(word(total));
        requests.push(format!("pcmpif {x} {bits}"));
        rust.push(partial.map_or("none".into(), word));
    }
    agree(&requests, &rust);
}
