//! Folding the Claude Code fixture into a `_runs` plane.

use std::collections::BTreeMap;
use std::path::PathBuf;

use dr_strange_core::{Database, Dir, NodeRecord, PlaneHandle, PropValue};
use dr_strange_replay::claude_code::{self, Export};
use dr_strange_replay::config::ToolSignature;
use dr_strange_replay::fold::{ENDS, Folded, Import, Mode, NEXT, OF, RunsPlane, Source, fold};
use dr_strange_replay::sig::{ANSWER, Signatures};

fn export() -> Export {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude-code");
    claude_code::read(&dir, &claude_code::noise().unwrap()).unwrap()
}

fn folded(db: &Database, export: &Export) -> Folded {
    fold(
        db,
        &RunsPlane::of("fixture"),
        &Import::plain(Source::CLAUDE_CODE, export),
        Mode::Apply,
    )
    .unwrap()
}

fn plane(db: &Database) -> PlaneHandle<'_> {
    db.plane(RunsPlane::of("fixture").as_str()).unwrap()
}

fn prop<'a>(props: &'a dr_strange_core::Properties, key: &str) -> &'a PropValue {
    &props.get(key).unwrap_or_else(|| panic!("no `{key}`")).value
}

fn runs(plane: &PlaneHandle<'_>) -> Vec<NodeRecord> {
    plane.query().scan_label("Run").nodes().unwrap()
}

/// Hops a run walks: task to env, then every request message and every answer.
fn hops(export: &Export) -> u64 {
    export
        .threads
        .iter()
        .map(|t| {
            1 + t
                .exchanges
                .iter()
                .map(|e| e.request.messages.len() as u64 + 1)
                .sum::<u64>()
        })
        .sum()
}

#[test]
fn the_plane_is_named_after_its_code_plane_and_says_what_it_holds() {
    let db = Database::in_memory().unwrap();
    folded(&db, &export());
    assert_eq!(RunsPlane::of("fixture").as_str(), "fixture_runs");
    let props = plane(&db).properties().unwrap();
    assert_eq!(prop(&props, "kind"), &PropValue::Str("runs".into()));
}

#[test]
fn every_run_is_one_path_of_next_edges() {
    let db = Database::in_memory().unwrap();
    let export = export();
    let done = folded(&db, &export);
    assert_eq!((done.added, done.present), (3, 0));
    let c = plane(&db).counters().unwrap();
    assert_eq!(c.labels["Run"], 3);
    assert_eq!(c.edge_types[NEXT], hops(&export));
    assert_eq!((c.edge_types[OF], c.edge_types[ENDS]), (3, 3));
}

#[test]
fn runs_that_said_the_same_thing_share_its_nodes() {
    let db = Database::in_memory().unwrap();
    let export = export();
    folded(&db, &export);
    let c = plane(&db).counters().unwrap();
    // One prompt; the harness served one tool differently to the first run.
    assert_eq!((c.labels["Task"], c.labels["Env"]), (1, 2));
    let msg_hops = hops(&export) - 3;
    assert!(
        c.labels["Msg"] < msg_hops,
        "{} of {msg_hops}",
        c.labels["Msg"]
    );
}

#[test]
fn a_second_fold_of_the_same_export_writes_nothing() {
    let db = Database::in_memory().unwrap();
    let export = export();
    folded(&db, &export);
    let before = plane(&db).counters().unwrap();
    let again = folded(&db, &export);
    assert_eq!(
        again,
        Folded {
            mode: Mode::Apply,
            added: 0,
            present: 3,
            nodes: 0,
            edges: 0
        }
    );
    let after = plane(&db).counters().unwrap();
    assert_eq!((after.nodes, after.edges), (before.nodes, before.edges));
}

