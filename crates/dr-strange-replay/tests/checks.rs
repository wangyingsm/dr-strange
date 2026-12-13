//! Judging the Claude Code fixture's runs with `[[replay.check]]`.

use std::path::PathBuf;

use dr_strange_core::{Database, PropDesc, PropValue};
use dr_strange_replay::checks::{CHECKS, Checks, check};
use dr_strange_replay::claude_code;
use dr_strange_replay::config::CheckRule;
use dr_strange_replay::fold::{Import, Mode, RunsPlane, Source, fold};

fn imported() -> (Database, RunsPlane) {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude-code");
    let export = claude_code::read(&dir, &claude_code::noise().unwrap()).unwrap();
    let db = Database::in_memory().unwrap();
    let plane = RunsPlane::of("fixture");
    let import = Import::plain(Source::CLAUDE_CODE, &export);
    fold(&db, &plane, &import, Mode::Apply).unwrap();
    (db, plane)
}

fn checks(rules: &[(&str, Option<&str>, bool)]) -> Checks {
    let rules: Vec<CheckRule> = rules
        .iter()
        .map(|(name, final_matches, grounded_numbers)| CheckRule {
            name: name.to_string(),
            final_matches: final_matches.map(str::to_string),
            grounded_numbers: *grounded_numbers,
        })
        .collect();
    Checks::new(&rules).unwrap()
}

/// Each run's stored verdicts, in run-key order.
fn stored(db: &Database, plane: &RunsPlane) -> Vec<Option<String>> {
    let handle = db.plane(plane.as_str()).unwrap();
    let mut runs = handle.query().scan_label("Run").nodes().unwrap();
    runs.sort_by(|a, b| a.external_key.cmp(&b.external_key));
    runs.iter()
        .map(|r| match r.properties.get(CHECKS).map(|p| &p.value) {
            Some(PropValue::Str(s)) => Some(s.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_replayed_run_is_left_unchecked_and_counted() {
    let (db, plane) = imported();
    let handle = db.plane(plane.as_str()).unwrap();
    let mut runs = handle.query().scan_label("Run").nodes().unwrap();
    runs.sort_by(|a, b| a.external_key.cmp(&b.external_key));
    let mut txn = handle.write().unwrap();
    let replay = PropDesc::new(PropValue::Str("replay".into()));
    txn.set_prop(runs[0].id, "served", replay).unwrap();
    txn.commit().unwrap();

    let checks = checks(&[("answers-south", Some("(?i)south"), false)]);
    let applied = check(&db, &plane, &checks, Mode::Apply).unwrap();
    assert_eq!((applied.runs, applied.replays, applied.changed), (2, 1, 2));
    assert!(
        applied
            .render(&plane)
            .contains("1 replayed run(s) left out"),
        "{}",
        applied.render(&plane)
    );
    assert_eq!(
        stored(&db, &plane)[0],
        None,
        "the replayed run carries no verdict"
    );
}

#[test]
fn a_preview_judges_every_run_and_writes_nothing_then_an_apply_stores_the_verdicts() {
    let (db, plane) = imported();
    let checks = checks(&[
        ("answers-south", Some("(?i)south"), false),
        ("answers-north", Some(r"(?i)^north"), false),
        ("grounded", None, true),
    ]);
    let preview = check(&db, &plane, &checks, Mode::Preview).unwrap();
    assert_eq!((preview.runs, preview.changed), (3, 3));
    assert_eq!(
        preview.passed,
        [
            ("answers-north".to_string(), 0),
            ("answers-south".to_string(), 3),
            ("grounded".to_string(), 3),
        ]
    );
    assert!(preview.render(&plane).contains("pass --apply"));
    assert!(stored(&db, &plane).iter().all(Option::is_none));

    let applied = check(&db, &plane, &checks, Mode::Apply).unwrap();
    assert_eq!(applied.changed, 3);
    let verdicts = r#"{"answers-north":false,"answers-south":true,"grounded":true}"#;
    assert!(
        stored(&db, &plane)
            .iter()
            .all(|v| v.as_deref() == Some(verdicts))
    );

    let again = check(&db, &plane, &checks, Mode::Apply).unwrap();
    assert_eq!(
        again.changed, 0,
        "verdicts that did not change are not rewritten"
    );
    let report = again.render(&plane);
    assert!(report.contains("answers-south: 3/3 passed"), "{report}");
}

#[test]
fn a_changed_check_reaches_every_run_already_imported() {
    let (db, plane) = imported();
    check(
        &db,
        &plane,
        &checks(&[("south", Some("south"), false)]),
        Mode::Apply,
    )
    .unwrap();
    let changed = check(
        &db,
        &plane,
        &checks(&[("south", Some("West"), false)]),
        Mode::Apply,
    )
    .unwrap();
    assert_eq!((changed.changed, changed.passed[0].1), (3, 0));
    assert!(
        stored(&db, &plane)
            .iter()
            .all(|v| v.as_deref() == Some(r#"{"south":false}"#))
    );
}

#[test]
fn a_plane_with_no_runs_says_how_to_import() {
    let db = Database::in_memory().unwrap();
    let err = check(&db, &RunsPlane::of("none"), &Checks::default(), Mode::Apply).unwrap_err();
    assert!(err.to_string().contains("replay import"), "{err}");
}
