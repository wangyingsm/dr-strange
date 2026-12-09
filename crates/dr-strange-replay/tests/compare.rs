//! Comparing the Claude Code fixture's runs, split by when they started.

use std::path::PathBuf;

use dr_strange_core::Database;
use dr_strange_replay::checks::{Checks, check};
use dr_strange_replay::claude_code;
use dr_strange_replay::compare::{Selector, compare};
use dr_strange_replay::config::CheckRule;
use dr_strange_replay::fold::{Import, Mode, RunsPlane, Source, fold};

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
fn unchecked_runs_say_how_to_check_them_and_an_empty_side_compares_nothing() {
    let db = imported(&[]);
    let out = report(&db, "", "", None);
    assert!(out.contains("A: every run · 3 run(s)"), "{out}");
    assert!(out.contains("3 run(s) are on both sides"), "{out}");
    assert!(out.contains("replay check --apply"), "{out}");
    let none = report(&db, "model=other", "", None);
    assert!(none.contains("one side has no runs"), "{none}");
}

#[test]
fn a_task_that_matches_nothing_says_so() {
    let db = imported(&[]);
    let out = report(&db, "", "", Some("no such task"));
    assert!(out.contains("no task matches"), "{out}");
}
