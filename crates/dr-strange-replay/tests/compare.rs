//! Comparing the Claude Code fixture's runs, split by when they started.

use std::path::PathBuf;

use dr_strange_core::{Database, Dir, PropDesc, PropValue};
use dr_strange_replay::checks::{Checks, check};
use dr_strange_replay::claude_code;
use dr_strange_replay::compare::{Selector, compare};
use dr_strange_replay::config::CheckRule;
use dr_strange_replay::fold::{Import, Mode, NEXT, RunsPlane, Source, fold};

/// Starts after the first run and before the second.
const SPLIT: &str = "2026-12-08T18:45:30";

/// The fixture folded, with `rules` checked on every run when given.
fn imported(rules: &[CheckRule]) -> Database {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude-code");
    let export = claude_code::read(&dir, &claude_code::noise().unwrap()).unwrap();
    let db = Database::in_memory().unwrap();
    let plane = RunsPlane::of("fixture");
    fold(
        &db,
        &plane,
        &Import::plain(Source::CLAUDE_CODE, &export),
        Mode::Apply,
    )
    .unwrap();
    if !rules.is_empty() {
        check(&db, &plane, &Checks::new(rules).unwrap(), Mode::Apply).unwrap();
    }
    db
}

fn matches(name: &str, pattern: &str) -> CheckRule {
    CheckRule {
        name: name.into(),
        final_matches: Some(pattern.into()),
        grounded_numbers: false,
    }
}

fn report(db: &Database, a: &str, b: &str, task: Option<&str>) -> String {
    let plane = db.plane("fixture_runs").unwrap();
    compare(
        &plane,
        &Selector::parse(a).unwrap(),
        &Selector::parse(b).unwrap(),
        task,
    )
    .unwrap()
}

#[test]
fn two_sides_split_by_time_are_compared_check_by_check_and_step_by_step() {
    let db = imported(&[matches("south", "(?i)south"), matches("dollar", r"\$")]);
    let out = report(
        &db,
        &format!("until={SPLIT}"),
        &format!("since={SPLIT}"),
        Some("revenue"),
    );
    assert!(
        out.contains("A: until=2026-12-08T18:45:30 · 1 run(s)"),
        "{out}"
    );
    assert!(
        out.contains("B: since=2026-12-08T18:45:30 · 2 run(s)"),
        "{out}"
    );
    assert!(
        out.contains("south  A 1/1 100%  B 2/2 100%  p=1.000  undecided: the rates are equal"),
        "{out}"
    );
    assert!(
        out.contains("dollar  A 1/1 100%  B 1/2 50%  p=1.000  undecided: about"),
        "{out}"
    );
    assert!(out.contains("trajectories: 3 distinct"), "{out}");
    assert!(
        out.contains(
            "model calls  A 6.0  B 6.0  B − A +0.0  undecided: an interval needs 5 runs a side"
        ),
        "{out}"
    );
    assert_eq!(out.matches("differs at step").count(), 3, "{out}");
    assert!(
        !out.contains(" decided"),
        "three runs decide nothing: {out}"
    );
}

#[test]
fn the_first_fork_shows_what_changed_and_what_each_branch_led_to() {
    let db = imported(&[matches("south", "(?i)south"), matches("dollar", r"\$")]);
    let out = report(
        &db,
        &format!("until={SPLIT}"),
        &format!("since={SPLIT}"),
        None,
    );
    assert!(
        out.contains("then 2 branches at the environment, leading to different outcomes:"),
        "{out}"
    );
    assert!(out.contains("its own definition of Artifact ("), "{out}");
    assert!(out.contains("→ ≠ dollar 1/2 50% · south 2/2 100%"), "{out}");
    assert!(
        out.contains("→ ≠ dollar 1/1 100% · south 1/1 100%"),
        "{out}"
    );
    let forks = out.find("first forks").unwrap();
    assert!(
        forks < out.find("trajectories:").unwrap(),
        "the forks come before the trajectories: {out}"
    );

    let alone = report(
        &db,
        &format!("until={SPLIT}"),
        &format!("until={SPLIT}"),
        None,
    );
    assert!(
        alone.contains("none: no task's runs on both sides differ"),
        "{alone}"
    );
}

#[test]
fn unchecked_runs_say_how_to_check_them_and_an_empty_side_compares_nothing() {
    let db = imported(&[]);
    let out = report(&db, "", "", None);
    assert!(out.contains("A: every run · 3 run(s)"), "{out}");
    assert!(out.contains("3 run(s) are on both sides"), "{out}");
    assert!(out.contains("replay check --apply"), "{out}");
    let none = report(&db, "model=other", "", None);
    assert!(none.contains("one side has no runs"), "{none}");
}

/// Answers PASS to every prompt.
struct Passes;

impl dr_strange_replay::judge::Model for Passes {
    fn name(&self) -> String {
        "passes".into()
    }

