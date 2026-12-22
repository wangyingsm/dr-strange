//! Text → `LogicalPlan` assertions. Expected plans are built with core's own
//! `Source`/`Step`/`Expr` helpers, so these tests double as a spec for how each
//! Cypher construct maps onto the pipeline.

use dr_strange_core::{
    Agg, AggFunc, Algo, Dir, GraphChannel, HybridSpec, HybridWeights, KeywordChannel, LogicalPlan,
    Metric, NodeId, NodeRef, ProjItem, Projection, PropValue, SortKey, Source, Step, TupleSortKey,
    VectorChannel, at_edge, at_node, distance, edge_dir, edge_type, edge_value, ep, external_key,
    has_label, hops, lit, p, score, similarity,
};
use dr_strange_parser::{
    Embedder, Params, ParseError, Statement, parse, parse_statement, parse_statement_full,
    parse_with_embedder,
};

/// A deterministic stand-in for a real embedding provider: text → a tiny
/// vector derived from it, so tests can assert exact plans.
struct MockEmbedder;
impl Embedder for MockEmbedder {
    fn embed(&self, text: &str) -> Result<Vec<f32>, String> {
        let first = text.chars().next().map_or(0.0, |c| c as u32 as f32);
        Ok(vec![text.len() as f32, first])
    }
}

fn plan(q: &str) -> LogicalPlan {
    parse(q)
        .unwrap_or_else(|e| panic!("parse failed for `{q}`: {e}"))
        .plan
}

#[test]
fn scan_label_only() {
    assert_eq!(
        plan("MATCH (n:Person) RETURN n"),
        LogicalPlan {
            source: Source::ScanLabel("Person".into()),
            steps: vec![],
            project: None,
        }
    );
}

#[test]
fn scan_all_star() {
    assert_eq!(
        plan("MATCH (n) RETURN *"),
        LogicalPlan {
            source: Source::ScanAll,
            steps: vec![],
            project: None,
        }
    );
}

#[test]
fn where_pushdown_on_source() {
    assert_eq!(
        plan("MATCH (p:Paper) WHERE p.year >= 2020 RETURN p"),
        LogicalPlan {
            source: Source::ScanLabel("Paper".into()),
            steps: vec![Step::Filter(p("year").ge(2020))],
            project: None,
        }
    );
}

#[test]
fn expand_out() {
    assert_eq!(
        plan("MATCH (p:Paper)-[:CITES]->(q) RETURN q").steps,
        vec![Step::Expand {
            dir: Dir::Out,
            edge_type: Some("CITES".into()),
        }]
    );
}

#[test]
fn where_pushes_to_the_right_slot() {
    // p.year is on the source node → filter BEFORE the expand; q's label is on
    // the frontier → HasLabel filter AFTER the expand.
    assert_eq!(
        plan("MATCH (p:Paper)-[:CITES]->(q:Paper) WHERE p.year >= 2020 RETURN q"),
        LogicalPlan {
            source: Source::ScanLabel("Paper".into()),
            steps: vec![
                Step::Filter(p("year").ge(2020)),
                Step::Expand {
                    dir: Dir::Out,
                    edge_type: Some("CITES".into()),
                },
                Step::Filter(has_label("Paper")),
            ],
            project: None,
        }
    );
}

#[test]
fn directions_and_bare_relationships() {
    let steps = |q: &str| plan(q).steps;
    assert_eq!(
        steps("MATCH (a)<-[:KNOWS]-(b) RETURN b"),
        vec![Step::Expand {
            dir: Dir::In,
            edge_type: Some("KNOWS".into()),
        }]
    );
    assert_eq!(
        steps("MATCH (a)-[:KNOWS]-(b) RETURN b"),
        vec![Step::Expand {
            dir: Dir::Both,
            edge_type: Some("KNOWS".into()),
        }]
    );
    assert_eq!(
        steps("MATCH (a)-->(b) RETURN b"),
        vec![Step::Expand {
            dir: Dir::Out,
            edge_type: None,
        }]
    );
    assert_eq!(
        steps("MATCH (a)--(b) RETURN b"),
        vec![Step::Expand {
            dir: Dir::Both,
            edge_type: None,
        }]
    );
    assert_eq!(
        steps("MATCH (a)<--(b) RETURN b"),
        vec![Step::Expand {
            dir: Dir::In,
            edge_type: None,
        }]
    );
}

#[test]
fn variable_length() {
    let steps = |q: &str| plan(q).steps;
    assert_eq!(
        steps("MATCH (a)-[:R*1..3]->(b) RETURN b"),
        vec![Step::ExpandVar {
            dir: Dir::Out,
            edge_type: Some("R".into()),
            min: 1,
            max: 3,
        }]
    );
    assert_eq!(
        steps("MATCH (a)-[:R*2]->(b) RETURN b"),
        vec![Step::ExpandVar {
            dir: Dir::Out,
            edge_type: Some("R".into()),
            min: 2,
            max: 2,
        }]
    );
    assert_eq!(
        steps("MATCH (a)-[:R*..4]->(b) RETURN b"),
        vec![Step::ExpandVar {
            dir: Dir::Out,
            edge_type: Some("R".into()),
            min: 1,
            max: 4,
        }]
    );
}

#[test]
fn distinct_order_skip_limit() {
    let pl = plan("MATCH (n:Person) RETURN DISTINCT n ORDER BY n.age DESC SKIP 5 LIMIT 10");
    assert_eq!(pl.source, Source::ScanLabel("Person".into()));
    assert_eq!(
        pl.steps,
        vec![
            Step::Distinct,
            Step::Sort(vec![SortKey {
                expr: p("age"),
                descending: true,
            }]),
            Step::Skip(5),
            Step::Limit(10),
        ]
    );
}

#[test]
fn where_logic_arithmetic_and_isnull() {
    let pl = plan("MATCH (n) WHERE n.a >= 1 AND (n.b < 2 OR NOT n.c = 3) AND n.d IS NULL RETURN n");
    assert_eq!(
        pl.steps,
        vec![
            Step::Filter(p("a").ge(1)),
            // `NOT` is guarded: a node with no `c` must not pass it.
            Step::Filter(p("b").lt(2).or(p("c").is_null().not().and(p("c").ne(3)))),
            Step::Filter(p("d").is_null()),
        ]
    );
}

#[test]
fn arithmetic_precedence() {
    // a + b * 2 → a + (b*2)
    assert_eq!(
        plan("MATCH (n) WHERE n.a + n.b * 2 > 10 RETURN n").steps,
        vec![Step::Filter(p("a").add(p("b").mul(2)).gt(10))]
    );
}

#[test]
fn negative_literal_folds() {
    assert_eq!(
        plan("MATCH (n) WHERE n.x >= -5 RETURN n").steps,
        vec![Step::Filter(p("x").ge(-5))]
    );
}

#[test]
fn string_bool_and_label_predicates() {
    assert_eq!(
        plan("MATCH (n) WHERE n.name = 'Alice' RETURN n").steps,
        vec![Step::Filter(p("name").eq("Alice"))]
    );
    assert_eq!(
        plan("MATCH (n) WHERE n.active = true RETURN n").steps,
        vec![Step::Filter(p("active").eq(lit(true)))]
    );
    assert_eq!(
        plan("MATCH (n) WHERE n:Person RETURN n").steps,
        vec![Step::Filter(has_label("Person"))]
    );
}

#[test]
fn ne_operators_both_spellings() {
    assert_eq!(
        plan("MATCH (n) WHERE n.x <> 1 RETURN n").steps,
        plan("MATCH (n) WHERE n.x != 1 RETURN n").steps
    );
}

#[test]
fn case_insensitive_keywords() {
    let a = plan("match (n:Person) where n.age > 18 return n order by n.age limit 3");
    let b = plan("MATCH (n:Person) WHERE n.age > 18 RETURN n ORDER BY n.age LIMIT 3");
    assert_eq!(a, b);
}

// ---- rejected (clear errors, not silent miscompiles) ----------------------

fn err(q: &str) -> ParseError {
    parse(q).expect_err(&format!("expected `{q}` to be rejected"))
}

#[test]
fn a_predicate_compared_as_a_value_nests_ten_deep_at_most() {
    let nested = |levels: usize| {
        let mut q = String::from("n.a > 1");
        for _ in 0..levels {
            q = format!("({q}) = true");
        }
        format!("MATCH (n) WHERE {q} RETURN n")
    };
    plan(&nested(10));
    let said = err(&nested(11)).to_string();
    assert!(said.contains("11 levels deep"), "{said}");
}

#[test]
fn a_cross_variable_predicate_filters_where_both_ends_are_known() {
    // Placed at the later variable's slot, where the earlier one is reached
    // through `Expr::At` — the same trick row-channel terms already use.
    let pl = plan("MATCH (p)-[:R]->(q) WHERE p.x < q.x RETURN q");
    assert_eq!(
        pl.steps,
        vec![
            Step::Expand {
                dir: Dir::Out,
                edge_type: Some("R".into()),
            },
            Step::Filter(at_node(0, p("x")).lt(p("x"))),
        ]
    );

    // A relationship joins in the same way, at the slot past its hop.
    let pl = plan("MATCH (a)-[r:R]->(b) WHERE r.w > a.x RETURN b");
    assert_eq!(
        pl.steps,
        vec![
            Step::Expand {
                dir: Dir::Out,
                edge_type: Some("R".into()),
            },
            Step::Filter(at_edge(0, ep("w")).gt(at_node(0, p("x")))),
        ]
    );

    // Three slots: the predicate waits for the last variable it names, and no
    // longer — it filters at slot 1, not on the final frontier.
    let pl = plan("MATCH (a)-[:R]->(b)-[:R]->(c) WHERE a.x < b.x RETURN c");
    assert_eq!(pl.steps[1], Step::Filter(at_node(0, p("x")).lt(p("x"))));
}

