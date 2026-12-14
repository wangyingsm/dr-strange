//! OpenAI Chat Completions bodies, read into canonical messages.
//!
//! The system prompt is the leading run of `system`/`developer` messages; one
//! later in the conversation keeps its place as a system message. A tool call's
//! `arguments` is a JSON string on the wire and is parsed, so two spellings of
//! one call key alike. Each `tool` message answers one call, by its id.

use serde_json::Value;

use crate::canon::{Block, CallIds, Message, Role, sorted_json};
use crate::error::{Error, Result};
use crate::noise::Noise;
use crate::wire::{Params, Request, Response, Usage};

const FORMAT: &str = "OpenAI Chat Completions";

/// Reads a request body. `ids` carries the conversation's positional call ids.
pub fn request(body: &Value, ids: &mut CallIds, noise: &Noise) -> Result<Request> {
    let all = body
        .get("messages")
        .and_then(Value::as_array)
        .ok_or_else(|| malformed("a request has no `messages` array"))?;
    let leading = all.iter().take_while(|m| is_system(m)).count();
    noise.take_fired();
    let mut system_blocks = Vec::new();
    for m in &all[..leading] {
        system_blocks.extend(content(m.get("content").unwrap_or(&Value::Null), noise)?);
    }
    let system_rules = noise.take_fired();
    let mut messages = Vec::new();
    let mut rules = Vec::new();
    for m in &all[leading..] {
        messages.push(message(m, ids, noise)?);
        rules.push(noise.take_fired());
    }
    let mut tools: Vec<String> = body
        .get("tools")
        .and_then(Value::as_array)
        .map(|tools| tools.iter().map(sorted_json).collect())
        .unwrap_or_default();
    tools.sort();
    Ok(Request {
        model: str_field(body, "model"),
        system: (leading > 0).then_some(Message {
            role: Role::System,
            blocks: system_blocks,
        }),
        tools,
        messages,
        rules,
        system_rules,
        params: Params::of(body, &["model", "messages", "tools"]),
    })
}

/// Reads a response body, in the conversation `ids` belongs to.
pub fn response(body: &Value, ids: &mut CallIds, noise: &Noise) -> Result<Response> {
    let choice = body
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|c| c.first())
        .ok_or_else(|| malformed("a response has no `choices`"))?;
    let answer = choice
        .get("message")
        .ok_or_else(|| malformed("a choice has no `message`"))?;
    noise.take_fired();
    let message = message(answer, ids, noise)?;
    let rules = noise.take_fired();
    let usage = body.get("usage");
    let count = |path: &[&str]| {
        let mut at = usage;
        for key in path {
            at = at.and_then(|v| v.get(key));
        }
        at.and_then(Value::as_u64).unwrap_or(0)
    };
    let cached = count(&["prompt_tokens_details", "cached_tokens"]);
    Ok(Response {
        model: str_field(body, "model"),
        stop_reason: str_field(choice, "finish_reason"),
        message,
        usage: Usage {
            input: count(&["prompt_tokens"]).saturating_sub(cached),
            output: count(&["completion_tokens"]),
            cache_read: cached,
            cache_write: 0,
        },
        rules,
    })
}

fn is_system(m: &Value) -> bool {
    matches!(
        m.get("role").and_then(Value::as_str),
        Some("system" | "developer")
    )
}