    fn ask(&self, _system: &str, _user: &str) -> Result<String, String> {
        Ok("PASS".into())
    }
}

fn judged(db: &Database, min_runs: usize) {
    use dr_strange_replay::config::JudgeRule;
    use dr_strange_replay::judge::{Judges, Model, judge};
    let rules = [JudgeRule {
        name: "right".into(),
        rubric: "Names the region.".into(),
        against: Some("south".into()),
        min_runs,
        ..JudgeRule::default()
    }];
    let judges = Judges::new(&rules, &[matches("south", "(?i)south")]).unwrap();
    let models: ahash::AHashMap<String, Box<dyn Model>> =
        ahash::AHashMap::from_iter([("right".to_string(), Box::new(Passes) as Box<dyn Model>)]);
    judge(db, &RunsPlane::of("fixture"), &judges, &models, Mode::Apply).unwrap();
}

#[test]
fn a_judge_is_compared_only_once_it_is_calibrated() {
    let db = imported(&[matches("south", "(?i)south")]);
    judged(&db, 20);
    let out = report(&db, "", "", None);
    assert!(!out.contains("right (judge)  A"), "{out}");
    assert!(
        out.contains(
            "right (judge) not used: uncalibrated against south: agreed on 3/3 runs, κ n/a"
        ),
        "{out}"
    );
}

#[test]
fn a_calibrated_judge_is_compared_like_a_check() {
    use dr_strange_core::{PropDesc, PropValue};
    let db = imported(&[matches("south", "(?i)south")]);
    judged(&db, 1);
    let plane = db.plane("fixture_runs").unwrap();
    plane
        .update_properties(|p| {
            p.insert(
                "judges".into(),
                PropDesc::new(PropValue::Str(
                    r#"{"right":{"against":"south","runs":3,"agreed":3,"kappa":1.0,"flip_rate":null,"calibrated":true}}"#.into(),
                )),
            );
        })
        .unwrap();
    let out = report(&db, "", "", None);
    assert!(
        out.contains("right (judge)  A 3/3 100%  B 3/3 100%"),
        "{out}"
    );
    assert!(!out.contains("not used"), "{out}");
}

#[test]
fn a_task_that_matches_nothing_says_so() {
    let db = imported(&[]);
    let out = report(&db, "", "", Some("no such task"));
    assert!(out.contains("no task matches"), "{out}");
}

/// Two commits sharing a sha prefix, `main` at the later one.
fn history(db: &Database) {
    use dr_strange_core::{PropDesc, PropValue, Properties};
    let props = |pairs: Vec<(&str, PropValue)>| {
        let mut out = Properties::new();
        for (k, v) in pairs {
            out.insert(k.into(), PropDesc::new(v));
        }
        out
    };
    let s = |v: &str| PropValue::Str(v.into());
    let plane = db.create_plane("fixture_git", Properties::new()).unwrap();
    let mut txn = plane.write().unwrap();
    let mut ids = Vec::new();
    for (sha, ts) in [(ROOT, 1000), (TOP, 2000)] {
        let node = props(vec![
            ("sha", s(sha)),
            ("summary", s("c")),
            ("author_name", s("Ada")),
            ("committed_at", s("2026-08-01T10:00:00+00:00")),
            ("committed_ts", PropValue::Int(ts)),
            ("reachable", PropValue::Bool(true)),
        ]);
        ids.push(
            txn.create_node_with_key(&format!("commit:{sha}"), &["Commit"], node)
                .unwrap(),
        );
    }
    txn.create_edge(
        ids[1],
        ids[0],
        "PARENT",
        props(vec![("order", PropValue::Int(1))]),
    )
    .unwrap();
    let branch = props(vec![
        ("name", s("main")),
        ("ref", s("refs/heads/main")),
        ("is_head", PropValue::Bool(true)),
        ("remote", PropValue::Bool(false)),
        ("tip", s(TOP)),
    ]);
    txn.create_node_with_key("branch:main", &["Branch"], branch)
        .unwrap();
    txn.commit().unwrap();
}

const ROOT: &str = "abcd100000000000000000000000000000000000";
const TOP: &str = "abcd200000000000000000000000000000000000";

