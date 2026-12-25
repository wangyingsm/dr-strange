//! Integer `arith` and the two value comparisons against the Lean models
//! (`verify/Drsg/Sum.lean`, `Compare.lean` and `Order.lean`): the same
//! operands, and the same result, order or `Null`.

use super::*;
use crate::types::PropDesc;
use dr_strange_lean::{Rng, agree, cases, hex};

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

/// A value, its parts few enough that two often tie: lists and maps nest up to
/// `depth` deep.
pub(crate) fn value(rng: &mut Rng, depth: u64) -> PropValue {
    let floats = [
        0.0,
        -0.0,
        1.0,
        -1.0,
        0.5,
        f64::NAN,
        -f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        9_007_199_254_740_992.0,
        5e-324,
    ];
    let texts = ["", "a", "b", "ab", "é"];
    let text = |rng: &mut Rng| texts[rng.below(texts.len() as u64) as usize].to_string();
    let number = |rng: &mut Rng| floats[rng.below(floats.len() as u64) as usize];
    match rng.below(if depth == 0 { 9 } else { 12 }) {
        0 => PropValue::Null,
        1 => PropValue::Bool(rng.below(2) == 0),
        2 => PropValue::Int([0, 1, -1, 1 << 53, (1 << 53) + 1][rng.below(5) as usize]),
        3 => PropValue::Int(int(rng)),
        4 | 5 => PropValue::Float(number(rng)),
        6 => PropValue::Str(text(rng)),
        7 => PropValue::Bytes(text(rng).into_bytes()),
        8 => PropValue::Vector((0..rng.below(3)).map(|_| number(rng) as f32).collect()),
        9 | 10 => PropValue::List((0..rng.below(4)).map(|_| value(rng, depth - 1)).collect()),
        _ => PropValue::Map(
            (0..rng.below(3))
                .map(|_| {
                    let mut desc = PropDesc::new(value(rng, depth - 1));
                    desc.description = (rng.below(3) == 0).then(|| text(rng));
                    (text(rng), desc)
                })
                .collect(),
        ),
    }
}

/// `v` with one of its parts, a map entry's key or description included, drawn
/// again.
fn nearly(rng: &mut Rng, v: &PropValue) -> PropValue {
    let mut v = v.clone();
    match &mut v {
        PropValue::List(vs) if !vs.is_empty() => {
            let i = rng.below(vs.len() as u64) as usize;
            vs[i] = nearly(rng, &vs[i]);
        }
        PropValue::Map(es) if !es.is_empty() => {
            let i = rng.below(es.len() as u64) as usize;
            let key = es.keys().nth(i).unwrap().clone();
            let mut desc = es.remove(&key).unwrap();
            let mut renamed = key;
            match rng.below(3) {
                0 => desc.value = nearly(rng, &desc.value),
                1 => renamed.push('b'),
                _ => desc.description = [None, Some("a".into())][rng.below(2) as usize].clone(),
            }
            es.insert(renamed, desc);
        }
        _ => v = value(rng, 0),
    }
    v
}

/// A value in the oracle's prefix form, each float written by `float`.
fn written(v: &PropValue, float: &dyn Fn(f64) -> String) -> String {
    let many = |mark: &str, items: Vec<String>| {
        let mut words = vec![format!("{mark}{}", items.len())];
        words.extend(items);
        words.join(" ")
    };
    match v {
        PropValue::Null => "n".into(),
        PropValue::Bool(b) => if *b { "t" } else { "f" }.into(),
        PropValue::Int(i) => format!("i{i}"),
        PropValue::Float(f) => format!("d{}", float(*f)),
        PropValue::Str(s) => format!("s{}", hex(s.as_bytes())),
        PropValue::Bytes(b) => format!("b{}", hex(b)),
        PropValue::Vector(fs) => many("v", fs.iter().map(|f| float(f64::from(*f))).collect()),
        PropValue::List(vs) => many("l", vs.iter().map(|v| written(v, float)).collect()),
        PropValue::Map(es) => many(
            "m",
            es.iter()
                .map(|(k, d)| {
                    let note = d
                        .description
                        .as_ref()
                        .map_or("-".into(), |s| format!("+{}", hex(s.as_bytes())));
                    format!("{} {} {note}", hex(k.as_bytes()), written(&d.value, float))
                })
                .collect(),
        ),
    }
}

/// A value as a request sends it, a float as its bits.
pub(crate) fn sent(v: &PropValue) -> String {
    written(v, &|f| f.to_bits().to_string())
}

/// A value as an answer holds it, a float as its sign and kind or `<m>e<e>`.
pub(crate) fn answered(v: &PropValue) -> String {
    written(v, &|f| {
        let sign = if f.is_sign_negative() { "-" } else { "+" };
        if f.is_nan() {
            return format!("{sign}nan");
        }
        if f.is_infinite() {
            return format!("{sign}inf");
        }
        if f == 0.0 {
            return format!("{sign}0");
        }
        let (exp, frac) = (f.to_bits() >> 52 & 0x7ff, f.to_bits() & ((1 << 52) - 1));
        let (m, e) = match exp {
            0 => (frac, -1074),
            _ => (frac | 1 << 52, exp as i64 - 1075),
        };
        format!("{}{m}e{e}", if f < 0.0 { "-" } else { "" })
    })
}

#[test]
fn two_values_agree_with_the_lean_model() {
    let mut rng = Rng::seeded(0x0_7de7);
    let mut requests = Vec::new();
    let mut rust = Vec::new();
    for _ in 0..cases(20_000) {
        let a = value(&mut rng, 2);
        let b = match rng.below(2) {
            0 => value(&mut rng, 2),
            _ => nearly(&mut rng, &a),
        };
        requests.push(format!("tcmp {} {}", sent(&a), sent(&b)));
        rust.push(format!(
            "{} {} {}",
            word(total_cmp(&a, &b)),
            partial_cmp(&a, &b).map_or("none".into(), word),
            compare(CmpOp::Eq, &a, &b)
        ));
    }
    agree(&requests, &rust);
}