#[test]
fn a_preview_counts_what_an_apply_writes_and_creates_nothing() {
    let db = Database::in_memory().unwrap();
    let export = export();
    let runs = RunsPlane::of("fixture");
    let preview = fold(
        &db,
        &runs,
        &Import::plain(Source::CLAUDE_CODE, &export),
        Mode::Preview,
    )
    .unwrap();
    assert!(db.plane(runs.as_str()).is_err());
    let applied = folded(&db, &export);
    assert_eq!(
        (preview.added, preview.nodes, preview.edges),
        (applied.added, applied.nodes, applied.edges)
    );
    let again = fold(
        &db,
        &runs,
        &Import::plain(Source::CLAUDE_CODE, &export),
        Mode::Preview,
    )
    .unwrap();
    assert_eq!((again.added, again.present, again.nodes), (0, 3, 0));
}

#[test]
fn the_report_names_the_plane_every_skipped_call_and_a_dry_run() {
    let preview = Folded {
        mode: Mode::Preview,
        added: 2,
        present: 1,
        nodes: 40,
        edges: 44,
    };
    let skipped = [claude_code::Skipped {
        request_id: "req_x".into(),
        reason: "continues `m`, which this export does not hold".into(),
    }];
    let text = preview.render(&RunsPlane::of("fixture"), &skipped);
    assert!(
        text.starts_with(
            "2 run(s) added, 1 already present: 40 node(s), 44 edge(s) into `fixture_runs`\n"
        ),
        "{text}"
    );
    assert!(
        text.contains("1 call(s) skipped:\n  req_x: continues `m`"),
        "{text}"
    );
    assert!(text.ends_with("pass --apply to write\n"), "{text}");
    let applied = Folded {
        mode: Mode::Apply,
        ..preview
    };
    assert!(
        !applied
            .render(&RunsPlane::of("fixture"), &[])
            .contains("dry run")
    );
}

#[test]
fn the_hop_into_an_answer_carries_the_call_and_the_run_its_totals() {
    let db = Database::in_memory().unwrap();
    let export = export();
    folded(&db, &export);
    let plane = plane(&db);
    let thread = &export.threads[0];
    let run = runs(&plane)
        .into_iter()
        .find(|r| prop(&r.properties, "session") == &PropValue::Str(thread.session.clone()))
        .unwrap();
    assert_eq!(prop(&run.properties, "calls"), &PropValue::Int(6));
    let output: u64 = thread
        .exchanges
        .iter()
        .map(|e| e.response.usage.output)
        .sum();
    assert_eq!(
        prop(&run.properties, "output_tokens"),
        &PropValue::Int(output as i64)
    );

    let end = plane.neighbors(run.id, Dir::Out, Some(ENDS)).unwrap()[0].node;
    let into = plane.neighbors(end, Dir::In, Some(NEXT)).unwrap();
    let run_key = run.external_key.clone().unwrap();
    let hop = into
        .iter()
        .map(|n| plane.edge(n.edge).unwrap().unwrap())
        .find(|e| prop(&e.properties, "run") == &PropValue::Str(run_key.clone()))
        .unwrap();
    let last = thread.exchanges.last().unwrap();
    assert_eq!(
        prop(&hop.properties, "request_id"),
        &PropValue::Str(last.request_id.clone())
    );
    assert_eq!(
        prop(&hop.properties, "output_tokens"),
        &PropValue::Int(last.response.usage.output as i64)
    );
    assert_eq!(
        prop(&hop.properties, "source"),
        &PropValue::Str("claude-code".into())
    );
    let asked = last
        .request
        .model
        .clone()
        .expect("the fixture names a model");
    assert_eq!(
        prop(&hop.properties, "request_model"),
        &PropValue::Str(asked)
    );
}

/// The fixture read with one rule of the user's: every digit becomes `#`.
fn export_under_a_rule() -> Export {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude-code");
    let rule = dr_strange_replay::config::Rule {
        name: Some("digits".into()),
        pattern: r"\d".into(),
        with: "#".into(),
    };
    let noise = claude_code::noise().unwrap().with_rules(&[rule]).unwrap();
    claude_code::read(&dir, &noise).unwrap()
}