#[test]
fn a_predicate_is_refused_where_a_variable_length_hop_moves_the_slot() {
    // Past a variable-length hop a row's own length decides which node a slot
    // holds, so reading `b` from a later slot would read a different node per
    // row.
    let said = unsupported("MATCH (a)-[*1..2]->(b)-[:R]->(c) WHERE b.x < c.x RETURN c");
    assert!(said.contains("variable-length hop"), "{said}");
    // A row channel forces the last slot, which runs into the same wall.
    let said = unsupported("MATCH (a)-[*1..2]->(b)-[:R]->(c) WHERE hops() = 2 OR b.x = 1 RETURN c");
    assert!(said.contains("variable-length hop"), "{said}");

    // What stays allowed. At its own slot `b` is the row's current node,
    // whatever the walk was.
    assert!(parse("MATCH (a)-[*1..2]->(b)-[:R]->(c) WHERE b.x = 1 RETURN c").is_ok());
    // Slot 0 is the row's origin in every row, so the hop cannot move it.
    assert!(parse("MATCH (a)-[*1..2]->(b)-[:R]->(c) WHERE a.x < b.x RETURN c").is_ok());
    // Before the hop, every slot is still addressed the same way in every row.
    assert!(parse("MATCH (a)-[:R]->(b)-[*1..2]->(c) WHERE a.x < b.x RETURN c").is_ok());
}

#[test]
fn rejects_returning_earlier_variable() {
    // The rows end on the last pattern node, so an earlier one comes back
    // only as values.
    let said = err("MATCH (p:Paper)-[:R]->(q) RETURN p").to_string();
    assert!(said.contains("RETURN p.name"), "{said}");
}

#[test]
fn a_projection_reads_every_variable_the_row_passed_through() {
    // The row's trail still holds the earlier binding, so the column
    // addresses it with `At`.
    let proj = plan("MATCH (p:Paper)-[:R]->(q) RETURN p.year, q.year")
        .project
        .expect("projected");
    assert_eq!(
        proj.items,
        vec![
            ProjItem::value("p.year", at_node(0, p("year"))),
            // The last variable is the current node: no addressing needed.
            ProjItem::value("q.year", p("year")),
        ]
    );
}

#[test]
fn aggregates_compile_to_the_projection_tail() {
    let proj = plan(
        "MATCH (a:Author)-[:WROTE]->(p:Paper) RETURN a.name, count(*) AS papers, \
         collect(DISTINCT p.year) AS years ORDER BY papers DESC LIMIT 10",
    )
    .project
    .expect("projected");
    assert_eq!(
        proj.items,
        vec![
            ProjItem::value("a.name", at_node(0, p("name"))),
            ProjItem::agg("papers", Agg::count()),
            ProjItem::agg("years", Agg::of(AggFunc::Collect, p("year")).distinct()),
        ]
    );
    // ORDER BY names a column, here by its alias.
    assert_eq!(
        proj.order_by,
        vec![TupleSortKey {
            column: 1,
            descending: true,
        }]
    );
    assert_eq!(proj.limit, Some(10));
}

#[test]
fn order_by_finds_a_column_by_alias_or_by_the_expression_it_returned() {
    for query in [
        "MATCH (n:Paper) RETURN n.year AS y ORDER BY y",
        "MATCH (n:Paper) RETURN n.year AS y ORDER BY n.year",
        "MATCH (n:Paper) RETURN n.year ORDER BY n.year",
    ] {
        let proj = plan(query).project.expect("projected");
        assert_eq!(
            proj.order_by,
            vec![TupleSortKey {
                column: 0,
                descending: false,
            }],
            "{query}"
        );
    }
    // And names the columns when it finds none.
    let said = err("MATCH (n:Paper) RETURN n.year AS y ORDER BY z").to_string();
    assert!(said.contains("must name a returned column: y"), "{said}");
}

#[test]
fn distinct_skip_and_limit_move_to_the_tail_when_a_query_projects() {
    // Steps over node rows; on the tail over tuples.
    let projected = plan("MATCH (n:Paper) RETURN DISTINCT n.year SKIP 1 LIMIT 2");
    assert!(projected.steps.is_empty(), "{:?}", projected.steps);
    let proj = projected.project.expect("projected");
    assert!(proj.distinct);
    assert_eq!((proj.skip, proj.limit), (Some(1), Some(2)));

    // Returning nodes keeps them where they were.
    let nodes = plan("MATCH (n:Paper) RETURN DISTINCT n SKIP 1 LIMIT 2");
    assert_eq!(
        nodes.steps,
        vec![Step::Distinct, Step::Skip(1), Step::Limit(2)]
    );
    assert!(nodes.project.is_none());
}

#[test]
fn rejects_unbounded_variable_length() {
    assert!(matches!(
        err("MATCH (a)-[:R*]->(b) RETURN b"),
        ParseError::Compile(_)
    ));
    assert!(matches!(
        err("MATCH (a)-[:R*2..]->(b) RETURN b"),
        ParseError::Compile(_)
    ));
}

#[test]
fn rejects_duplicate_variable() {
    assert!(matches!(
        err("MATCH (a)-[:R]->(a) RETURN a"),
        ParseError::Compile(_)
    ));
}

#[test]
fn rejects_trailing_and_missing_clauses() {
    assert!(matches!(
        err("MATCH (n) RETURN n EXTRA"),
        ParseError::Syntax(_)
    ));
    assert!(matches!(err("MATCH (n)"), ParseError::Syntax(_)));
    assert!(matches!(err("RETURN n"), ParseError::Syntax(_)));
}

/// The shapes that used to be rejected — `RETURN f.file, f.line`, `key(f)`,
/// `count(f)`, aliases — are the language now. What is left unsupported names
/// the shape and what to write instead: these queries arrive from agents, for
/// which the message is the only documentation.
#[test]
fn a_return_of_values_projects_them() {
    let plan = plan("MATCH (f:Fn) RETURN f.file, f.line AS line, key(f)");
    let proj = plan.project.expect("a RETURN of values projects");
    assert_eq!(
        proj.items,
        vec![
            // Unaliased columns take the query's own wording.
            ProjItem::value("f.file", p("file")),
            ProjItem::value("line", p("line")),
            ProjItem::value("key(f)", external_key()),
        ]
    );
    assert!(!proj.distinct && proj.order_by.is_empty());
}

#[test]
fn a_node_and_a_column_cannot_share_a_return() {
    // A node is not a value, so there is no column it could be.
    let said = err("MATCH (f:Fn) RETURN f, key(f)").to_string();
    assert!(said.contains("node"), "{said}");
    assert!(said.contains("RETURN n.name"), "{said}");
}

#[test]
fn only_count_takes_a_star_and_only_a_projection_orders_by_a_name() {
    // `*` means the rows, which every other fold has no use for.
    assert!(matches!(
        err("MATCH (f:Fn) RETURN sum(*)"),
        ParseError::Syntax(_)
    ));
    // A bare ORDER BY name is a RETURN alias, which a node query has none of.
    let said = err("MATCH (f:Fn) RETURN f ORDER BY calls").to_string();
    assert!(said.contains("alias") && said.contains("nodes"), "{said}");
}

#[test]
fn aliasing_a_returned_node_is_still_unsupported() {
    // Naming a record is not something the row model carries.
    assert!(matches!(
        err("MATCH (f:Fn) RETURN f AS name"),
        ParseError::Syntax(_)
    ));
}

/// Trailing text that is *not* a RETURN this subset lacks stays a plain syntax
/// error — including `AS OF` with an argument it cannot read, which is a
/// broken clause rather than an alias.
#[test]
fn other_trailing_input_is_still_a_syntax_error() {
    assert!(matches!(
        err("MATCH (n) RETURN n AS OF yesterday"),
        ParseError::Syntax(_)
    ));
    assert!(matches!(
        err("MATCH (n) RETURN n LIMIT 5 EXTRA"),
        ParseError::Syntax(_)
    ));
}

#[test]
fn rejects_contradictory_relationship_direction() {
    // `<-...->` has two arrowheads and is meaningless.
    assert!(matches!(
        err("MATCH (a)<-[:R]->(b) RETURN b"),
        ParseError::Syntax(_)
    ));
}

#[test]
fn rejects_empty_variable_length_range() {
    assert!(matches!(
        err("MATCH (a)-[:R*3..1]->(b) RETURN b"),
        ParseError::Compile(_)
    ));
}

#[test]
fn rejects_order_by_non_returned_variable() {
    assert!(matches!(
        err("MATCH (a)-[:R]->(b) RETURN b ORDER BY a.x"),
        ParseError::Compile(_)
    ));
}

// ---- literal / operator coverage ------------------------------------------

#[test]
fn float_literal() {
    assert_eq!(
        plan("MATCH (n) WHERE n.score >= 1.5 RETURN n").steps,
        vec![Step::Filter(p("score").ge(lit(1.5)))]
    );
}

#[test]
fn is_not_null() {
    assert_eq!(
        plan("MATCH (n) WHERE n.x IS NOT NULL RETURN n").steps,
        vec![Step::Filter(p("x").is_null().not())]
    );
}