#[test]
fn a_rev_side_is_resolved_through_the_history_beside_the_runs() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude-code");
    let export = claude_code::read(&dir, &claude_code::noise().unwrap()).unwrap();
    let db = Database::in_memory().unwrap();
    let plane = RunsPlane::of("fixture");
    history(&db);
    let import = Import {
        rev: Some(TOP),
        ..Import::plain(Source::CLAUDE_CODE, &export)
    };
    fold(&db, &plane, &import, Mode::Apply).unwrap();
    let side = |written: &str| Selector::parse(written).unwrap().resolved(&db, &plane);
    let (now, before) = (side("rev=main").unwrap(), side("rev=main~1").unwrap());
    let out = compare(&plane.open(&db).unwrap(), &before, &now, None).unwrap();
    assert!(out.contains("A: rev=main~1 · 0 run(s)"), "{out}");
    assert!(out.contains("B: rev=main · 3 run(s)"), "{out}");
    let listed =
        dr_strange_replay::runs::runs(&plane.open(&db).unwrap(), &Default::default()).unwrap();
    assert!(listed.contains("@ abcd20000000"), "{listed}");
    let (built_on, dirty) = (side("base=main").unwrap(), side("dirty=true").unwrap());
    let out = compare(&plane.open(&db).unwrap(), &dirty, &built_on, None).unwrap();
    assert!(out.contains("A: dirty=true · 0 run(s)"), "{out}");
    assert!(out.contains("B: base=main · 3 run(s)"), "{out}");
    let err = Selector::parse("dirty=maybe").unwrap_err().to_string();
    assert!(err.contains("dirty=true"), "{err}");

    let err = side("rev=abcd").unwrap_err().to_string();
    assert!(err.contains("fits 2 commits"), "{err}");
    let err = side("rev=nowhere").unwrap_err().to_string();
    assert!(err.contains("fixture_git"), "{err}");
    assert!(
        side("rev=abcd9").is_ok(),
        "a sha the history lacks is matched as written"
    );
}

#[test]
fn a_replayed_run_is_left_out_and_counted_until_a_side_selects_it() {
    let db = imported(&[matches("south", "(?i)south")]);
    let plane = db.plane("fixture_runs").unwrap();
    let mut runs = plane.query().scan_label("Run").nodes().unwrap();
    runs.sort_by_key(|r| r.external_key.clone());
    let mut txn = plane.write().unwrap();
    txn.set_prop(
        runs[0].id,
        "served",
        PropDesc::new(PropValue::Str("replay".into())),
    )
    .unwrap();
    txn.commit().unwrap();

    let out = report(&db, "", "", None);
    assert!(
        out.contains("A: every run · 2 run(s), 1 replayed run(s) left out"),
        "{out}"
    );
    assert!(out.contains("`served=replay` selects them"), "{out}");
    let out = report(&db, "served=replay", "served=live", None);
    assert!(out.contains("A: served=replay · 1 run(s)\n"), "{out}");
    assert!(out.contains("B: served=live · 2 run(s)\n"), "{out}");
    assert!(!out.contains("left out"), "{out}");
    let err = Selector::parse("served=copy").unwrap_err().to_string();
    assert!(err.contains("`served=live` or `served=replay`"), "{err}");
}

#[test]
fn a_parameter_side_keeps_the_runs_every_answer_of_which_was_asked_with_it() {
    let db = imported(&[matches("south", "(?i)south")]);
    let plane = db.plane("fixture_runs").unwrap();
    let mut runs = plane.query().scan_label("Run").nodes().unwrap();
    runs.sort_by_key(|r| r.external_key.clone());
    let asked = [
        (
            runs[0].external_key.clone().unwrap(),
            r#"{"thinking":{"type":"disabled"}}"#,
        ),
        (
            runs[1].external_key.clone().unwrap(),
            r#"{"thinking":{"type":"enabled"}}"#,
        ),
    ];
    let mut txn = plane.write().unwrap();
    for node in plane.query().scan_label("Msg").nodes().unwrap() {
        for n in plane.neighbors(node.id, Dir::In, Some(NEXT)).unwrap() {
            let edge = plane.edge(n.edge).unwrap().unwrap();
            let Some(PropValue::Str(run)) = edge.properties.get("run").map(|p| &p.value) else {
                continue;
            };
            if let Some((_, params)) = asked.iter().find(|(key, _)| key == run) {
                let params = PropDesc::new(PropValue::Str((*params).into()));
                txn.set_edge_prop(n.edge, "params", params).unwrap();
            }
        }
    }
    txn.commit().unwrap();

    let out = report(
        &db,
        "@thinking.type=disabled",
        "@thinking.type=enabled",
        None,
    );
    assert!(
        out.contains("A: @thinking.type=disabled · 1 run(s)\n"),
        "{out}"
    );
    assert!(
        out.contains("B: @thinking.type=enabled · 1 run(s)\n"),
        "{out}"
    );
    let json = report(&db, r#"@thinking={"type":"enabled"}"#, "", None);
    assert!(
        json.contains("· 1 run(s)\n"),
        "a value read as JSON: {json}"
    );
    let none = report(&db, "@reasoning_effort=low", "", None);
    assert!(
        none.contains("@reasoning_effort=low · 0 run(s)"),
        "a run that kept none is not admitted: {none}"
    );
    let err = Selector::parse("@=x").unwrap_err().to_string();
    assert!(err.contains("not `path=value`"), "{err}");
}