fn message(m: &Value, ids: &mut CallIds, noise: &Noise) -> Result<Message> {
    let role = match m.get("role").and_then(Value::as_str) {
        Some("user") => Role::User,
        Some("assistant") => Role::Assistant,
        Some("system" | "developer") => Role::System,
        Some("tool") => Role::Tool,
        other => return Err(malformed(&format!("a message has role {other:?}"))),
    };
    let text = m.get("content").unwrap_or(&Value::Null);
    if role == Role::Tool {
        let call = str_of(m, "tool_call_id")?;
        let answer = match text {
            Value::Array(parts) => parts
                .iter()
                .filter_map(|p| match p.get("text").and_then(Value::as_str) {
                    Some(t) => noise.clean(t),
                    None => Some(sorted_json(p)),
                })
                .collect::<Vec<_>>()
                .join("\n"),
            Value::String(t) => noise.clean(t).unwrap_or_default(),
            _ => String::new(),
        };
        return Ok(Message {
            role,
            blocks: vec![Block::tool_result(ids, call, false, &answer)],
        });
    }
    let mut blocks = content(text, noise)?;
    if let Some(refusal) = m.get("refusal").and_then(Value::as_str) {
        blocks.push(Block::other("refusal", &Value::String(refusal.into())));
    }
    for call in m
        .get("tool_calls")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let function = call
            .get("function")
            .ok_or_else(|| malformed("a tool call has no `function`"))?;
        let raw = str_of(function, "arguments").unwrap_or("");
        let input = serde_json::from_str(raw).unwrap_or_else(|_| Value::String(raw.into()));
        blocks.push(Block::tool_use(
            ids,
            str_of(call, "id")?,
            str_of(function, "name")?,
            &noise.rewrite_json(&input),
        ));
    }
    Ok(Message { role, blocks })
}

/// A `content` field — a string, an array of parts, or null — as blocks.
fn content(value: &Value, noise: &Noise) -> Result<Vec<Block>> {
    let text = |t: &str| noise.clean(t).map(|t| Block::text(&t));
    Ok(match value {
        Value::Null => Vec::new(),
        Value::String(t) => text(t).into_iter().collect(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| match p.get("type").and_then(Value::as_str) {
                Some("text") => p.get("text").and_then(Value::as_str).and_then(text),
                Some(kind) => Some(Block::other(kind, p)),
                None => Some(Block::other("part", p)),
            })
            .collect(),
        _ => return Err(malformed("`content` is not a string, an array or null")),
    })
}

fn str_of<'v>(v: &'v Value, key: &str) -> Result<&'v str> {
    v.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| malformed(&format!("no string `{key}`")))
}

fn str_field(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_string)
}