#[test]
fn subtraction_and_division() {
    assert_eq!(
        plan("MATCH (n) WHERE n.a - n.b > 0 RETURN n").steps,
        vec![Step::Filter(p("a").sub(p("b")).gt(0))]
    );
    assert_eq!(
        plan("MATCH (n) WHERE n.a / 2 > 1 RETURN n").steps,
        vec![Step::Filter(p("a").div(2).gt(1))]
    );
}

#[test]
fn constant_predicate_lands_at_source() {
    assert_eq!(
        plan("MATCH (n) WHERE 1 = 1 RETURN n").steps,
        vec![Step::Filter(lit(1).eq(1))]
    );
}

#[test]
fn negation_of_float_literal_and_expression() {
    // -literal folds to a literal…
    assert_eq!(
        plan("MATCH (n) WHERE n.x >= -1.5 RETURN n").steps,
        vec![Step::Filter(p("x").ge(lit(-1.5)))]
    );
    // …but negating a non-literal becomes `0 - x` (core has no negate node).
    assert_eq!(
        plan("MATCH (n) WHERE -n.x > 0 RETURN n").steps,
        vec![Step::Filter(lit(0).sub(p("x")).gt(0))]
    );
}

#[test]
fn false_and_null_literals() {
    assert_eq!(
        plan("MATCH (n) WHERE n.active = false RETURN n").steps,
        vec![Step::Filter(p("active").eq(lit(false)))]
    );
    // `= null` is true only where `x` is present, and then core's `x = null`
    // is false — so, as in openCypher, it keeps nothing (`IS NULL` asks).
    assert_eq!(
        plan("MATCH (n) WHERE n.x = null RETURN n").steps,
        vec![Step::Filter(
            p("x").is_null().not().and(p("x").eq(lit(PropValue::Null)))
        )]
    );
}

#[test]
fn double_quoted_string() {
    assert_eq!(
        plan("MATCH (n) WHERE n.name = \"Bob\" RETURN n").steps,
        vec![Step::Filter(p("name").eq("Bob"))]
    );
}

#[test]
fn rejects_unknown_variable_in_where() {
    assert!(matches!(
        err("MATCH (n) WHERE m.x = 1 RETURN n"),
        ParseError::Compile(_)
    ));
}

#[test]
fn rejects_unknown_variable_in_return_and_order_by() {
    assert!(matches!(
        err("MATCH (n) RETURN zzz"),
        ParseError::Compile(_)
    ));
    assert!(matches!(
        err("MATCH (n) RETURN n ORDER BY zzz.x"),
        ParseError::Compile(_)
    ));
}

// ---- vector search --------------------------------------------------------

#[test]
fn search_compiles_to_vector_topk() {
    assert_eq!(
        plan("SEARCH (p:Paper) ON embedding NEAR [1.0, 0.0, -0.5] METRIC cosine TOPK 5 RETURN p"),
        LogicalPlan {
            source: Source::VectorTopK {
                label: Some("Paper".into()),
                property: "embedding".into(),
                query: vec![1.0, 0.0, -0.5],
                metric: Metric::Cosine,
                k: 5,
                min_score: None,
            },
            steps: vec![],
            project: None,
        }
    );
}

#[test]
fn search_defaults_metric_cosine_topk_10_and_no_label() {
    assert_eq!(
        plan("SEARCH (n) ON emb NEAR [1.0] RETURN n"),
        LogicalPlan {
            source: Source::VectorTopK {
                label: None,
                property: "emb".into(),
                query: vec![1.0],
                metric: Metric::Cosine,
                k: 10,
                min_score: None,
            },
            steps: vec![],
            project: None,
        }
    );
}

#[test]
fn search_with_where_and_order_by_score() {
    let pl = plan(
        "SEARCH (p:Paper) ON emb NEAR [1.0, 0.0] TOPK 20 \
         WHERE p.year >= 2020 RETURN p ORDER BY score() DESC LIMIT 5",
    );
    assert_eq!(
        pl.source,
        Source::VectorTopK {
            label: Some("Paper".into()),
            property: "emb".into(),
            query: vec![1.0, 0.0],
            metric: Metric::Cosine,
            k: 20,
            min_score: None,
        }
    );
    assert_eq!(
        pl.steps,
        vec![
            Step::Filter(p("year").ge(2020)),
            Step::Sort(vec![SortKey {
                expr: score(),
                descending: true,
            }]),
            Step::Limit(5),
        ]
    );
}

#[test]
fn search_metric_l2_and_dot() {
    let m = |q: &str| match plan(q).source {
        Source::VectorTopK { metric, .. } => metric,
        _ => panic!("expected VectorTopK"),
    };
    assert_eq!(
        m("SEARCH (n) ON e NEAR [1.0] METRIC l2 RETURN n"),
        Metric::L2
    );
    assert_eq!(
        m("SEARCH (n) ON e NEAR [1.0] METRIC dot RETURN n"),
        Metric::Dot
    );
}

#[test]
fn similarity_in_order_by_brute_force_rank() {
    assert_eq!(
        plan(
            "MATCH (n:Paper) RETURN n ORDER BY similarity(n.embedding, [1.0, 0.0], cosine) DESC LIMIT 10"
        ),
        LogicalPlan {
            source: Source::ScanLabel("Paper".into()),
            steps: vec![
                Step::Sort(vec![SortKey {
                    expr: similarity("embedding", vec![1.0, 0.0], Metric::Cosine),
                    descending: true,
                }]),
                Step::Limit(10),
            ],
            project: None,
        }
    );
}

#[test]
fn distance_in_where_defaults_cosine() {
    assert_eq!(
        plan("MATCH (n) WHERE distance(n.emb, [1.0]) < 0.5 RETURN n").steps,
        vec![Step::Filter(
            distance("emb", vec![1.0], Metric::Cosine).lt(lit(0.5))
        )]
    );
}

#[test]
fn score_hops_fusion_in_order_by() {
    assert_eq!(
        plan("MATCH (a)-[:R*1..2]->(n) RETURN n ORDER BY score() * 0.7 + hops() DESC").steps,
        vec![
            Step::ExpandVar {
                dir: Dir::Out,
                edge_type: Some("R".into()),
                min: 1,
                max: 2,
            },
            Step::Sort(vec![SortKey {
                expr: score().mul(lit(0.7)).add(hops()),
                descending: true,
            }]),
        ]
    );
}

#[test]
fn search_by_text_embeds_via_the_embedder() {
    // "hi" → MockEmbedder → [len=2, first='h'=104].
    let pl = parse_with_embedder(
        "SEARCH (p:Paper) ON embedding NEAR \"hi\" TOPK 5 RETURN p",
        &MockEmbedder,
    )
    .unwrap();
    assert_eq!(
        pl.plan.source,
        Source::VectorTopK {
            label: Some("Paper".into()),
            property: "embedding".into(),
            query: vec![2.0, 'h' as u32 as f32],
            metric: Metric::Cosine,
            k: 5,
            min_score: None,
        }
    );
}

#[test]
fn text_search_without_an_embedder_is_a_clear_error() {
    let e = parse("SEARCH (n) ON e NEAR \"hello\" RETURN n").unwrap_err();
    assert!(matches!(e, ParseError::Compile(_)));
    assert!(
        e.to_string().contains("embedding provider"),
        "message should point at the missing provider: {e}"
    );
}

#[test]
fn similarity_by_text_embeds_too() {
    // "cat" → [3, 'c'=99].
    let pl = parse_with_embedder(
        "MATCH (n:Paper) RETURN n ORDER BY similarity(n.embedding, \"cat\") DESC LIMIT 3",
        &MockEmbedder,
    )
    .unwrap();
    assert_eq!(
        pl.plan.steps,
        vec![
            Step::Sort(vec![SortKey {
                expr: similarity("embedding", vec![3.0, 'c' as u32 as f32], Metric::Cosine),
                descending: true,
            }]),
            Step::Limit(3),
        ]
    );
}

#[test]
fn beam_after_match_compiles_to_expand_beam() {
    assert_eq!(
        plan(
            "MATCH (a:Paper) \
             BEAM (b:Paper) OUT :CITES ON embedding NEAR [1.0, 0.0] METRIC cosine WIDTH 4 DEPTH 3 \
             RETURN b"
        ),
        LogicalPlan {
            source: Source::ScanLabel("Paper".into()),
            steps: vec![
                Step::ExpandBeam {
                    dir: Dir::Out,
                    edge_type: Some("CITES".into()),
                    property: "embedding".into(),
                    query: vec![1.0, 0.0],
                    metric: Metric::Cosine,
                    width: 4,
                    depth: 3,
                },
                // b's label → a HasLabel filter on the beam frontier.
                Step::Filter(has_label("Paper")),
            ],
            project: None,
        }
    );
}

#[test]
fn beam_defaults_metric_and_supports_directions() {
    // No METRIC → cosine; IN direction; no edge type; anonymous result.
    assert_eq!(
        plan("MATCH (a) BEAM (b) IN ON emb NEAR [1.0] WIDTH 2 DEPTH 1 RETURN b").steps,
        vec![Step::ExpandBeam {
            dir: Dir::In,
            edge_type: None,
            property: "emb".into(),
            query: vec![1.0],
            metric: Metric::Cosine,
            width: 2,
            depth: 1,
        }]
    );
}

