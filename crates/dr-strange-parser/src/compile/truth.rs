//! openCypher's three-valued predicates over core's two-valued evaluator.
//!
//! openCypher gives a predicate one of three values: true, false or unknown
//! (null). Core's evaluator has two, and reads every non-true value as false,
//! so `NOT`, `<>` and a predicate compared as a value would turn an unknown
//! into a kept row. Each predicate is therefore compiled twice over, once for
//! where it is true and once for where it is false, each exact in two-valued
//! logic; unknown is where neither holds. `verify/Drsg/Truth.lean` proves both
//! exact.

use dr_strange_core::compute::expr::{CmpOp, LogicOp};
use dr_strange_core::{Expr, PropValue};

use super::{Scope, balanced, compile_expr};
use crate::Embedder;
use crate::ast::PExpr;

/// What a predicate compiles against.
pub(super) struct Env<'a, 'p, 'q> {
    /// Embeds a search text, for a similarity term.
    pub(super) embedder: Option<&'a dyn Embedder>,
    /// The query's parameters.
    pub(super) params: &'a crate::Params,
    /// The variables in scope.
    pub(super) scope: &'a Scope<'p, 'q>,
}

/// What a comparison operand holds, as openCypher compares it: a boolean, or
/// another non-null value, which equals no boolean and orders against none.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Bool(bool),
    Other,
}

impl Env<'_, '_, '_> {
    fn value(&self, e: &PExpr) -> Result<Expr, String> {
        compile_expr(e, self.embedder, self.params, self.scope)
    }

    /// Where `e` has the truth value `want`: core holds the result exactly
    /// where openCypher evaluates `e` to `want`.
    pub(super) fn is(&self, e: &PExpr, want: bool) -> Result<Expr, String> {
        Ok(match e {
            PExpr::Logic { op, lhs, rhs } => {
                let (a, b) = (self.is(lhs, want)?, self.is(rhs, want)?);
                if matches!((op, want), (LogicOp::And, true) | (LogicOp::Or, false)) {
                    a.and(b)
                } else {
                    a.or(b)
                }
            }
            PExpr::Not(x) => self.is(x, !want)?,
            PExpr::IsNull(x) if is_truth(x) => {
                let known = self.is(x, true)?.or(self.is(x, false)?);
                if want { known.not() } else { known }
            }
            PExpr::IsNull(x) => {
                let missing = self.value(x)?.is_null();
                if want { missing } else { missing.not() }
            }
            PExpr::HasLabel { var, label } => {
                let has = self.scope.read(var, Expr::HasLabel(label.clone()))?;
                if want { has } else { has.not() }
            }
            PExpr::Compare { op, lhs, rhs } => self.compare(*op, lhs, rhs, want)?,
            PExpr::In { lhs, list } => {
                let mut items = Vec::with_capacity(list.len());
                for item in list {
                    items.push(self.compare(CmpOp::Eq, lhs, item, want)?);
                }
                let op = if want { LogicOp::Or } else { LogicOp::And };
                balanced(op, items).unwrap_or(Expr::Literal(PropValue::Bool(!want)))
            }
            PExpr::InValue { lhs, haystack } => self.member(lhs, haystack, want)?,
            PExpr::StringMatch { op, lhs, rhs } => {
                let (a, b) = (self.value(lhs)?, self.value(rhs)?);
                let matched = Expr::StringMatch {
                    op: *op,
                    lhs: Box::new(a.clone()),
                    rhs: Box::new(b.clone()),
                };
                if want {
                    matched
                } else {
                    has_text(a).and(has_text(b)).and(matched.not())
                }
            }
            _ => self.value(e)?.eq(want),
        })
    }

    /// Where `a op b` is `want`.
    fn compare(&self, op: CmpOp, a: &PExpr, b: &PExpr, want: bool) -> Result<Expr, String> {
        if !is_truth(a) && !is_truth(b) {
            let (x, y) = (self.value(a)?, self.value(b)?);
            return Ok(match op {
                CmpOp::Eq | CmpOp::Ne => {
                    // Core holds `null = null` and `null <> 1`, so a missing operand is ruled out first.
                    if (op == CmpOp::Eq) == want {
                        let equal = x.clone().eq(y);
                        if self.never_null(a) || self.never_null(b) {
                            equal
                        } else {
                            x.is_null().not().and(equal)
                        }
                    } else {
                        let unequal = x.clone().ne(y.clone());
                        let unequal = if self.never_null(b) {
                            unequal
                        } else {
                            y.is_null().not().and(unequal)
                        };
                        if self.never_null(a) {
                            unequal
                        } else {
                            x.is_null().not().and(unequal)
                        }
                    }
                }
                ordered => Expr::Compare {
                    op: if want { ordered } else { converse(ordered) },
                    lhs: Box::new(x),
                    rhs: Box::new(y),
                },
            });
        }
        let (cases_a, cases_b) = (self.cases(a)?, self.cases(b)?);
        let mut parts = Vec::new();
        for (ka, ca) in &cases_a {
            for (kb, cb) in &cases_b {
                if outcome(op, *ka, *kb) == Some(want) {
                    parts.push(ca.clone().and(cb.clone()));
                }
            }
        }
        Ok(balanced(LogicOp::Or, parts).unwrap_or(Expr::Literal(PropValue::Bool(false))))
    }

    /// The kinds `e` can hold as a comparison operand, each with where it does.
    fn cases(&self, e: &PExpr) -> Result<Vec<(Kind, Expr)>, String> {
        if is_truth(e) {
            return Ok(vec![
                (Kind::Bool(true), self.is(e, true)?),
                (Kind::Bool(false), self.is(e, false)?),
            ]);
        }
        let v = self.value(e)?;
        let other = v
            .clone()
            .is_null()
            .not()
            .and(v.clone().ne(true))
            .and(v.clone().ne(false));
        Ok(vec![
            (Kind::Bool(true), v.clone().eq(true)),
            (Kind::Bool(false), v.eq(false)),
            (Kind::Other, other),
        ])
    }

    /// Where `needle IN haystack` is `want`, the haystack a per-row value.
    fn member(&self, needle: &PExpr, haystack: &PExpr, want: bool) -> Result<Expr, String> {
        let h = self.value(haystack)?;
        let found = |n: Expr| Expr::In {
            needle: Box::new(n),
            haystack: Box::new(h.clone()),
        };
        // A haystack holding null makes a miss unknown, not false.
        let settled = h
            .clone()
            .is_null()
            .not()
            .and(found(Expr::Literal(PropValue::Null)).not());
        let mut parts = Vec::new();
        if is_truth(needle) {
            for b in [true, false] {
                let hit = found(Expr::Literal(PropValue::Bool(b)));
                parts.push(self.is(needle, b)?.and(if want { hit } else { hit.not() }));
            }
        } else {
            let n = self.value(needle)?;
            let hit = found(n.clone());
            let hit = if want { hit } else { hit.not() };
            parts.push(if self.never_null(needle) {
                hit
            } else {
                n.is_null().not().and(hit)
            });
        }
        let any = balanced(LogicOp::Or, parts).unwrap_or(Expr::Literal(PropValue::Bool(false)));
        Ok(if want { any } else { settled.and(any) })
    }

    /// Whether `e` is a constant that is not null, so needs no presence test.
    fn never_null(&self, e: &PExpr) -> bool {
        match e {
            PExpr::Lit(v) => !matches!(v, PropValue::Null),
            PExpr::Param(name) => !matches!(
                crate::resolve_param(self.params, name),
                Ok(PropValue::Null) | Err(_)
            ),
            _ => false,
        }
    }
}