/// Every `NEXT` edge in the plane.
fn next_edges(plane: &PlaneHandle<'_>) -> Vec<dr_strange_core::EdgeRecord> {
    let mut out = Vec::new();
    for node in plane.query().scan_all().nodes().unwrap() {
        for n in plane.neighbors(node.id, Dir::Out, Some(NEXT)).unwrap() {
            out.push(plane.edge(n.edge).unwrap().unwrap());
        }
    }
    out
}

#[test]
fn a_run_names_the_rules_it_was_read_under_and_each_hop_the_ones_that_changed_it() {
    let db = Database::in_memory().unwrap();
    folded(&db, &export_under_a_rule());
    let plane = plane(&db);
    for run in runs(&plane) {
        let PropValue::Str(rules) = prop(&run.properties, "rules") else {
            panic!("{:?}", run.properties)
        };
        assert!(rules.starts_with("rules:"), "{rules}");
    }
    let hops = next_edges(&plane);
    let digits = PropValue::Str("digits".into());
    let marked = hops
        .iter()
        .filter(|e| e.properties.get("rules").map(|p| &p.value) == Some(&digits))
        .count();
    assert!(
        marked > 0 && marked < hops.len(),
        "{marked} of {}",
        hops.len()
    );
}

#[test]
fn without_rules_of_the_users_nothing_is_marked() {
    let db = Database::in_memory().unwrap();
    folded(&db, &export());
    let plane = plane(&db);
    assert!(
        runs(&plane)
            .iter()
            .all(|r| !r.properties.contains_key("rules"))
    );
    assert!(
        next_edges(&plane)
            .iter()
            .all(|e| !e.properties.contains_key("rules"))
    );
}

/// The `sig` on every hop into an answer, after folding under `signatures`.
fn sigs(signatures: &Signatures) -> (Vec<String>, PlaneCheck) {
    let db = Database::in_memory().unwrap();
    let export = export();
    let import = Import {
        source: Source::CLAUDE_CODE,
        export: &export,
        signatures,
        rev: None,
    };
    fold(&db, &RunsPlane::of("fixture"), &import, Mode::Apply).unwrap();
    let plane = plane(&db);
    let hops = next_edges(&plane);
    let answers: Vec<_> = hops
        .iter()
        .filter(|e| e.properties.contains_key("request_id"))
        .collect();
    let signed = answers
        .iter()
        .map(|e| match prop(&e.properties, "sig") {
            PropValue::Str(s) => s.clone(),
            other => panic!("{other:?}"),
        })
        .collect();
    let check = PlaneCheck {
        answers: answers.len(),
        unsigned_others: hops
            .iter()
            .filter(|e| !e.properties.contains_key("request_id"))
            .all(|e| !e.properties.contains_key("sig")),
        sig_rules: runs(&plane)
            .iter()
            .filter(|r| r.properties.contains_key("sig_rules"))
            .count(),
    };
    (signed, check)
}

/// What [`sigs`] saw besides the signatures.
struct PlaneCheck {
    answers: usize,
    unsigned_others: bool,
    sig_rules: usize,
}

#[test]
fn every_answer_is_signed_and_nothing_else_is() {
    let (signed, check) = sigs(&Signatures::none());
    assert_eq!(signed.len(), check.answers);
    assert!(check.unsigned_others);
    assert_eq!(check.sig_rules, 0);
    assert_eq!(
        signed.iter().filter(|s| *s == ANSWER).count(),
        3,
        "{signed:#?}"
    );
    assert!(signed.iter().any(|s| s.starts_with("Glob(")), "{signed:#?}");
}

#[test]
fn a_tools_signature_rules_reach_its_calls_and_are_named_on_the_run() {
    let mut rules = BTreeMap::new();
    rules.insert(
        "Bash".to_string(),
        ToolSignature {
            args: vec![],
            ignore: vec!["description".into()],
        },
    );
    let (signed, check) = sigs(&Signatures::new(rules));
    assert_eq!(check.sig_rules, 3);
    let bash: Vec<_> = signed.iter().filter(|s| s.starts_with("Bash(")).collect();
    assert!(!bash.is_empty());
    assert!(bash.iter().all(|s| !s.contains("description")), "{bash:#?}");
}
