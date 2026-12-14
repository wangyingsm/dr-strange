//! `runs` over the Claude Code fixture.

use std::path::PathBuf;

use dr_strange_core::Database;
use dr_strange_replay::claude_code;
use dr_strange_replay::fold::{Import, Mode, RunsPlane, Source, fold};
use dr_strange_replay::runs::{Listing, runs};

fn imported() -> Database {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude-code");
    let export = claude_code::read(&dir, &claude_code::noise().unwrap()).unwrap();
    let db = Database::in_memory().unwrap();
    fold(
        &db,
        &RunsPlane::of("fixture"),
        &Import::plain(Source::CLAUDE_CODE, &export),
        Mode::Apply,
    )
    .unwrap();
    db
}

fn listing(db: &Database, task: Option<&str>) -> String {
    let plane = RunsPlane::named("fixture").open(db).unwrap();
    runs(
        &plane,
        &Listing {
            task,
            ..Listing::default()
        },
    )
    .unwrap()
}

#[test]
fn a_task_counts_its_runs_environments_and_endings() {
    let out = listing(&imported(), None);
    assert!(
        out.starts_with("`fixture_runs`: 3 run(s) of 1 task(s)\n"),
        "{out}"
    );
    assert!(
        out.contains(" · 3 run(s), 2 environment(s), 3 ending(s)\n"),
        "{out}"
    );
    assert!(out.contains("next: `diverge <task key>`"), "{out}");
}

#[test]
fn every_run_is_listed_oldest_first_with_its_calls_and_tokens() {
    let out = listing(&imported(), None);
    let lines: Vec<&str> = out.lines().filter(|l| l.starts_with("  run:")).collect();
    assert_eq!(lines.len(), 3, "{out}");
    let started = |l: &str| l.split(' ').nth(4).unwrap().to_string();
    assert!(started(lines[0]) <= started(lines[1]) && started(lines[1]) <= started(lines[2]));
    assert!(
        lines
            .iter()
            .all(|l| l.contains("claude-code") && l.contains("6 call(s)")),
        "{out}"
    );
    assert!(
        lines.iter().all(|l| l.contains("claude-haiku-5-5")),
        "{out}"
    );
}

#[test]
fn a_task_filter_keeps_only_tasks_that_match() {
    let db = imported();
    let all = listing(&db, None);
    let key = all.lines().find(|l| l.starts_with("task:")).unwrap();
    let key = key.split(' ').next().unwrap();
    assert!(listing(&db, Some(key)).contains("3 run(s) of 1 task(s)"));
    let none = listing(&db, Some("no such task"));
    assert!(
        none.starts_with("`fixture_runs` · tasks matching `no such task`: 0 run(s) of 0 task(s)"),
        "{none}"
    );
}

#[test]
fn a_runs_plane_is_named_either_way_and_a_missing_one_says_how_to_fill_it() {
    assert_eq!(RunsPlane::named("x").as_str(), "x_runs");
    assert_eq!(RunsPlane::named("x_runs").as_str(), "x_runs");
    let db = Database::in_memory().unwrap();
    let err = RunsPlane::named("x").open(&db).unwrap_err().to_string();
    assert!(
        err.contains("`x_runs`") && err.contains("drsg replay import"),
        "{err}"
    );
}