/// How many predicates may sit inside one another as comparison operands: each
/// compiles twice, once per truth value, so the compiled filter doubles in
/// size with every level.
pub(super) const MAX_PREDICATE_NESTING: usize = 10;

/// Refuse a predicate nested as an operand deeper than [`MAX_PREDICATE_NESTING`].
pub(super) fn check_nesting(e: &PExpr) -> Result<(), String> {
    let depth = doublings(e);
    if depth > MAX_PREDICATE_NESTING {
        return Err(format!(
            "a predicate is compared as a value {depth} levels deep, more than \
             {MAX_PREDICATE_NESTING}; compare its parts instead"
        ));
    }
    Ok(())
}

/// The most predicates on one path that are compiled for both truth values.
fn doublings(e: &PExpr) -> usize {
    let deepest = |xs: &[&PExpr]| xs.iter().map(|x| doublings(x)).max().unwrap_or(0);
    match e {
        PExpr::Compare { lhs, rhs, .. } => {
            deepest(&[lhs, rhs]) + usize::from(is_truth(lhs) || is_truth(rhs))
        }
        PExpr::In { lhs, list } => {
            let all: Vec<&PExpr> = std::iter::once(&**lhs).chain(list).collect();
            deepest(&all) + usize::from(all.iter().any(|x| is_truth(x)))
        }
        PExpr::InValue { lhs, haystack } => deepest(&[lhs, haystack]) + usize::from(is_truth(lhs)),
        PExpr::IsNull(x) => doublings(x) + usize::from(is_truth(x)),
        PExpr::StringMatch { lhs, rhs, .. }
        | PExpr::Logic { lhs, rhs, .. }
        | PExpr::Arith { lhs, rhs, .. } => deepest(&[lhs, rhs]),
        PExpr::Not(x) | PExpr::Neg(x) => doublings(x),
        _ => 0,
    }
}

/// A truth-valued expression: a predicate rather than a value.
pub(super) fn is_truth(e: &PExpr) -> bool {
    matches!(
        e,
        PExpr::Compare { .. }
            | PExpr::Logic { .. }
            | PExpr::Not(_)
            | PExpr::StringMatch { .. }
            | PExpr::In { .. }
            | PExpr::InValue { .. }
            | PExpr::IsNull(_)
            | PExpr::HasLabel { .. }
    )
}

/// Whether `v` has a text form, which the string predicates need: the empty
/// string starts every text and nothing else.
fn has_text(v: Expr) -> Expr {
    v.starts_with("")
}

/// The ordered comparison true exactly where `op` is false between two
/// orderable values.
fn converse(op: CmpOp) -> CmpOp {
    match op {
        CmpOp::Lt => CmpOp::Ge,
        CmpOp::Le => CmpOp::Gt,
        CmpOp::Gt => CmpOp::Le,
        CmpOp::Ge => CmpOp::Lt,
        CmpOp::Eq => CmpOp::Ne,
        CmpOp::Ne => CmpOp::Eq,
    }
}

/// openCypher's `a op b` for operands of these kinds, `None` for unknown.
fn outcome(op: CmpOp, a: Kind, b: Kind) -> Option<bool> {
    match (a, b) {
        (Kind::Bool(x), Kind::Bool(y)) => Some(match op {
            CmpOp::Eq => x == y,
            CmpOp::Ne => x != y,
            CmpOp::Lt => !x & y,
            CmpOp::Le => x <= y,
            CmpOp::Gt => x & !y,
            CmpOp::Ge => x >= y,
        }),
        _ => match op {
            CmpOp::Eq => Some(false),
            CmpOp::Ne => Some(true),
            _ => None,
        },
    }
}