#[test]
fn beam_embeds_text_and_composes_after_search() {
    // "cat" → MockEmbedder → [3, 'c'].
    let pl = parse_with_embedder(
        "SEARCH (a:Paper) ON embedding NEAR [1.0, 0.0] TOPK 5 \
         BEAM (b) OUT :CITES ON embedding NEAR \"cat\" WIDTH 3 DEPTH 2 \
         RETURN b ORDER BY score() DESC",
        &MockEmbedder,
    )
    .unwrap();
    assert_eq!(
        pl.plan.source,
        Source::VectorTopK {
            label: Some("Paper".into()),
            property: "embedding".into(),
            query: vec![1.0, 0.0],
            metric: Metric::Cosine,
            k: 5,
            min_score: None,
        }
    );
    assert_eq!(
        pl.plan.steps,
        vec![
            Step::ExpandBeam {
                dir: Dir::Out,
                edge_type: Some("CITES".into()),
                property: "embedding".into(),
                query: vec![3.0, 'c' as u32 as f32],
                metric: Metric::Cosine,
                width: 3,
                depth: 2,
            },
            Step::Sort(vec![SortKey {
                expr: score(),
                descending: true,
            }]),
        ]
    );
}

#[test]
fn beam_requires_width_and_depth() {
    assert!(matches!(
        err("MATCH (a) BEAM (b) OUT ON emb NEAR [1.0] WIDTH 2 RETURN b"),
        ParseError::Syntax(_)
    ));
}

#[test]
fn rejects_unknown_function_and_metric() {
    assert!(matches!(
        err("MATCH (n) RETURN n ORDER BY foo(n.x)"),
        ParseError::Syntax(_)
    ));
    assert!(matches!(
        err("SEARCH (n) ON e NEAR [1.0] METRIC banana RETURN n"),
        ParseError::Syntax(_)
    ));
}

#[test]
fn where_param_resolves_at_parse_time() {
    let mut params = Params::new();
    params.insert("min".into(), PropValue::Int(25));
    params.insert("who".into(), PropValue::Str("Alice".into()));
    let stmt = parse_statement_full(
        "MATCH (n:Person) WHERE n.age > $min AND n.name = $who RETURN n",
        None,
        &params,
    )
    .unwrap();
    let plan = match stmt {
        Statement::Read(r) => r.plan,
        Statement::Write(_) => panic!("expected read"),
    };
    assert_eq!(
        plan.steps,
        vec![
            Step::Filter(p("age").gt(25)),
            Step::Filter(p("name").eq("Alice")),
        ]
    );
}

#[test]
fn unbound_param_in_a_read_errors() {
    // No params → `$missing` can't resolve.
    assert!(matches!(
        parse_statement("MATCH (n) WHERE n.x = $missing RETURN n"),
        Err(ParseError::Compile(_))
    ));
}

#[test]
fn error_display_distinguishes_syntax_from_compile() {
    assert!(
        parse("MATCH (n)")
            .unwrap_err()
            .to_string()
            .starts_with("syntax error:")
    );
    assert!(
        parse("MATCH (a)-[:R*]->(b) RETURN b")
            .unwrap_err()
            .to_string()
            .starts_with("unsupported query:")
    );
}

// ---- key-seek (ROADMAP §7) -----------------------------------------------

