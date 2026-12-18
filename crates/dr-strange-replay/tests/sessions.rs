//! Declared runs read as units: `runs --session`, its summary, `diff`, `show`,
//! and how much message text each quotes.

use dr_strange_core::Database;
use dr_strange_replay::canon::CallIds;
use dr_strange_replay::diff::{Sides, diff};
use dr_strange_replay::diverge::{Quote, diverge};
use dr_strange_replay::fold::{RunsPlane, Source};
use dr_strange_replay::live::{Call, Format, Recorder, Served, append};
use dr_strange_replay::noise::Noise;
use dr_strange_replay::openai;
use dr_strange_replay::rev::Stamper;
use dr_strange_replay::runs::{Listing, runs};
use dr_strange_replay::show::show;
use dr_strange_replay::sig::Signatures;
use serde_json::json;

const PLANE: &str = "pipe";
/// An answer longer than an excerpt shows.
const LONG: &str = "The third table holds the quarterly totals for every region, each row a region and each column one quarter of the year.";
/// Another, sharing its first eighty characters.
const LONGER: &str = "The third table holds the quarterly totals for every region, each row a region and each column one month of the year.";

/// One conversation of `session`: `question` answered `answer`, served as `served`.
fn ask(
    db: &Database,
    session: &str,
    question: &str,
    answer: &str,
    served: (Served, Option<&str>),
) -> String {
    let mut ids = CallIds::default();
    let noise = Noise::none();
    let request = openai::request(
        &json!({"model": "m", "messages": [{"role": "user", "content": question}], "temperature": 0}),
        &mut ids,
        &noise,
    )
    .unwrap();
    let raw = json!({"model": "m", "choices": [{"finish_reason": "stop",
        "message": {"role": "assistant", "content": answer}}],
        "usage": {"prompt_tokens": 10, "completion_tokens": 2}});
    let response = openai::response(&raw, &mut ids, &noise).unwrap();
    let plane = RunsPlane::of(PLANE);
    let rec = Recorder {
        plane: &plane,
        source: Source::PROXY,
        declared: Some(session),
        signatures: Signatures::none_ref(),
        rules: None,
        stamp: &Stamper::NONE,
    };
    let raw = raw.to_string();
    let at = format!("2026-12-14T00:00:{:02}Z", ids_at(db));
    let call = Call {
        format: Format::OpenAi,
        request: &request,
        response: &response,
        raw: Some(&raw),
        request_id: &format!("id-{session}-{question}"),
        at: &at,
        served: served.0,
        replayed_from: served.1,
        wire: Default::default(),
    };
    append(db, &rec, &call).unwrap().key
}

/// A start time later than every run's so far.
fn ids_at(db: &Database) -> usize {
    db.plane("pipe_runs")
        .map(|p| p.query().scan_label("Run").nodes().unwrap().len())
        .unwrap_or(0)
}

/// `exec-a` and `exec-b` asked three questions each, the third answered
/// differently; `exec-a` asked a fourth alone, and `exec-b`'s first answer
/// was served from `exec-a`'s. `other` asked one of its own.
fn executions() -> (Database, Vec<String>) {
    let db = Database::in_memory().unwrap();
    let live = (Served::Live, None);
    let a1 = ask(&db, "exec-a", "first table?", "alpha", live);
    let a2 = ask(&db, "exec-a", "second table?", "beta", live);
    let a3 = ask(&db, "exec-a", "third table?", LONG, live);
    let a4 = ask(&db, "exec-a", "fourth table?", "delta", live);
    let b1 = ask(
        &db,
        "exec-b",
        "first table?",
        "alpha",
        (Served::Replay, Some(&a1)),
    );
    let b2 = ask(&db, "exec-b", "second table?", "beta", live);
    let b3 = ask(&db, "exec-b", "third table?", LONGER, live);
    ask(
        &db,
        "other",
        "a question of its own?",
        "its own answer",
        live,
    );
    (db, vec![a1, a2, a3, a4, b1, b2, b3])
}

fn listing(db: &Database, ask: &Listing<'_>) -> String {
    runs(&RunsPlane::named(PLANE).open(db).unwrap(), ask).unwrap()
}

