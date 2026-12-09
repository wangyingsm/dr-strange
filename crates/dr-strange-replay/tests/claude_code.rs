//! The Claude Code reader against a sanitised real export: three runs of one
//! task, the first served a different description for one tool.

use std::path::{Path, PathBuf};

use dr_strange_replay::canon::{Block, Message, Role};
use dr_strange_replay::claude_code::{self, Export};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude-code")
}

fn read(dir: &Path) -> Export {
    claude_code::read(dir, &claude_code::noise().unwrap()).unwrap()
}

#[test]
fn every_call_lands_in_its_thread_in_order() {
    let export = read(&fixture());
    assert!(export.skipped.is_empty(), "{:?}", export.skipped);
    assert_eq!(export.threads.len(), 3);
    for thread in &export.threads {
        assert_eq!(thread.exchanges.len(), 6);
        assert!(thread.exchanges.windows(2).all(|w| w[0].at <= w[1].at));
    }
    let sessions: Vec<&str> = export.threads.iter().map(|t| t.session.as_str()).collect();
    assert_eq!(
        sessions,
        [
            "00000000-0000-4000-8000-000000000001",
            "00000000-0000-4000-8000-000000000002",
            "00000000-0000-4000-8000-000000000003"
        ]
    );
}

#[test]
fn the_task_is_the_prompt_without_its_reminders() {
    let export = read(&fixture());
    let tasks: Vec<String> = export.threads.iter().map(|t| t.task().unwrap()).collect();
    assert!(
        tasks[0].starts_with("The directory `data` holds one CSV"),
        "{}",
        tasks[0]
    );
    assert!(tasks.iter().all(|t| t == &tasks[0]));
}

#[test]
fn the_billing_header_is_gone_and_only_the_harness_served_tool_differs() {
    let export = read(&fixture());
    let first: Vec<_> = export
        .threads
        .iter()
        .map(|t| &t.exchanges[0].request)
        .collect();
    let system = first[0].system.as_ref().unwrap();
    assert_eq!(
        system.blocks,
        vec![Block::text("<fixture: system prompt elided>")]
    );
    assert_ne!(first[0].tools, first[1].tools);
    assert_eq!(first[1].tools, first[2].tools);
    assert_eq!(first[1].system, first[2].system);
    assert_eq!(first[1].messages, first[2].messages);
}

#[test]
fn noise_makes_the_same_step_of_two_runs_equal() {
    let export = read(&fixture());
    let at = |run: usize, step: usize| &export.threads[run].exchanges[step].request.messages;
    let note = |m: &Vec<Message>| m.iter().find(|m| m.role == Role::System).cloned();
    assert_eq!(note(at(1, 2)), note(at(2, 2)));
    assert!(format!("{:?}", note(at(1, 2))).contains("<total_tokens>N tokens left"));
    let reads = |run: usize, step: usize| {
        export.threads[run].exchanges[step]
            .response
            .message
            .blocks
            .iter()
            .filter_map(|b| match b {
                Block::ToolUse { name, input, .. } if name == "Read" => Some(input.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert!(
        reads(1, 3)[0].contains("/tmp/claude-$UID/s/$SESSION/scratchpad/fixture/data/north.csv")
    );
    assert_eq!(reads(1, 3), reads(2, 3));
}

#[test]
fn call_ids_are_positional_per_thread() {
    let export = read(&fixture());
    let first_call = |run: usize| match &export.threads[run].exchanges[0].response.message.blocks[0]
    {
        Block::ToolUse { call, .. } => call.as_str().to_string(),
        other => panic!("{other:?}"),
    };
    assert_eq!(
        [first_call(0), first_call(1), first_call(2)],
        ["c0", "c0", "c0"]
    );
    let answered = &export.threads[0].exchanges[1].request.messages[0].blocks[0];
    assert!(
        matches!(answered, Block::ToolResult { call, error: true, .. } if call.as_str() == "c0")
    );
}

#[test]
fn a_response_keeps_its_model_and_usage() {
    let export = read(&fixture());
    let r = &export.threads[0].exchanges[0].response;
    assert_eq!(r.model.as_deref(), Some("claude-haiku-5-5"));
    assert_eq!(r.stop_reason.as_deref(), Some("tool_use"));
    assert_eq!((r.usage.output, r.usage.cache_write), (165, 49335));
}

#[test]
fn a_continue_whose_thread_is_missing_is_skipped_and_said() {
    let dir = tempfile::tempdir().unwrap();
    for entry in std::fs::read_dir(fixture()).unwrap() {
        let entry = entry.unwrap();
        std::fs::copy(entry.path(), dir.path().join(entry.file_name())).unwrap();
    }
    let index = std::fs::read_to_string(dir.path().join("index.jsonl")).unwrap();
    let rest: Vec<&str> = index.lines().skip(1).collect();
    std::fs::write(dir.path().join("index.jsonl"), rest.join("\n")).unwrap();
    std::fs::remove_file(dir.path().join("request-07.json")).unwrap();

    let export = read(dir.path());
    assert_eq!(export.threads.len(), 1);
    assert_eq!(export.skipped.len(), 11);
    assert!(
        export.skipped[0].reason.contains("does not hold"),
        "{:?}",
        export.skipped[0]
    );
    let unreadable = export
        .skipped
        .iter()
        .find(|s| s.reason.contains("request-07.json"))
        .unwrap();
    assert_eq!(unreadable.request_id, "req_fixture021");
}

#[test]
fn a_directory_without_an_index_is_an_error_naming_it() {
    let dir = tempfile::tempdir().unwrap();
    let err = claude_code::read(dir.path(), &claude_code::noise().unwrap()).unwrap_err();
    assert!(err.to_string().contains("index.jsonl"), "{err}");
}