#[test]
fn key_equality_on_the_source_becomes_a_seek() {
    // The seek replaces the scan; the label survives as a filter, because
    // SeekKeys resolves by key alone.
    assert_eq!(
        plan(r#"MATCH (n:Doc) WHERE key(n) = "paper-42" RETURN n"#),
        LogicalPlan {
            source: Source::SeekKeys(vec!["paper-42".into()]),
            steps: vec![Step::Filter(has_label("Doc"))],
            project: None,
        }
    );
}

#[test]
fn unlabelled_key_seek_has_no_residual_filter() {
    assert_eq!(
        plan(r#"MATCH (n) WHERE key(n) = "paper-42" RETURN n"#),
        LogicalPlan {
            source: Source::SeekKeys(vec!["paper-42".into()]),
            steps: vec![],
            project: None,
        }
    );
}

#[test]
fn key_in_list_seeks_every_key() {
    assert_eq!(
        plan(r#"MATCH (n) WHERE key(n) IN ["a", "b", "c"] RETURN n"#),
        LogicalPlan {
            source: Source::SeekKeys(vec!["a".into(), "b".into(), "c".into()]),
            steps: vec![],
            project: None,
        }
    );
}

#[test]
fn key_seek_keeps_the_other_conjuncts_as_filters() {
    assert_eq!(
        plan(r#"MATCH (n:Doc) WHERE key(n) = "k" AND n.year >= 2020 RETURN n"#),
        LogicalPlan {
            source: Source::SeekKeys(vec!["k".into()]),
            steps: vec![
                Step::Filter(has_label("Doc")),
                Step::Filter(p("year").ge(2020)),
            ],
            project: None,
        }
    );
}

#[test]
fn key_seek_anchors_a_traversal() {
    assert_eq!(
        plan(r#"MATCH (n)-[:KNOWS]->(m:Person) WHERE key(n) = "ada" RETURN m"#),
        LogicalPlan {
            source: Source::SeekKeys(vec!["ada".into()]),
            steps: vec![
                Step::Expand {
                    dir: Dir::Out,
                    edge_type: Some("KNOWS".into()),
                },
                Step::Filter(has_label("Person")),
            ],
            project: None,
        }
    );
}

#[test]
fn key_on_a_later_variable_stays_a_filter() {
    // Only the *source* variable can become a seek; elsewhere `key()` is an
    // ordinary expression over the current node.
    assert_eq!(
        plan(r#"MATCH (a:Person)-[:KNOWS]->(b) WHERE key(b) = "alan" RETURN b"#),
        LogicalPlan {
            source: Source::ScanLabel("Person".into()),
            steps: vec![
                Step::Expand {
                    dir: Dir::Out,
                    edge_type: Some("KNOWS".into()),
                },
                Step::Filter(external_key().eq("alan")),
            ],
            project: None,
        }
    );
}

#[test]
fn key_seek_resolves_a_parameter() {
    let mut params = Params::new();
    params.insert("k".into(), PropValue::Str("paper-7".into()));
    let stmt =
        parse_statement_full(r#"MATCH (n) WHERE key(n) = $k RETURN n"#, None, &params).unwrap();
    let Statement::Read(read) = stmt else {
        panic!("expected a read")
    };
    assert_eq!(read.plan.source, Source::SeekKeys(vec!["paper-7".into()]));
}

#[test]
fn key_is_usable_as_an_ordinary_term() {
    // Not an equality, so no seek — just a predicate over the key.
    assert_eq!(
        plan("MATCH (n) WHERE key(n) IS NOT NULL RETURN n"),
        LogicalPlan {
            source: Source::ScanAll,
            steps: vec![Step::Filter(external_key().is_null().not())],
            project: None,
        }
    );
}

#[test]
fn in_over_a_property_expands_to_equalities() {
    assert_eq!(
        plan("MATCH (n) WHERE n.year IN [2020, 2021] RETURN n"),
        LogicalPlan {
            source: Source::ScanAll,
            steps: vec![Step::Filter(p("year").eq(2020).or(p("year").eq(2021)))],
            project: None,
        }
    );
}

#[test]
fn string_predicates_parse_at_comparison_precedence() {
    for (query, expected) in [
        (
            r#"MATCH (n) WHERE n.title CONTAINS "graph" RETURN n"#,
            p("title").contains("graph"),
        ),
        (
            r#"MATCH (n) WHERE n.name STARTS WITH "Al" RETURN n"#,
            p("name").starts_with("Al"),
        ),
        (
            r#"MATCH (n) WHERE n.file ENDS WITH ".pdf" RETURN n"#,
            p("file").ends_with(".pdf"),
        ),
    ] {
        assert_eq!(
            plan(query).steps,
            vec![Step::Filter(expected)],
            "for `{query}`"
        );
    }
}

#[test]
fn string_predicates_are_case_insensitive_and_compose() {
    // Keywords lex case-insensitively like the rest of the language, and sit
    // at comparison precedence so AND binds looser — which the compiler then
    // splits into one pushable Filter per conjunct.
    assert_eq!(
        plan(r#"MATCH (n) WHERE n.a starts with "x" AND n.b contains "y" RETURN n"#).steps,
        vec![
            Step::Filter(p("a").starts_with("x")),
            Step::Filter(p("b").contains("y")),
        ]
    );
}

/// `contains` is only an operator on a word boundary — a property called
/// `contains_pii` must still parse as a property.
#[test]
fn a_property_named_like_an_operator_is_not_an_operator() {
    assert_eq!(
        plan("MATCH (n) WHERE n.contains_pii = true RETURN n").steps,
        vec![Step::Filter(p("contains_pii").eq(true))]
    );
}

/// `IN` over a literal list stays sugar for equalities; `IN` over anything
/// else is membership evaluated per row, which cannot be expanded that way.
#[test]
fn in_over_a_non_literal_is_membership_not_sugar() {
    assert_eq!(
        plan(r#"MATCH (n) WHERE "graph" IN n.tags RETURN n"#).steps,
        vec![Step::Filter(lit("graph").is_in(p("tags")))]
    );
    // The literal-list form is untouched.
    assert_eq!(
        plan("MATCH (n) WHERE n.year IN [2020] RETURN n").steps,
        vec![Step::Filter(p("year").eq(2020))]
    );
}

// ---- keyword search (ROADMAP §7) -----------------------------------------

#[test]
fn keyword_search_compiles_to_a_bm25_source() {
    assert_eq!(
        plan(r#"SEARCH (d:Doc) ON body MATCHING "graph databases" TOPK 5 RETURN d"#),
        LogicalPlan {
            source: Source::KeywordTopK {
                label: "Doc".into(),
                property: "body".into(),
                query: "graph databases".into(),
                k: 5,
            },
            steps: vec![],
            project: None,
        }
    );
}

#[test]
fn keyword_search_defaults_topk_and_chains_a_typed_hop() {
    assert_eq!(
        plan(r#"SEARCH (d:Doc) ON body MATCHING "rust" -[:CITES]->(p:Paper) RETURN p"#),
        LogicalPlan {
            source: Source::KeywordTopK {
                label: "Doc".into(),
                property: "body".into(),
                query: "rust".into(),
                k: 10,
            },
            steps: vec![
                Step::Expand {
                    dir: Dir::Out,
                    edge_type: Some("CITES".into()),
                },
                Step::Filter(has_label("Paper")),
            ],
            project: None,
        }
    );
}

#[test]
fn keyword_search_needs_a_label() {
    assert!(matches!(
        err(r#"SEARCH (d) ON body MATCHING "rust" RETURN d"#),
        ParseError::Compile(_)
    ));
}

#[test]
fn vector_search_chains_a_typed_hop_too() {
    assert_eq!(
        plan("SEARCH (d:Doc) ON emb NEAR [1.0, 2.0] TOPK 3 -[:CITES]->(p) RETURN p"),
        LogicalPlan {
            source: Source::VectorTopK {
                label: Some("Doc".into()),
                property: "emb".into(),
                query: vec![1.0, 2.0],
                metric: Metric::Cosine,
                k: 3,
                min_score: None,
            },
            steps: vec![Step::Expand {
                dir: Dir::Out,
                edge_type: Some("CITES".into()),
            }],
            project: None,
        }
    );
}

// ---- hybrid retrieval (ROADMAP §7) ---------------------------------------

#[test]
fn hybrid_all_three_channels() {
    assert_eq!(
        plan(
            r#"HYBRID (d:Doc)
                 VECTOR ON embedding NEAR [1.0, 2.0] METRIC dot WEIGHT 2.0
                 KEYWORD ON body MATCHING "graph databases" WEIGHT 1.5
                 GRAPH HOPS 2 DECAY 0.5 SEEDS 5 WEIGHT 0.25
                 CANDIDATES 50 TOPK 7
               RETURN d"#
        ),
        LogicalPlan {
            source: Source::Hybrid(Box::new(HybridSpec {
                label: Some("Doc".into()),
                vector: Some(VectorChannel {
                    property: "embedding".into(),
                    query: vec![1.0, 2.0],
                    metric: Metric::Dot,
                }),
                keyword: Some(KeywordChannel {
                    property: "body".into(),
                    query: "graph databases".into(),
                }),
                graph: Some(GraphChannel {
                    hops: 2,
                    decay: 0.5,
                    seeds: 5,
                }),
                weights: HybridWeights {
                    vector: 2.0,
                    keyword: 1.5,
                    graph: 0.25,
                },
                candidates: 50,
                k: 7,
            })),
            steps: vec![],
            project: None,
        }
    );
}

#[test]
fn hybrid_defaults_and_channel_subset() {
    let LogicalPlan { source, steps, .. } =
        plan(r#"HYBRID (d:Doc) KEYWORD ON body MATCHING "rust" RETURN d"#);
    assert!(steps.is_empty());
    let Source::Hybrid(spec) = source else {
        panic!("expected a hybrid source")
    };
    assert!(spec.vector.is_none() && spec.graph.is_none());
    assert_eq!(spec.weights, HybridWeights::default());
    assert_eq!((spec.candidates, spec.k), (100, 10));
}

#[test]
fn hybrid_composes_with_the_rest_of_the_query() {
    let steps = plan(
        r#"HYBRID (d:Doc) KEYWORD ON body MATCHING "rust" TOPK 20
             -[:CITES]->(p:Paper)
           WHERE p.year >= 2020
           RETURN p ORDER BY score() DESC LIMIT 5"#,
    )
    .steps;
    assert_eq!(
        steps,
        vec![
            Step::Expand {
                dir: Dir::Out,
                edge_type: Some("CITES".into()),
            },
            Step::Filter(has_label("Paper")),
            Step::Filter(p("year").ge(2020)),
            Step::Sort(vec![SortKey {
                expr: score(),
                descending: true,
            }]),
            Step::Limit(5),
        ]
    );
}

#[test]
fn hybrid_needs_a_retrieval_channel() {
    assert!(matches!(
        err("HYBRID (d:Doc) GRAPH HOPS 2 DECAY 0.5 RETURN d"),
        ParseError::Compile(_)
    ));
}

#[test]
fn hybrid_keyword_channel_needs_a_label() {
    assert!(matches!(
        err(r#"HYBRID (d) KEYWORD ON body MATCHING "rust" RETURN d"#),
        ParseError::Compile(_)
    ));
}

// ---- algorithms (ROADMAP §7) ---------------------------------------------

#[test]
fn call_pagerank_with_arguments() {
    assert_eq!(
        plan(
            "CALL pagerank(damping: 0.5, iterations: 3, tolerance: 0.01) ON (n:Paper) \
             RETURN n ORDER BY score() DESC LIMIT 10"
        ),
        LogicalPlan {
            source: Source::Algo {
                label: Some("Paper".into()),
                algo: Algo::PageRank {
                    damping: 0.5,
                    max_iters: 3,
                    tolerance: 0.01,
                },
            },
            steps: vec![
                Step::Sort(vec![SortKey {
                    expr: score(),
                    descending: true,
                }]),
                Step::Limit(10),
            ],
            project: None,
        }
    );
}

#[test]
fn call_defaults_match_the_builder_api() {
    assert_eq!(
        plan("CALL pagerank() ON (n) RETURN n").source,
        Source::Algo {
            label: None,
            algo: Algo::PageRank {
                damping: 0.85,
                max_iters: 20,
                tolerance: 1e-6,
            },
        }
    );
}

#[test]
fn call_components_and_louvain() {
    assert_eq!(
        plan("CALL components() ON (n:Doc) RETURN n").source,
        Source::Algo {
            label: Some("Doc".into()),
            algo: Algo::ConnectedComponents,
        }
    );
    assert_eq!(
        plan("CALL louvain(max_levels: 3) ON (n) RETURN n").source,
        Source::Algo {
            label: None,
            algo: Algo::Louvain {
                max_levels: 3,
                min_gain: 1e-9,
            },
        }
    );
}

#[test]
fn call_shortest_path_by_key_and_by_id() {
    assert_eq!(
        plan(r#"CALL shortest_path(from: "ada", to: 7, dir: "both") ON (n) RETURN n"#).source,
        Source::Algo {
            label: None,
            algo: Algo::ShortestPath {
                from: NodeRef::Key("ada".into()),
                to: NodeRef::Id(NodeId(7)),
                dir: Dir::Both,
                weight: None,
            },
        }
    );
}

#[test]
fn call_result_composes_with_a_typed_hop() {
    assert_eq!(
        plan("CALL pagerank() ON (n:Paper) -[:CITES]->(q:Paper) RETURN q").steps,
        vec![
            Step::Expand {
                dir: Dir::Out,
                edge_type: Some("CITES".into()),
            },
            Step::Filter(has_label("Paper")),
        ]
    );
}

#[test]
fn call_rejects_unknown_algorithms_and_arguments() {
    assert!(matches!(
        err("CALL betweenness() ON (n) RETURN n"),
        ParseError::Compile(_)
    ));
    assert!(matches!(
        err("CALL pagerank(dampening: 0.85) ON (n) RETURN n"),
        ParseError::Compile(_)
    ));
    // shortest_path needs both endpoints.
    assert!(matches!(
        err(r#"CALL shortest_path(from: "ada") ON (n) RETURN n"#),
        ParseError::Compile(_)
    ));
    // and a direction it understands.
    assert!(matches!(
        err(r#"CALL shortest_path(from: "a", to: "b", dir: "sideways") ON (n) RETURN n"#),
        ParseError::Compile(_)
    ));
}

// ---- AS OF (ROADMAP §7) ---------------------------------------------------

fn as_of(q: &str) -> Option<dr_strange_parser::AsOfSpec> {
    parse(q)
        .unwrap_or_else(|e| panic!("parse failed for `{q}`: {e}"))
        .as_of
}

#[test]
fn as_of_reads_a_commit_sequence() {
    assert_eq!(
        as_of("MATCH (n:Doc) RETURN n LIMIT 5 AS OF 41337"),
        Some(dr_strange_parser::AsOfSpec::Seq(41337))
    );
}

#[test]
fn as_of_reads_an_rfc3339_instant() {
    // 2026-07-01T00:00:00Z
    assert_eq!(
        as_of(r#"MATCH (n) RETURN n AS OF "2026-07-01T00:00:00Z""#),
        Some(dr_strange_parser::AsOfSpec::Time(1_782_864_000_000))
    );
    // The unix epoch itself, and a fractional-second offset form.
    assert_eq!(
        as_of(r#"MATCH (n) RETURN n AS OF "1970-01-01T00:00:00Z""#),
        Some(dr_strange_parser::AsOfSpec::Time(0))
    );
    assert_eq!(
        as_of(r#"MATCH (n) RETURN n AS OF "1970-01-01T01:30:00.250+01:30""#),
        Some(dr_strange_parser::AsOfSpec::Time(250))
    );
}

#[test]
fn as_of_time_takes_epoch_milliseconds() {
    assert_eq!(
        as_of("MATCH (n) RETURN n AS OF TIME 1782864000000"),
        Some(dr_strange_parser::AsOfSpec::Time(1_782_864_000_000))
    );
    assert_eq!(
        as_of("MATCH (n) RETURN n AS OF TIME -1000"),
        Some(dr_strange_parser::AsOfSpec::Time(-1000))
    );
}

#[test]
fn as_of_is_absent_by_default_and_applies_to_every_source() {
    assert_eq!(as_of("MATCH (n) RETURN n"), None);
    assert_eq!(
        as_of("CALL pagerank() ON (n) RETURN n AS OF 12"),
        Some(dr_strange_parser::AsOfSpec::Seq(12))
    );
    assert_eq!(
        as_of(r#"SEARCH (d:Doc) ON body MATCHING "rust" RETURN d AS OF 12"#),
        Some(dr_strange_parser::AsOfSpec::Seq(12))
    );
}

#[test]
fn as_of_rejects_a_malformed_timestamp() {
    assert!(matches!(
        err(r#"MATCH (n) RETURN n AS OF "yesterday""#),
        ParseError::Syntax(_)
    ));
    assert!(matches!(
        err(r#"MATCH (n) RETURN n AS OF "2026-07-01""#),
        ParseError::Syntax(_)
    ));
    // No zone designator.
    assert!(matches!(
        err(r#"MATCH (n) RETURN n AS OF "2026-07-01T00:00:00""#),
        ParseError::Syntax(_)
    ));
}

// ---- the `ON <property>` default -----------------------------------------

#[test]
fn near_defaults_the_property_to_embedding() {
    // `embedding` is what the digest pipeline writes, so a NEAR clause need
    // not repeat it. Explicit and implicit compile identically.
    assert_eq!(
        plan("SEARCH (d:Doc) NEAR [1.0, 2.0] TOPK 3 RETURN d"),
        plan("SEARCH (d:Doc) ON embedding NEAR [1.0, 2.0] TOPK 3 RETURN d")
    );
    assert_eq!(
        plan("SEARCH (d:Doc) NEAR [1.0] RETURN d").source,
        Source::VectorTopK {
            label: Some("Doc".into()),
            property: "embedding".into(),
            query: vec![1.0],
            metric: Metric::Cosine,
            k: 10,
            min_score: None,
        }
    );
}

#[test]
fn hybrid_vector_channel_defaults_the_property_too() {
    assert_eq!(
        plan(r#"HYBRID (d:Doc) VECTOR NEAR [1.0] GRAPH HOPS 2 DECAY 0.5 RETURN d"#),
        plan(r#"HYBRID (d:Doc) VECTOR ON embedding NEAR [1.0] GRAPH HOPS 2 DECAY 0.5 RETURN d"#)
    );
}

#[test]
fn beam_defaults_the_property_too() {
    assert_eq!(
        plan("MATCH (a:Doc) BEAM (b) OUT :CITES NEAR [1.0] WIDTH 4 DEPTH 2 RETURN b"),
        plan("MATCH (a:Doc) BEAM (b) OUT :CITES ON embedding NEAR [1.0] WIDTH 4 DEPTH 2 RETURN b")
    );
}

#[test]
fn matching_still_requires_an_explicit_property() {
    // Keyword properties follow no convention (body/text/description), so
    // guessing would silently search nothing.
    let e = err(r#"SEARCH (d:Doc) MATCHING "rust" RETURN d"#);
    assert!(
        matches!(&e, ParseError::Compile(m) if m.contains("ON <property>")),
        "expected a clear compile error, got {e}"
    );
    assert!(matches!(
        err(r#"HYBRID (d:Doc) KEYWORD MATCHING "rust" RETURN d"#),
        ParseError::Syntax(_) | ParseError::Compile(_)
    ));
}

// ---- GRAPH decay default -------------------------------------------------

#[test]
fn hybrid_graph_channel_defaults_decay() {
    // The RPC, MCP and CLI surfaces all default graph decay to 0.5; the
    // language now agrees, so HOPS alone is enough to enable the channel.
    assert_eq!(
        plan(r#"HYBRID (d:Doc) VECTOR NEAR [1.0] GRAPH HOPS 2 RETURN d"#),
        plan(r#"HYBRID (d:Doc) VECTOR NEAR [1.0] GRAPH HOPS 2 DECAY 0.5 RETURN d"#)
    );
    let Source::Hybrid(spec) =
        plan(r#"HYBRID (d:Doc) VECTOR NEAR [1.0] GRAPH HOPS 3 RETURN d"#).source
    else {
        panic!("expected a hybrid source")
    };
    assert_eq!(
        spec.graph,
        Some(GraphChannel {
            hops: 3,
            decay: 0.5,
            seeds: 10,
        })
    );
}

// ---- error positions -----------------------------------------------------
//
// A clause that has started — its leading keyword matched — must report its
// own failure, not unwind to the top and blame the query's first token.

/// The `near \`…\`` fragment of a syntax error.
fn err_at(q: &str) -> String {
    match err(q) {
        ParseError::Syntax(m) => m,
        other => panic!("expected a syntax error for `{q}`, got {other}"),
    }
}

#[test]
fn a_malformed_channel_reports_at_the_channel() {
    // VECTOR without NEAR: the error points at what follows VECTOR.
    let m = err_at(r#"HYBRID (n) VECTOR "model" GRAPH HOPS 2 RETURN n"#);
    assert!(m.contains(r#""model""#), "{m}");
    assert!(
        !m.contains("HYBRID (n) VECTOR"),
        "blamed the whole query: {m}"
    );

    // GRAPH without HOPS.
    let m = err_at("HYBRID (n:Doc) GRAPH DECAY 0.5 RETURN n");
    assert!(m.starts_with("near `DECAY"), "{m}");
}

#[test]
fn a_missing_return_reports_at_the_end() {
    for q in [
        "MATCH (n)",
        "MATCH (n:Doc) WHERE n.year > 2000",
        r#"SEARCH (d:Doc) ON body MATCHING "rust" TOPK 10"#,
    ] {
        assert_eq!(err_at(q), "unexpected end of query", "for `{q}`");
    }
}

#[test]
fn committing_a_read_clause_does_not_break_writes() {
    // `MATCH … SET/REMOVE/DELETE` is tried before the read grammar, so
    // committing to RETURN inside a read must not capture a write.
    for q in [
        "MATCH (n:Doc) WHERE n.x = 1 SET n.y = 2",
        "MATCH (n:Doc) REMOVE n.y",
        "MATCH (n:Doc) DETACH DELETE n",
        "MATCH (n:Doc) CREATE (n)-[:R]->(m:Other {key: \"k\"})",
    ] {
        assert!(
            matches!(parse_statement(q), Ok(Statement::Write(_))),
            "expected a write for `{q}`"
        );
    }
}

#[test]
fn a_typo_late_in_a_write_is_reported_near_the_typo() {
    // The read grammar used to have the last word: every mistyped CREATE was
    // "near `CREATE …`", because that is where a MATCH failed to appear.
    let cases = [
        // A missing colon deep inside the third path's property map.
        (
            r#"CREATE (a:P {key:"a"}), (b:P {key:"b"}), (a)-[:R {since 2020}]->(b)"#,
            "since 2020",
        ),
        // A missing colon in a node's map.
        (r#"CREATE (a:P {key:"a", age 30})"#, "age 30"),
        // An edge without a type.
        (
            r#"CREATE (a:P {key:"a"}), (b:P {key:"b"}), (a)-[R]->(b)"#,
            "R]->(b)",
        ),
        // A MERGE with a broken ON clause.
        (
            r#"MERGE (n:P {key:"k"}) ON CREATE SET n.x = "#,
            "unexpected end",
        ),
        // A SET item with no value, after a MATCH.
        (
            "MATCH (n:P) WHERE n.age > 30 SET n.flag = ",
            "unexpected end",
        ),
        // A DELETE with a bad target list, after a MATCH.
        ("MATCH (n:P) DETACH DELETE n, 42", "42"),
    ];
    for (q, want) in cases {
        let m = err_at(q);
        assert!(m.contains(want), "`{q}`: {m}");
        assert!(!m.contains("near `CREATE"), "blamed token 0 for `{q}`: {m}");
        assert!(!m.contains("near `MERGE"), "blamed token 0 for `{q}`: {m}");
        assert!(!m.contains("near `MATCH"), "blamed token 0 for `{q}`: {m}");
    }
}

#[test]
fn a_mistyped_return_is_reported_from_the_reading_that_got_furthest() {
    // Both readings of a MATCH fail; the read one reached the typo.
    let m = err_at("MATCH (n:P) WHERE n.age > 30 RETRUN n");
    assert!(m.starts_with("near `RETRUN"), "{m}");
    // A read whose source is not MATCH still reports at its own fault.
    let m = err_at(r#"SEARCH (d:Doc) ON body MATCHING "x" RETRUN d"#);
    assert!(m.starts_with("near `RETRUN"), "{m}");
}

// ---- unsupported openCypher shapes are named, with the rewrite --------------

/// The message of an unsupported-query error.
fn unsupported(q: &str) -> String {
    match err(q) {
        ParseError::Compile(m) => m,
        other => panic!("expected an unsupported-query error for `{q}`, got {other}"),
    }
}

#[test]
fn clauses_this_cut_lacks_are_refused_by_name() {
    let cases = [
        ("OPTIONAL MATCH (a:P) RETURN a", "OPTIONAL MATCH"),
        (
            "MATCH (a:P) OPTIONAL MATCH (a)-[:R]->(b) RETURN b",
            "OPTIONAL MATCH",
        ),
        ("MATCH (a:P) MATCH (b:Q) RETURN b", "second MATCH"),
        (
            "MATCH (a:P) WHERE a.x = 1 MATCH (b:Q) RETURN b",
            "second MATCH",
        ),
        ("MATCH (a:P) WITH a RETURN a", "WITH"),
        ("MATCH (a:P) RETURN a UNION MATCH (b:Q) RETURN b", "UNION"),
        ("MATCH (a:P) UNWIND [1, 2] AS x RETURN x", "UNWIND"),
        ("MATCH (a:P)-->(b), (a)-->(c) RETURN c", "several paths"),
        ("MATCH (a:P), (b:Q) RETURN b", "several paths"),
        // Writes hit the same wall.
        ("MATCH (a:P) MATCH (b:Q) SET b.x = 1", "second MATCH"),
        ("MATCH (a:P) WITH a SET a.x = 1", "WITH"),
    ];
    for (q, want) in cases {
        let m = unsupported(q);
        assert!(m.contains(want), "`{q}`: {m}");
    }
}

#[test]
fn a_relationship_variable_binds_the_hops_edge() {
    // A relationship is addressed by *which hop it is*, so every term about
    // `r` reads hop 0's edge out of the trail the row already carries — the
    // filter lands after the expansion that walked it.
    assert_eq!(
        plan(r#"MATCH (a:P)-[r:R]->(b) WHERE r.role = "field" RETURN b"#),
        LogicalPlan {
            source: Source::ScanLabel("P".into()),
            steps: vec![
                Step::Expand {
                    dir: Dir::Out,
                    edge_type: Some("R".into()),
                },
                Step::Filter(at_edge(0, ep("role")).eq("field")),
            ],
            project: None,
        }
    );

    // `type()` and `direction()` are the two facts a relationship has that are
    // not properties of it. An untyped hop is where `type(r)` earns its keep.
    assert_eq!(
        plan("MATCH (a:P)-[r]->(b) WHERE type(r) = 'CALLS' RETURN b"),
        LogicalPlan {
            source: Source::ScanLabel("P".into()),
            steps: vec![
                Step::Expand {
                    dir: Dir::Out,
                    edge_type: None,
                },
                Step::Filter(at_edge(0, edge_type()).eq("CALLS")),
            ],
            project: None,
        }
    );
    assert_eq!(
        plan("MATCH (a:P)-[r]-(b) WHERE direction(r) = 'IN' RETURN b"),
        LogicalPlan {
            source: Source::ScanLabel("P".into()),
            steps: vec![
                Step::Expand {
                    dir: Dir::Both,
                    edge_type: None,
                },
                Step::Filter(at_edge(0, edge_dir()).eq("IN")),
            ],
            project: None,
        }
    );

    // The second hop's edge is hop 1, whichever end the pattern reads from.
    assert_eq!(
        plan("MATCH (a:P)-[:R]->(b)<-[r:S]-(c) WHERE r.w > 1 RETURN c")
            .steps
            .last()
            .unwrap(),
        &Step::Filter(at_edge(1, ep("w")).gt(1))
    );

    // Projecting its values needs no node variable in the RETURN at all.
    assert!(parse("MATCH (a:P)-[r:R]->(b) RETURN r.w AS w, type(r) AS t").is_ok());
    // And the anonymous form still parses, unchanged.
    assert!(parse("MATCH (a:P)-[:R]->(b) RETURN b").is_ok());
}

#[test]
fn a_relationship_variable_is_refused_where_it_could_not_name_one_edge() {
    let cases = [
        // A variable-length hop walks several edges, so there is no single
        // edge for the name to mean.
        (
            "MATCH (a:P)<-[r:R*1..2]-(b) RETURN b",
            "variable-length hop",
        ),
        // Reused, it would have to be two hops at once.
        ("MATCH (a:P)-[r:R]->(b)-[r:S]->(c) RETURN c", "bound twice"),
        // Shared with a node, it would be ambiguous which one a term reads.
        ("MATCH (r:P)-[r:R]->(b) RETURN b", "already names a node"),
        // A label and an external key are node properties; a relationship has
        // neither.
        ("MATCH (a:P)-[r:R]->(b) WHERE r:Q RETURN b", "relationship"),
        (
            "MATCH (a:P)-[r:R]->(b) WHERE key(r) = 'x' RETURN b",
            "relationship",
        ),
        // And the two edge functions want a relationship, not a node.
        (
            "MATCH (a:P)-[r:R]->(b) WHERE type(a) = 'R' RETURN b",
            "isn't a relationship variable",
        ),
    ];
    for (q, want) in cases {
        let m = unsupported(q);
        assert!(m.contains(want), "`{q}`: {m}");
    }
}

#[test]
fn returning_a_relationship_projects_it_as_a_column() {
    // A relationship is a value, not a row, so `RETURN r` is a projection of
    // one column named after the variable — not node records.
    let p = plan("MATCH (a:P)-[r:R]->(b) RETURN r");
    assert_eq!(
        p.project,
        Some(Projection {
            items: vec![ProjItem::value("r", at_edge(0, edge_value()))],
            distinct: false,
            order_by: vec![],
            skip: None,
            limit: None,
        })
    );

    // It mixes with its own values and with folds over them, which a node
    // variable cannot do.
    assert!(parse("MATCH (a:P)-[r:R]->(b) RETURN r, r._confidence").is_ok());
    assert!(parse("MATCH (a:P)-[r:R]->(b) RETURN type(r) AS t, count(*) AS n").is_ok());
    // DISTINCT and ORDER BY work over it: a map has a total order.
    assert!(parse("MATCH (a:P)-[r:R]->(b) RETURN DISTINCT r").is_ok());

    // A node and a relationship together is still the refused mix: one is a
    // row, the other a value.
    let said = unsupported("MATCH (a:P)-[r:R]->(b) RETURN b, r");
    assert!(said.contains("isn't a value"), "{said}");
}

#[test]
fn inline_properties_in_a_match_pattern_point_at_where() {
    let m = unsupported(r#"MATCH (n:P {name: "x"}) RETURN n"#);
    assert!(m.contains("WHERE n.name"), "{m}");
    let m = unsupported(r#"MATCH (a:P)-[:R]->(:Q {k: 1}) RETURN a"#);
    assert!(m.contains("WHERE"), "{m}");
    // In a CREATE the same map is a value, as before.
    assert!(matches!(
        parse_statement(r#"CREATE (n:P {name: "x"})"#),
        Ok(Statement::Write(_))
    ));
}

#[test]
fn list_and_map_literals_outside_in_are_refused() {
    let m = unsupported("MATCH (n:P) RETURN [1, 2]");
    assert!(m.contains("list literal"), "{m}");
    let m = unsupported(r#"MATCH (n:P) WHERE n.tags = ["a"] RETURN n"#);
    assert!(m.contains("list literal"), "{m}");
    let m = unsupported("MATCH (n:P) WHERE n.x = {a: 1} RETURN n");
    assert!(m.contains("map literal"), "{m}");
    // The supported positions are untouched.
    assert!(parse(r#"MATCH (n:P) WHERE n.x IN ["a", "b"] RETURN n"#).is_ok());
    assert!(parse("MATCH (n:P) WHERE similarity(n.emb, [1.0, 0.0]) > 0.5 RETURN n").is_ok());
}

#[test]
fn modulo_and_power_are_refused_by_name() {
    let m = unsupported("MATCH (n:P) WHERE n.x % 2 = 0 RETURN n");
    assert!(m.contains("`%`"), "{m}");
    let m = unsupported("MATCH (n:P) RETURN n.x ^ 2");
    assert!(m.contains("`^`"), "{m}");
    let m = unsupported("MATCH (n:P) RETURN n ORDER BY n.x % 3");
    assert!(m.contains("`%`"), "{m}");
    // Inside an aggregate's argument too: the hard failure is the answer, not
    // `count` read as a variable with `(n.x % 2)` left over as trailing input.
    let m = unsupported("MATCH (n:P) RETURN count(n.x % 2)");
    assert!(m.contains("`%`"), "{m}");
    let deep = format!(
        "MATCH (n:P) RETURN sum({}n.x{})",
        "(".repeat(10_000),
        ")".repeat(10_000)
    );
    let said = err(&deep).to_string();
    assert!(said.contains("nested deeper than"), "{said}");
}

// ---- lexical surface: aggregates in ORDER BY, escapes, identifiers, depth --

#[test]
fn order_by_an_aggregate_finds_the_column_that_folds_the_same_way() {
    // Unaliased and spelled the same, aliased, and spelled in another case:
    // each names the count column.
    for query in [
        "MATCH (a:Author)-[:WROTE]->(p:Paper) RETURN a.name, count(*) ORDER BY count(*) DESC",
        "MATCH (a:Author)-[:WROTE]->(p:Paper) RETURN a.name, count(*) AS n ORDER BY count(*) DESC",
        "MATCH (a:Author)-[:WROTE]->(p:Paper) RETURN a.name, COUNT(*) AS n ORDER BY count(*) DESC",
        "MATCH (a:Author)-[:WROTE]->(p:Paper) RETURN a.name, count(*) AS n ORDER BY COUNT(*) DESC",
    ] {
        let proj = plan(query).project.expect("projected");
        assert_eq!(
            proj.items[1],
            ProjItem::agg(proj.items[1].name.clone(), Agg::count())
        );
        assert_eq!(
            proj.order_by,
            vec![TupleSortKey {
                column: 1,
                descending: true,
            }],
            "{query}"
        );
    }
    // A fold with an argument, and DISTINCT, must match exactly.
    let proj = plan(
        "MATCH (a:Author)-[:WROTE]->(p:Paper) RETURN a.name, sum(p.year) AS s, \
         collect(DISTINCT p.year) AS ys ORDER BY collect(DISTINCT p.year), sum(p.year) DESC",
    )
    .project
    .expect("projected");
    assert_eq!(
        proj.order_by,
        vec![
            TupleSortKey {
                column: 2,
                descending: false,
            },
            TupleSortKey {
                column: 1,
                descending: true,
            },
        ]
    );
    // An aggregate the query did not return is not a column.
    let said = err("MATCH (n:Paper) RETURN n.year AS y ORDER BY count(*)").to_string();
    assert!(said.contains("must name a returned column: y"), "{said}");
    // Over node rows there are no columns to fold.
    let said = err("MATCH (n:Paper) RETURN n ORDER BY count(*)").to_string();
    assert!(
        said.contains("aggregate") && said.contains("nodes"),
        "{said}"
    );
}

#[test]
fn function_names_are_case_insensitive_like_keywords() {
    assert_eq!(
        plan("MATCH (n:Fn) RETURN COUNT(*) AS c")
            .project
            .unwrap()
            .items,
        vec![ProjItem::agg("c", Agg::count())]
    );
    assert_eq!(
        plan(r#"SEARCH (d:Doc) ON body MATCHING "rust" RETURN d ORDER BY Score() DESC"#).steps,
        vec![Step::Sort(vec![SortKey {
            expr: score(),
            descending: true,
        }])]
    );
    assert!(
        plan("MATCH (a)-[:R*1..3]->(b) WHERE HOPS() > 1 RETURN b")
            .steps
            .contains(&Step::Filter(hops().gt(1)))
    );
    assert_eq!(
        plan(r#"MATCH (n) WHERE KEY(n) = "k" RETURN n"#).source,
        Source::SeekKeys(vec!["k".into()])
    );
}

#[test]
fn string_escapes_in_both_quote_styles() {
    let cases: [(&str, &str); 7] = [
        (r#""a\"b""#, "a\"b"),
        (r#"'a\'b'"#, "a'b"),
        (r#""a\\b""#, "a\\b"),
        (r#""a\nb\tc""#, "a\nb\tc"),
        (r#""été""#, "été"),
        (r#"'say \"hi\"'"#, "say \"hi\""),
        (r#""it\'s""#, "it's"),
    ];
    for (literal, want) in cases {
        assert_eq!(
            plan(&format!("MATCH (n) WHERE n.s = {literal} RETURN n")).steps,
            vec![Step::Filter(p("s").eq(want))],
            "{literal}"
        );
    }
    // An unknown escape, a short `\u`, and an unterminated string are syntax
    // errors — never a silently different string.
    for bad in [r#""a\qb""#, r#""\u12""#, r#""abc\""#] {
        assert!(
            matches!(
                err(&format!("MATCH (n) WHERE n.s = {bad} RETURN n")),
                ParseError::Syntax(_)
            ),
            "{bad}"
        );
    }
}

#[test]
fn an_escaped_quote_cannot_break_out_of_a_literal() {
    // The audit's injection: the value `x" OR 1 = 1` — quote escaped — must be
    // compared whole, not end the string and add a predicate.
    let value = r#"x\" OR 1 = 1"#;
    assert_eq!(
        plan(&format!(r#"MATCH (n) WHERE key(n) = "{value}" RETURN n"#)).source,
        Source::SeekKeys(vec!["x\" OR 1 = 1".into()])
    );
    assert_eq!(
        plan(&format!(r#"MATCH (n) WHERE n.s = "{value}" RETURN n"#)).steps,
        vec![Step::Filter(p("s").eq("x\" OR 1 = 1"))]
    );
}

#[test]
fn identifiers_may_be_non_ascii_or_backticked() {
    assert_eq!(
        plan("MATCH (n:人物) WHERE n.名字 = \"李\" RETURN n"),
        LogicalPlan {
            source: Source::ScanLabel("人物".into()),
            steps: vec![Step::Filter(p("名字").eq("李"))],
            project: None,
        }
    );
    assert_eq!(
        plan("MATCH (café:Städte) RETURN café").source,
        Source::ScanLabel("Städte".into())
    );
    // Backticks spell what a plain identifier can't: a keyword, a space, a dash.
    assert_eq!(
        plan("MATCH (n:`order`) WHERE n.`first name` = \"a\" RETURN n"),
        LogicalPlan {
            source: Source::ScanLabel("order".into()),
            steps: vec![Step::Filter(p("first name").eq("a"))],
            project: None,
        }
    );
    assert_eq!(
        plan("MATCH (a)-[:`has-part`]->(b) RETURN b").steps[0],
        Step::Expand {
            dir: Dir::Out,
            edge_type: Some("has-part".into()),
        }
    );
    // Empty backticks name nothing.
    assert!(matches!(
        err("MATCH (n:``) RETURN n"),
        ParseError::Syntax(_)
    ));
}

#[test]
fn floats_take_an_exponent() {
    for (text, want) in [("1e3", 1e3), ("2.5E-3", 2.5e-3), ("7e+2", 7e2)] {
        assert_eq!(
            plan(&format!("MATCH (n) WHERE n.x > {text} RETURN n")).steps,
            vec![Step::Filter(p("x").gt(lit(want)))],
            "{text}"
        );
    }
    // A bare run of digits is still an int, and one past i64 is refused.
    assert_eq!(
        plan("MATCH (n) WHERE n.x > 1000 RETURN n").steps,
        vec![Step::Filter(p("x").gt(1000))]
    );
    assert!(matches!(
        err("MATCH (n) WHERE n.x > 99999999999999999999 RETURN n"),
        ParseError::Syntax(_)
    ));
}

#[test]
fn deep_nesting_is_a_parse_error_not_a_stack_overflow() {
    // Parentheses, NOT chains and unary minus each recurse; ten thousand
    // levels of any must fail cleanly. Well within the bound they parse.
    let deep = |open: &str, close: &str, n: usize| {
        format!(
            "MATCH (n) WHERE {}n.x = 1{} RETURN n",
            open.repeat(n),
            close.repeat(n)
        )
    };
    for (open, close) in [("(", ")"), ("NOT ", ""), ("-", "")] {
        let said = err(&deep(open, close, 10_000)).to_string();
        assert!(said.contains("nested deeper than"), "{open}: {said}");
        plan(&deep(open, close, 60));
    }
    // A failed deep query leaves the next one unaffected.
    plan("MATCH (n) WHERE ((n.x = 1)) RETURN n");
}

#[test]
fn long_operator_chains_are_a_parse_error_not_a_stack_overflow() {
    // The chains fold iteratively, so the parser would take a hundred
    // thousand terms and hand back a tree that deep for the compiler and
    // the drop glue to overflow on. Run on a 2 MiB stack — the thread the
    // web and MCP handlers use — so an overflow would show here as it would
    // in `drsg serve`.
    let on_small_stack = |f: fn()| {
        std::thread::Builder::new()
            .stack_size(2 << 20)
            .spawn(f)
            .expect("spawn")
            .join()
            .expect("no overflow");
    };
    on_small_stack(|| {
        for (term, glue) in [
            ("1 = 1", " AND "),
            ("1 = 1", " OR "),
            ("n.x", " + "),
            ("n.x", " * "),
        ] {
            let chain = |n: usize| vec![term; n].join(glue);
            for query in [
                format!("MATCH (n) WHERE {} RETURN n", chain(100_000)),
                format!("MATCH (n) RETURN {}", chain(100_000)),
                format!("MATCH (n) RETURN n ORDER BY {}", chain(100_000)),
            ] {
                let said = err(&query).to_string();
                assert!(said.contains("nested deeper than"), "{glue}: {said}");
            }
            // A chain well inside the budget still parses, as do chains
            // nested in each other within it.
            plan(&format!("MATCH (n) WHERE {} RETURN n", chain(40)));
        }
        plan(&format!(
            "MATCH (n) WHERE ({}) AND ({}) RETURN n",
            vec!["n.x = 1"; 30].join(" OR "),
            vec!["n.y = 1"; 30].join(" OR ")
        ));
        // A write's WHERE too: the write reading parses and drops it first.
        let said = err(&format!(
            "MATCH (n) WHERE {} SET n.y = 1",
            vec!["1 = 1"; 100_000].join(" AND ")
        ))
        .to_string();
        assert!(said.contains("nested deeper than"), "{said}");
    });
    // `IN [...]` is a flat list to the parser; the compiler's expansion of it
    // must not become the deep chain the grammar refuses.
    on_small_stack(|| {
        let items = (0..100_000).map(|i| i.to_string()).collect::<Vec<_>>();
        let p = plan(&format!(
            "MATCH (n) WHERE n.x IN [{}] RETURN n",
            items.join(", ")
        ));
        assert_eq!(p.steps.len(), 1);
        let p = plan(&format!(
            "MATCH (n) WHERE NOT n.x IN [{}] RETURN n",
            items.join(", ")
        ));
        assert_eq!(p.steps.len(), 1);
        drop(p);
    });
}

#[test]
fn algorithm_arguments_keep_property_case_and_refuse_oversized_counts() {
    assert_eq!(
        plan(
            r#"CALL shortest_path(from: "a", to: "b", dir: "BOTH", weight: "Cost") ON (n) RETURN n"#
        )
        .source,
        Source::Algo {
            label: None,
            algo: Algo::ShortestPath {
                from: NodeRef::Key("a".into()),
                to: NodeRef::Key("b".into()),
                dir: Dir::Both,
                weight: Some("Cost".into()),
            },
        }
    );
    for q in [
        "CALL pagerank(iterations: 4294967296) ON (n) RETURN n",
        "CALL louvain(max_levels: 4294967296) ON (n) RETURN n",
    ] {
        let said = err(q).to_string();
        assert!(said.contains("at most 4294967295"), "{q}: {said}");
    }
}