#[test]
fn a_session_lists_its_own_runs_and_no_other() {
    let (db, keys) = executions();
    let out = listing(
        &db,
        &Listing {
            session: Some("exec-a"),
            ..Listing::default()
        },
    );
    assert!(
        out.starts_with("`pipe_runs` · `exec-a`: 4 run(s) of 4 task(s)\n"),
        "{out}"
    );
    for key in &keys[..4] {
        assert!(out.contains(key.as_str()), "{key}: {out}");
    }
    for key in &keys[4..] {
        assert!(!out.contains(key.as_str()), "{key}: {out}");
    }
    let prefix = listing(
        &db,
        &Listing {
            session: Some("exec"),
            limit: Some(2),
            ..Listing::default()
        },
    );
    assert!(
        prefix.starts_with(
            "`pipe_runs` · 2 declared name(s) beginning `exec`: 7 run(s) of 4 task(s)\n"
        ),
        "{prefix}"
    );
    assert!(
        prefix.contains("… 2 more task(s): raise the limit"),
        "{prefix}"
    );
    let none = listing(
        &db,
        &Listing {
            session: Some("nope"),
            ..Listing::default()
        },
    );
    assert!(
        none.contains("no declared name is or begins `nope`"),
        "{none}"
    );
}

#[test]
fn a_summary_prints_one_line_per_declared_name_and_where_its_served_answers_came_from() {
    let (db, _) = executions();
    let out = listing(
        &db,
        &Listing {
            session: Some("exec-b"),
            summary: true,
            ..Listing::default()
        },
    );
    let lines: Vec<&str> = out.lines().filter(|l| l.starts_with("exec-")).collect();
    assert_eq!(lines.len(), 1, "{out}");
    assert!(
        lines[0].starts_with(
            "exec-b · 3 conversation(s) of 3 task(s) · 3 call(s), 1 served from recordings · tokens in 30 out 6 cache read 0 write 0, of which served in 10 out 2 cache read 0 write 0 · m ×3 · "
        ),
        "{out}"
    );
    assert!(
        out.contains("  served from exec-a · m ×1 · {\"temperature\":0}\n"),
        "{out}"
    );
    let all = listing(
        &db,
        &Listing {
            summary: true,
            ..Listing::default()
        },
    );
    assert!(all.contains(": 3 declared name(s), 8 run(s)\n"), "{all}");
}

#[test]
fn a_selector_narrows_a_listing_by_what_its_answers_were_asked_with() {
    let (db, _) = executions();
    let plane = RunsPlane::named(PLANE);
    let select = |s: &str| dr_strange_replay::compare::Selector::parse(s).unwrap();
    let kept = select("@temperature=0,served=replay");
    let out = listing(
        &db,
        &Listing {
            select: Some(&kept),
            ..Listing::default()
        },
    );
    assert!(out.contains(": 1 run(s) of 1 task(s)\n"), "{out}");
    let none = select("@temperature=1");
    let out = runs(
        &plane.open(&db).unwrap(),
        &Listing {
            select: Some(&none),
            ..Listing::default()
        },
    )
    .unwrap();
    assert!(out.contains(": 0 run(s) of 0 task(s)\n"), "{out}");
}

#[test]
fn a_diff_counts_what_ends_the_same_and_lists_what_does_not() {
    let (db, keys) = executions();
    let plane = RunsPlane::named(PLANE).open(&db).unwrap();
    let sides = Sides {
        a: "exec-a",
        b: "exec-b",
        ..Sides::default()
    };
    let out = diff(&plane, &sides).unwrap();
    assert!(
        out.contains("3 task(s) on both sides: 2 end the same, 1 differently, 0 with several runs on a side\n"),
        "{out}"
    );
    assert!(
        out.contains(&format!(
            " · A {}  B {} · part at message 2\n",
            keys[2], keys[6]
        )),
        "{out}"
    );
    assert!(out.contains("only in A: 1 task(s)\n"), "{out}");
    assert!(out.contains("only in B: 0 task(s)\n"), "{out}");
    assert!(!out.contains(&keys[3]), "{out}");
    let listed = diff(
        &plane,
        &Sides {
            unmatched: true,
            ..sides
        },
    )
    .unwrap();
    assert!(listed.contains(&keys[3]), "{listed}");
}