fn malformed(what: &str) -> Error {
    Error::Malformed {
        format: FORMAT,
        what: what.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn read(body: Value) -> Request {
        request(&body, &mut CallIds::default(), &Noise::none()).unwrap()
    }

    #[test]
    fn the_thinking_switch_and_effort_are_parameters_and_the_delivery_is_not() {
        let r = read(
            json!({"model": "m", "messages": [{"role": "user", "content": "hi"}],
            "stream": true, "stream_options": {"include_usage": true},
            "thinking": {"type": "disabled"}, "reasoning_effort": "low"}),
        );
        assert_eq!(
            r.params.to_json(),
            r#"{"reasoning_effort":"low","thinking":{"type":"disabled"}}"#
        );
    }

    #[test]
    fn leading_system_and_developer_messages_are_the_system_prompt() {
        let r = read(json!({"model": "m", "messages": [
            {"role": "system", "content": "be brief"},
            {"role": "developer", "content": [{"type": "text", "text": "use tools"}]},
            {"role": "user", "content": "hi"},
            {"role": "system", "content": "later note"}
        ]}));
        assert_eq!(r.model.as_deref(), Some("m"));
        let system = r.system.unwrap();
        assert_eq!(
            system.blocks,
            [Block::text("be brief"), Block::text("use tools")]
        );
        assert_eq!(r.messages.len(), 2);
        assert_eq!(
            r.messages[1].role,
            Role::System,
            "a later one keeps its place"
        );
        assert_eq!(r.rules.len(), r.messages.len());
    }

    #[test]
    fn no_system_message_is_no_system_prompt() {
        assert_eq!(
            read(json!({"messages": [{"role": "user", "content": "hi"}]})).system,
            None
        );
    }

    #[test]
    fn a_call_and_its_result_share_a_position_and_arguments_are_parsed() {
        let mut ids = CallIds::default();
        let noise = Noise::none();
        let answer = response(
            &json!({"model": "m", "choices": [{"finish_reason": "tool_calls", "message": {
                "role": "assistant", "content": null,
                "tool_calls": [{"id": "call_X", "type": "function",
                    "function": {"name": "calc", "arguments": "{\"b\": 2, \"a\": 1}"}}]
            }}]}),
            &mut ids,
            &noise,
        )
        .unwrap();
        let next = request(
            &json!({"messages": [{"role": "tool", "tool_call_id": "call_X", "content": "3"}]}),
            &mut ids,
            &noise,
        )
        .unwrap();
        let Block::ToolUse { call, input, .. } = &answer.message.blocks[0] else {
            panic!("{answer:?}")
        };
        assert_eq!(input, r#"{"a":1,"b":2}"#);
        assert_eq!(answer.stop_reason.as_deref(), Some("tool_calls"));
        assert_eq!(next.messages[0].role, Role::Tool);
        assert_eq!(
            next.messages[0].blocks,
            [Block::ToolResult {
                call: call.clone(),
                error: false,
                content: "3".into()
            }]
        );
    }

    #[test]
    fn arguments_that_are_not_json_are_kept_as_text() {
        let r = read(
            json!({"messages": [{"role": "assistant", "content": "ok", "tool_calls": [
                {"id": "a", "function": {"name": "f", "arguments": "not json"}}
            ]}]}),
        );
        let Block::ToolUse { input, .. } = &r.messages[0].blocks[1] else {
            panic!("{r:?}")
        };
        assert_eq!(input, r#""not json""#);
    }

    #[test]
    fn cached_prompt_tokens_are_not_counted_twice() {
        let r = response(
            &json!({"choices": [{"message": {"role": "assistant", "content": "hi"}}],
                "usage": {"prompt_tokens": 100, "completion_tokens": 7,
                    "prompt_tokens_details": {"cached_tokens": 60}}}),
            &mut CallIds::default(),
            &Noise::none(),
        )
        .unwrap();
        assert_eq!(
            r.usage,
            Usage {
                input: 40,
                output: 7,
                cache_read: 60,
                cache_write: 0
            }
        );
    }

    #[test]
    fn tools_are_a_sorted_list_and_parts_no_reader_models_are_kept() {
        let a = read(json!({"messages": [{"role": "user", "content": [
            {"type": "text", "text": "look"},
            {"type": "image_url", "image_url": {"url": "data:x"}}
        ]}], "tools": [
            {"type": "function", "function": {"name": "b"}},
            {"type": "function", "function": {"name": "a"}}
        ]}));
        assert!(a.tools[0].contains("\"a\""));
        assert!(
            matches!(&a.messages[0].blocks[1], Block::Other { kind, .. } if kind == "image_url")
        );
    }

    #[test]
    fn a_refusal_is_part_of_the_answer() {
        let r =
            read(json!({"messages": [{"role": "assistant", "content": null, "refusal": "no"}]}));
        assert!(matches!(&r.messages[0].blocks[0], Block::Other { kind, .. } if kind == "refusal"));
    }

    #[test]
    fn malformed_bodies_name_what_is_missing() {
        let err = |body: Value| {
            request(&body, &mut CallIds::default(), &Noise::none())
                .unwrap_err()
                .to_string()
        };
        assert!(err(json!({})).contains("`messages`"));
        assert!(err(json!({"messages": [{"role": "robot"}]})).contains("robot"));
        assert!(
            err(json!({"messages": [{"role": "tool", "content": "x"}]})).contains("tool_call_id")
        );
        let no_choice = response(&json!({}), &mut CallIds::default(), &Noise::none()).unwrap_err();
        assert!(no_choice.to_string().contains("choices"));
    }

    #[test]
    fn an_answer_with_empty_text_is_the_message_the_next_request_sends_back() {
        let mut ids = CallIds::default();
        let noise = Noise::none();
        let call = json!([{"id": "c1", "type": "function",
            "function": {"name": "read", "arguments": "{\"path\":\"a\"}"}}]);
        let answer = response(
            &json!({"choices": [{"finish_reason": "tool_calls",
                "message": {"role": "assistant", "content": "", "tool_calls": call}}]}),
            &mut ids,
            &noise,
        )
        .unwrap();
        let next = request(
            &json!({"messages": [{"role": "assistant", "content": null, "tool_calls": call}]}),
            &mut ids,
            &noise,
        )
        .unwrap();
        assert_eq!(next.messages[0], answer.message);
    }
}
