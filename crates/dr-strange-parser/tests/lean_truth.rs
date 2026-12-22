//! Compiled predicates against the Lean model of openCypher's three-valued
//! logic (`verify/Drsg/Truth.lean`): for random predicates over random rows,
//! `WHERE e` keeps a row exactly where the model calls `e` true, and
//! `WHERE NOT (e)` exactly where it calls it false.

use dr_strange_core::{Database, NodeId};
use dr_strange_lean::{Rng, agree, cases};
use dr_strange_parser::{Statement, parse, parse_statement};

/// The properties a row may hold.
const PROPS: u64 = 3;

/// The rows of one case.
const ROWS: usize = 6;

/// A value as Cypher writes it and as the oracle reads it.
fn value(rng: &mut Rng) -> (String, String) {
    match rng.below(9) {
        0 | 1 => ("null".into(), "n".into()),
        2 => ("true".into(), "t".into()),
        3 => ("false".into(), "f".into()),
        4 => (r#""a""#.into(), "sa".into()),
        5 => (r#""b""#.into(), "sb".into()),
        _ => {
            let n = rng.below(4) as i64 - 1;
            (n.to_string(), format!("i{n}"))
        }
    }
}

/// A random expression at most `depth` deep, as Cypher and as the oracle's
/// prefix form.
fn expr(rng: &mut Rng, depth: u32) -> (String, String) {
    let leaf = depth == 0 || rng.below(4) == 0;
    if leaf {
        return if rng.below(2) == 0 {
            let k = rng.below(PROPS);
            (format!("d.p{k}"), format!("p{k}"))
        } else {
            value(rng)
        };
    }
    let sub = |rng: &mut Rng| expr(rng, depth - 1);
    match rng.below(10) {
        0..=3 => {
            let ops = [
                ("=", "="),
                ("<>", "<>"),
                ("<", "<"),
                ("<=", "<="),
                (">", ">"),
                (">=", ">="),
            ];
            let (c, o) = ops[rng.below(6) as usize];
            let ((ca, oa), (cb, ob)) = (sub(rng), sub(rng));
            (format!("({ca} {c} {cb})"), format!("{o} {oa} {ob}"))
        }
        4 | 5 => {
            let (c, o) = if rng.below(2) == 0 {
                ("AND", "and")
            } else {
                ("OR", "or")
            };
            let ((ca, oa), (cb, ob)) = (sub(rng), sub(rng));
            (format!("({ca} {c} {cb})"), format!("{o} {oa} {ob}"))
        }
        6 => {
            let (ca, oa) = sub(rng);
            (format!("(NOT {ca})"), format!("not {oa}"))
        }
        7 => {
            let (ca, oa) = sub(rng);
            (format!("({ca} IS NULL)"), format!("null {oa}"))
        }
        _ => {
            let (cx, ox) = sub(rng);
            let n = rng.below(3);
            let items: Vec<_> = (0..n).map(|_| sub(rng)).collect();
            let c: Vec<_> = items.iter().map(|i| i.0.as_str()).collect();
            let o: Vec<_> = items.iter().map(|i| i.1.as_str()).collect();
            (
                format!("({cx} IN [{}])", c.join(", ")),
                format!("in{n} {ox} {}", o.join(" ")).trim_end().to_string(),
            )
        }
    }
}

/// The keys of the rows `WHERE pred` keeps.
fn kept(db: &Database, pred: &str) -> Vec<String> {
    let q = format!("MATCH (d:Doc) WHERE {pred} RETURN d");
    let read = parse(&q).unwrap_or_else(|e| panic!("parse `{q}`: {e}"));
    let p = db.plane("startup").unwrap();
    let ids: Vec<NodeId> = p
        .query_from_plan(read.plan)
        .ids()
        .unwrap_or_else(|e| panic!("run `{q}`: {e}"));
    ids.into_iter()
        .map(|id| {
            p.node(id)
                .unwrap()
                .unwrap()
                .external_key
                .unwrap_or_default()
        })
        .collect()
}

#[test]
fn with_the_lean_model() {
    let mut rng = Rng::seeded(0x7275_7468);
    let (mut requests, mut rust) = (Vec::new(), Vec::new());
    for _ in 0..cases(300) {
        let db = Database::in_memory().unwrap();
        let mut rows = Vec::new();
        for r in 0..ROWS {
            let (mut props, mut oracle) = (vec![format!(r#"key:"r{r}""#)], Vec::new());
            for k in 0..PROPS {
                let (c, o) = value(&mut rng);
                if c != "null" {
                    props.push(format!("p{k}: {c}"));
                }
                oracle.push(o);
            }
            let create = format!("CREATE (n:Doc {{{}}})", props.join(", "));
            match parse_statement(&create).unwrap() {
                Statement::Write(w) => {
                    w.apply(&db.plane("startup").unwrap()).unwrap();
                }
                Statement::Read(_) => unreachable!(),
            }
            rows.push(oracle.join(","));
        }
        let (cypher, prefix) = expr(&mut rng, 3);
        let (yes, no) = (kept(&db, &cypher), kept(&db, &format!("NOT {cypher}")));
        for (r, row) in rows.iter().enumerate() {
            let key = format!("r{r}");
            requests.push(format!("truth {row} {prefix}"));
            rust.push(
                match (yes.contains(&key), no.contains(&key)) {
                    (true, false) => "t",
                    (false, true) => "f",
                    (false, false) => "u",
                    (true, true) => "both",
                }
                .to_string(),
            );
        }
    }
    agree(&requests, &rust);
}