#[test]
fn a_side_with_several_runs_of_a_task_is_listed_apart() {
    let (db, _) = executions();
    ask(&db, "exec-b", "third table?", LONG, (Served::Live, None));
    let plane = RunsPlane::named(PLANE).open(&db).unwrap();
    let out = diff(
        &plane,
        &Sides {
            a: "exec-a",
            b: "exec-b",
            ..Sides::default()
        },
    )
    .unwrap();
    assert!(
        out.contains("2 end the same, 0 differently, 1 with several runs"),
        "{out}"
    );
    assert!(out.contains("· A 1 run(s) ["), "{out}");
    assert!(out.contains(", 1 ending(s) · B 2 run(s) ["), "{out}");
}

#[test]
fn diverge_quotes_a_block_cut_short_whole_or_not_at_all() {
    let (db, _) = executions();
    let plane = RunsPlane::named(PLANE).open(&db).unwrap();
    let cut = diverge(&plane, "third table?", Quote::default()).unwrap();
    assert!(!cut.contains(LONG) && !cut.contains(LONGER), "{cut}");
    let whole = diverge(&plane, "third table?", Quote::Whole).unwrap();
    assert!(whole.contains(LONG) && whole.contains(LONGER), "{whole}");
    let wider = diverge(&plane, "third table?", Quote::Cut(200)).unwrap();
    assert!(wider.contains(LONG), "{wider}");
}

#[test]
fn with_the_text_withheld_no_character_of_a_message_appears() {
    let (db, keys) = executions();
    let plane = RunsPlane::named(PLANE).open(&db).unwrap();
    let said = ["table", "alpha", "beta", "delta", "quarter", "its own"];
    let task = runs(&plane, &Listing::default())
        .unwrap()
        .lines()
        .find(|l| l.starts_with("task:") && l.contains(" · 2 run(s)"))
        .and_then(|l| l.split(' ').next())
        .unwrap()
        .to_string();
    let outs = [
        runs(
            &plane,
            &Listing {
                withheld: true,
                ..Listing::default()
            },
        )
        .unwrap(),
        diverge(&plane, &task, Quote::Withheld).unwrap(),
        diff(
            &plane,
            &Sides {
                a: "exec-a",
                b: "exec-b",
                unmatched: true,
                withheld: true,
            },
        )
        .unwrap(),
    ];
    for out in &outs {
        for word in said {
            assert!(!out.contains(word), "`{word}` in {out}");
        }
    }
    assert!(outs[2].contains(&keys[2]), "{}", outs[2]);
}

#[test]
fn show_prints_a_run_whole_or_one_message_of_it() {
    let (db, keys) = executions();
    let plane = RunsPlane::named(PLANE).open(&db).unwrap();
    let out = show(&plane, &keys[2], None).unwrap();
    assert!(out.contains("  session `exec-a`\n"), "{out}");
    assert!(out.contains("message 1 · user: \"third table?\""), "{out}");
    assert!(
        out.contains(&format!("message 2 · assistant: \"{LONG}\"")),
        "{out}"
    );
    let one = show(&plane, &keys[2], Some(2)).unwrap();
    assert!(one.contains(LONG) && !one.contains("message 1 ·"), "{one}");
    let past = show(&plane, &keys[2], Some(3)).unwrap();
    assert!(
        past.contains("no message 3: this run has messages 1 to 2"),
        "{past}"
    );
    let none = show(&plane, "run:none", None).unwrap();
    assert!(none.contains("no run is keyed `run:none`"), "{none}");
}

#[test]
fn a_compare_side_by_session_takes_every_conversation_of_the_declared_name() {
    use dr_strange_replay::compare::{Selector, compare};
    let (db, _) = executions();
    let plane = RunsPlane::named(PLANE).open(&db).unwrap();
    let (a, b) = (
        Selector::parse("session=exec-a").unwrap(),
        Selector::parse("session=exec-a~2").unwrap(),
    );
    let out = compare(&plane, &a, &b, None).unwrap();
    assert!(out.contains("A: session=exec-a · 4 run(s)"), "{out}");
    assert!(out.contains("B: session=exec-a~2 · 1 run(s)"), "{out}");
}
