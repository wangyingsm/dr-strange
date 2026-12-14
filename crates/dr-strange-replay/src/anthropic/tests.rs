use serde_json::json;

use super::*;

fn read(body: Value) -> Request {
    request(&body, &mut CallIds::default(), &Noise::none()).unwrap()
}

#[test]
fn the_thinking_budget_is_a_parameter_and_the_conversation_is_not() {
    let r = read(
        json!({"model": "m", "max_tokens": 9, "system": "s", "stream": true,
        "thinking": {"type": "enabled", "budget_tokens": 2048},
        "messages": [{"role": "user", "content": "hi"}]}),
    );
    assert_eq!(r.params.get("thinking.budget_tokens"), Some(&json!(2048)));
    assert_eq!(
        r.params.to_json(),
        r#"{"max_tokens":9,"thinking":{"budget_tokens":2048,"type":"enabled"}}"#
    );
}

#[test]
fn a_bare_string_and_a_single_text_part_are_one_message() {
    let bare = read(json!({"messages": [{"role": "user", "content": "hi"}]}));
    let parts = read(json!({"messages": [
        {"role": "user", "content": [{"type": "text", "text": " hi ", "cache_control": {"type": "ephemeral"}}]}
    ]}));
    assert_eq!(bare.messages, parts.messages);
}

#[test]
fn system_becomes_a_message_ahead_of_the_conversation() {
    let r = read(json!({
        "model": "m",
        "system": [{"type": "text", "text": "be brief"}],
        "messages": [{"role": "user", "content": "hi"}]
    }));
    assert_eq!(r.model.as_deref(), Some("m"));
    let system = r.system.unwrap();
    assert_eq!(system.role, Role::System);
    assert_eq!(system.blocks, vec![Block::text("be brief")]);
}

#[test]
fn a_system_message_inside_messages_keeps_its_role() {
    let r = read(json!({"messages": [{"role": "system", "content": "note"}]}));
    assert_eq!(r.messages[0].role, Role::System);
}

#[test]
fn tools_are_a_sorted_list_without_cache_hints() {
    let a = read(json!({"messages": [], "tools": [
        {"name": "b", "input_schema": {}},
        {"name": "a", "input_schema": {}, "cache_control": {"type": "ephemeral"}}
    ]}));
    let b = read(json!({"messages": [], "tools": [
        {"name": "a", "input_schema": {}},
        {"name": "b", "input_schema": {}}
    ]}));
    assert_eq!(a.tools, b.tools);
    assert!(a.tools[0].contains(r#""name":"a""#));
}

#[test]
fn a_call_and_its_result_share_a_position_across_response_and_request() {
    let mut ids = CallIds::default();
    let answer = response(
        &json!({"content": [{"type": "tool_use", "id": "toolu_X", "name": "ls", "input": {"d": "."}}]}),
        &mut ids,
        &Noise::none(),
    )
    .unwrap();
    let next = request(
        &json!({"messages": [{"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "toolu_X", "content": [{"type": "text", "text": "a\nb"}]}
        ]}]}),
        &mut ids,
        &Noise::none(),
    )
    .unwrap();
    let Block::ToolUse { call: asked, .. } = &answer.message.blocks[0] else {
        panic!("{answer:?}")
    };
    let Block::ToolResult {
        call: answered,
        error,
        content,
        ..
    } = &next.messages[0].blocks[0]
    else {
        panic!("{next:?}")
    };
    assert_eq!((asked, *error, content.as_str()), (answered, false, "a\nb"));
}

#[test]
fn thinking_never_reaches_the_message_and_an_error_result_says_so() {
    let mut ids = CallIds::default();
    let r = response(
        &json!({"content": [
            {"type": "thinking", "thinking": "hmm", "signature": "sig-1"},
            {"type": "text", "text": "done"}
        ]}),
        &mut ids,
        &Noise::none(),
    )
    .unwrap();
    assert_eq!(r.message.blocks, vec![Block::text("done")]);
    let failed = read(json!({"messages": [{"role": "user", "content": [
        {"type": "tool_result", "tool_use_id": "t", "is_error": true, "content": "denied"}
    ]}]}));
    assert!(matches!(
        &failed.messages[0].blocks[0],
        Block::ToolResult { error: true, content, .. } if content == "denied"
    ));
}

#[test]
fn an_unknown_part_is_kept_whole_and_noise_rules_apply_to_text() {
    let noise = Noise::none()
        .drop_prefix("x-billing")
        .replace(r"\d+ left", "N left")
        .unwrap();
    let r = request(
        &json!({
            "system": [{"type": "text", "text": "x-billing: id=1"}, {"type": "text", "text": "9 left"}],
            "messages": [{"role": "user", "content": [{"type": "tool_addition", "tool": {"name": "t"}}]}]
        }),
        &mut CallIds::default(),
        &noise,
    )
    .unwrap();
    assert_eq!(r.system.unwrap().blocks, vec![Block::text("N left")]);
    assert_eq!(
        r.messages[0].blocks,
        vec![Block::other(
            "tool_addition",
            &json!({"type": "tool_addition", "tool": {"name": "t"}})
        )]
    );
}

#[test]
fn a_response_reports_its_model_stop_reason_and_usage() {
    let r = response(
        &json!({
            "model": "m", "stop_reason": "end_turn", "content": [],
            "usage": {"input_tokens": 2, "output_tokens": 165,
                      "cache_read_input_tokens": 7, "cache_creation_input_tokens": 49335}
        }),
        &mut CallIds::default(),
        &Noise::none(),
    )
    .unwrap();
    assert_eq!(r.model.as_deref(), Some("m"));
    assert_eq!(r.stop_reason.as_deref(), Some("end_turn"));
    assert_eq!(
        r.usage,
        Usage {
            input: 2,
            output: 165,
            cache_read: 7,
            cache_write: 49335
        }
    );
}

#[test]
fn a_malformed_body_says_what_it_lacks() {
    let mut ids = CallIds::default();
    let none = Noise::none();
    let cases = [
        request(&json!({}), &mut ids, &none).unwrap_err(),
        response(&json!({}), &mut ids, &none).unwrap_err(),
        request(
            &json!({"messages": [{"role": "robot", "content": "x"}]}),
            &mut ids,
            &none,
        )
        .unwrap_err(),
        request(
            &json!({"messages": [{"role": "user", "content": 3}]}),
            &mut ids,
            &none,
        )
        .unwrap_err(),
        request(
            &json!({"messages": [{"role": "user", "content": [{"text": "x"}]}]}),
            &mut ids,
            &none,
        )
        .unwrap_err(),
    ];
    let said: Vec<String> = cases.iter().map(ToString::to_string).collect();
    assert!(said[0].contains("no `messages` array"), "{said:?}");
    assert!(said[1].contains("no `content`"), "{said:?}");
    assert!(said[2].contains("robot"), "{said:?}");
    assert!(
        said[3].contains("neither a string nor an array"),
        "{said:?}"
    );
    assert!(said[4].contains("no `type`"), "{said:?}");
}
