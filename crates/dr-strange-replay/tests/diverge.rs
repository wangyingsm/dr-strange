//! `diverge` over the Claude Code fixture and edited copies of it.

use std::path::PathBuf;

use dr_strange_core::Database;
use dr_strange_replay::canon::Block;
use dr_strange_replay::claude_code::{self, Export};
use dr_strange_replay::diverge::{Quote, diverge};
use dr_strange_replay::fold::{Import, Mode, RunsPlane, Source, fold};

fn export() -> Export {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude-code");
    claude_code::read(&dir, &claude_code::noise().unwrap()).unwrap()
}

fn answer(export: &Export, task: &str) -> String {
    let db = Database::in_memory().unwrap();
    let plane = RunsPlane::of("fixture");
    fold(
        &db,
        &plane,
        &Import::plain(Source::CLAUDE_CODE, export),
        Mode::Apply,
    )
    .unwrap();
    diverge(&plane.open(&db).unwrap(), task, Quote::default()).unwrap()
}

/// The export with its first run's prompt rewritten, so that run is a task of its own.
fn two_tasks() -> Export {
    let mut export = export();
    let prompt = &mut export.threads[0].exchanges[0].request.messages[0].blocks;
    for block in prompt.iter_mut() {
        if let Block::Text(t) = block
            && !t.starts_with("<system-reminder>")
        {
            *t = "Summarise the data directory in one line.".to_string();
        }
    }
    export
}

#[test]
fn a_harness_change_splits_the_runs_at_the_environment_and_names_the_tool() {
    let out = answer(&export(), "data");
    assert!(out.contains("· 3 run(s)\n"), "{out}");
    assert!(
        out.contains("0 step(s) shared, then 2 branches at the environment:"),
        "{out}"
    );
    assert!(out.contains("its own definition of Artifact"), "{out}");
}

#[test]
fn runs_in_one_environment_split_where_the_model_first_answered_differently() {
    let out = answer(&export(), "data");
    let at = out.find("- 2 run(s)").expect(&out);
    let nested = &out[at..];
    assert!(
        nested.contains("  2 step(s) shared, then 2 branches at message 3:"),
        "{out}"
    );
    assert_eq!(nested.matches("  - 1 run(s) [").count(), 2, "{out}");
    assert!(nested.contains("assistant: → Bash"), "{out}");
}

#[test]
fn a_task_key_and_text_it_contains_name_the_same_task() {
    let by_text = answer(&export(), "data");
    let key = by_text.split(" · ").nth(1).unwrap();
    assert_eq!(answer(&export(), key), by_text);
}

#[test]
fn a_task_nothing_matches_says_so_and_an_ambiguous_one_lists_its_candidates() {
    let none = answer(&export(), "no such task");
    assert!(none.contains("no task matches `no such task`"), "{none}");
    let many = answer(&two_tasks(), "data");
    assert!(many.contains("2 tasks match `data`"), "{many}");
    assert_eq!(
        many.lines().filter(|l| l.starts_with("  task:")).count(),
        2,
        "{many}"
    );
}

#[test]
fn a_task_with_one_run_has_nothing_to_diverge_from() {
    let out = answer(&two_tasks(), "Summarise");
    assert!(out.contains("· 1 run(s)\n"), "{out}");
    assert!(out.contains("one run: nothing to diverge from"), "{out}");
}

#[test]
fn runs_that_said_the_same_thing_throughout_end_together() {
    let mut export = export();
    let mut copy = export.threads[1].clone();
    copy.session = "00000000-0000-4000-8000-00000000000c".to_string();
    export.threads = vec![export.threads[1].clone(), copy];
    let out = answer(&export, "data");
    assert!(out.contains("2 run(s) ["), "{out}");
    assert!(out.contains("together for "), "{out}");
    assert!(out.contains(" more step(s), ending at message "), "{out}");
    assert!(!out.contains("branches"), "{out}");
}
