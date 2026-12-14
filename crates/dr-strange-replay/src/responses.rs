//! OpenAI Responses bodies, read into canonical messages.
//!
//! A conversation is a list of items, not of messages: an assistant turn is a
//! `message` item and then one item per call. Consecutive assistant-side items
//! are therefore one canonical message, in a request's `input` and a response's
//! `output` alike, so an answer and the next request's copy of it key the same.
//! `instructions` and the leading `system`/`developer` items are the system
//! prompt. Reasoning items are dropped, as thinking is in the other formats.
//!
//! Codex sends two items the public API does not document: `additional_tools`,
//! whose tools join the request's own, and `configuration_update`, a sampling
//! setting, dropped as the other formats' settings are not keyed either.

use serde_json::Value;

use crate::canon::{Block, CallIds, Message, Role, sorted_json};
use crate::error::{Error, Result};
use crate::noise::Noise;
use crate::wire::{Params, Request, Response, Usage};

const FORMAT: &str = "OpenAI Responses";

/// Reads a request body. `ids` carries the conversation's positional call ids.
pub fn request(body: &Value, ids: &mut CallIds, noise: &Noise) -> Result<Request> {
    let items = match body.get("input") {
        Some(Value::String(text)) => vec![serde_json::json!({"role": "user", "content": text})],
        Some(Value::Array(items)) => items.clone(),
        _ => return Err(malformed("a request has no `input` string or array")),
    };
    let leading = items.iter().take_while(|i| is_system(i)).count();
    noise.take_fired();
    let mut system_blocks = Vec::new();
    if let Some(text) = body.get("instructions").and_then(Value::as_str) {
        system_blocks.extend(noise.clean(text).map(|t| Block::text(&t)));
    }
    for item in items[..leading].iter().filter(|i| !is_tools(i)) {
        system_blocks.extend(content(item.get("content").unwrap_or(&Value::Null), noise)?);
    }
    let system_rules = noise.take_fired();
    let (messages, rules) = messages(&items[leading..], ids, noise)?;
    let mut tools: Vec<String> = std::iter::once(body)
        .chain(items.iter().filter(|i| is_tools(i)))
        .filter_map(|v| v.get("tools").and_then(Value::as_array))
        .flatten()
        .map(sorted_json)
        .collect();
    tools.sort();
    Ok(Request {
        model: str_field(body, "model"),
        system: (!system_blocks.is_empty()).then_some(Message {
            role: Role::System,
            blocks: system_blocks,
        }),
        tools,
        messages,
        rules,
        system_rules,
        params: Params::of(
            body,
            &[
                "model",
                "input",
                "instructions",
                "tools",
                "previous_response_id",
            ],
        ),
    })
}

/// Reads a response body, in the conversation `ids` belongs to.
pub fn response(body: &Value, ids: &mut CallIds, noise: &Noise) -> Result<Response> {
    let output = body
        .get("output")
        .and_then(Value::as_array)
        .ok_or_else(|| malformed("a response has no `output` array"))?;
    noise.take_fired();
    let (mut messages, _) = messages(output, ids, noise)?;
    let rules = noise.take_fired();
    let message = match messages.len() {
        0 => Message {
            role: Role::Assistant,
            blocks: Vec::new(),
        },
        1 => messages.remove(0),
        _ => return Err(malformed("an output holds more than one turn")),
    };
    let usage = body.get("usage");
    let count = |path: &[&str]| {
        let mut at = usage;
        for key in path {
            at = at.and_then(|v| v.get(key));
        }
        at.and_then(Value::as_u64).unwrap_or(0)
    };
    let cached = count(&["input_tokens_details", "cached_tokens"]);
    let stop_reason = body
        .get("incomplete_details")
        .and_then(|d| d.get("reason"))
        .and_then(Value::as_str)
        .or_else(|| body.get("status").and_then(Value::as_str))
        .map(str::to_string);
    Ok(Response {
        model: str_field(body, "model"),
        stop_reason,
        message,
        usage: Usage {
            input: count(&["input_tokens"]).saturating_sub(cached),
            output: count(&["output_tokens"]),
            cache_read: cached,
            cache_write: 0,
        },
        rules,
    })
}

/// What one item contributes to the conversation.
enum Part {
    /// A message of its own.
    Alone(Message),
    /// Blocks of the assistant turn it belongs to.
    Assistant(Vec<Block>),
    /// Nothing: reasoning.
    Dropped,
}

fn messages(
    items: &[Value],
    ids: &mut CallIds,
    noise: &Noise,
) -> Result<(Vec<Message>, Vec<Vec<String>>)> {
    let mut messages: Vec<Message> = Vec::new();
    let mut rules: Vec<Vec<String>> = Vec::new();
    let mut open = false;
    for item in items {
        match part(item, ids, noise)? {
            Part::Dropped => {}
            Part::Alone(message) => {
                messages.push(message);
                rules.push(noise.take_fired());
                open = false;
            }
            Part::Assistant(blocks) => {
                let fired = noise.take_fired();
                if open && let (Some(last), Some(r)) = (messages.last_mut(), rules.last_mut()) {
                    last.blocks.extend(blocks);
                    r.extend(fired);
                } else {
                    messages.push(Message {
                        role: Role::Assistant,
                        blocks,
                    });
                    rules.push(fired);
                    open = true;
                }
            }
        }
    }
    Ok((messages, rules))
}

fn part(item: &Value, ids: &mut CallIds, noise: &Noise) -> Result<Part> {
    let kind = item
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("message");
    Ok(match kind {
        "message" => {
            let role = match item.get("role").and_then(Value::as_str) {
                Some("user") => Role::User,
                Some("assistant") => Role::Assistant,
                Some("system" | "developer") => Role::System,
                other => return Err(malformed(&format!("a message has role {other:?}"))),
            };
            let blocks = content(item.get("content").unwrap_or(&Value::Null), noise)?;
            if role == Role::Assistant {
                Part::Assistant(blocks)
            } else {
                Part::Alone(Message { role, blocks })
            }
        }
        "function_call" => {
            let raw = str_of(item, "arguments").unwrap_or("");
            let input = serde_json::from_str(raw).unwrap_or_else(|_| Value::String(raw.into()));
            Part::Assistant(vec![call(item, ids, &input, noise)?])
        }
        "custom_tool_call" => {
            let input = Value::String(str_of(item, "input").unwrap_or("").into());
            Part::Assistant(vec![call(item, ids, &input, noise)?])
        }
        "function_call_output" | "custom_tool_call_output" => {
            let answer = match item.get("output").unwrap_or(&Value::Null) {
                Value::String(t) => noise.clean(t).unwrap_or_default(),
                Value::Array(parts) => parts
                    .iter()
                    .filter_map(|p| match p.get("text").and_then(Value::as_str) {
                        Some(t) => noise.clean(t),
                        None => Some(sorted_json(p)),
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
                Value::Null => String::new(),
                other => sorted_json(other),
            };
            Part::Alone(Message {
                role: Role::Tool,
                blocks: vec![Block::tool_result(
                    ids,
                    str_of(item, "call_id")?,
                    false,
                    &answer,
                )],
            })
        }
        "reasoning" | "configuration_update" => Part::Dropped,
        "additional_tools" => Part::Dropped,
        other => {
            let block = Block::other(other, item);
            match item.get("role").and_then(Value::as_str) {
                Some("user") => Part::Alone(Message {
                    role: Role::User,
                    blocks: vec![block],
                }),
                Some("system" | "developer") => Part::Alone(Message {
                    role: Role::System,
                    blocks: vec![block],
                }),
                _ => Part::Assistant(vec![block]),
            }
        }
    })
}

fn call(item: &Value, ids: &mut CallIds, input: &Value, noise: &Noise) -> Result<Block> {
    Ok(Block::tool_use(
        ids,
        str_of(item, "call_id")?,
        str_of(item, "name")?,
        &noise.rewrite_json(input),
    ))
}

fn is_system(item: &Value) -> bool {
    is_tools(item)
        || matches!(
            item.get("type").and_then(Value::as_str),
            None | Some("message")
        ) && matches!(
            item.get("role").and_then(Value::as_str),
            Some("system" | "developer")
        )
}

/// Codex's item that carries tools inside the input.
fn is_tools(item: &Value) -> bool {
    item.get("type").and_then(Value::as_str) == Some("additional_tools")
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
                Some("input_text" | "output_text" | "text") => {
                    p.get("text").and_then(Value::as_str).and_then(text)
                }
                Some("refusal") => Some(Block::other(
                    "refusal",
                    p.get("refusal").unwrap_or(&Value::Null),
                )),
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
    fn the_reasoning_effort_is_a_parameter_and_the_thread_is_not() {
        let r = read(json!({"model": "m", "input": "hi", "instructions": "s",
            "previous_response_id": "resp_1", "reasoning": {"effort": "high"}}));
        assert_eq!(r.params.to_json(), r#"{"reasoning":{"effort":"high"}}"#);
    }

    #[test]
    fn instructions_and_leading_system_items_are_the_system_prompt() {
        let r = read(json!({"model": "m", "instructions": "be brief", "input": [
            {"role": "developer", "content": [{"type": "input_text", "text": "use tools"}]},
            {"role": "user", "content": "hi"},
            {"type": "message", "role": "system", "content": "later note"}
        ]}));
        assert_eq!(r.model.as_deref(), Some("m"));
        assert_eq!(
            r.system.unwrap().blocks,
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
    fn a_string_input_is_one_user_message_and_no_system_is_none() {
        let r = read(json!({"input": "hi"}));
        assert_eq!(r.system, None);
        assert_eq!(r.messages[0].role, Role::User);
        assert_eq!(r.messages[0].blocks, [Block::text("hi")]);
    }

    #[test]
    fn an_answer_keys_like_the_next_requests_copy_of_it() {
        let turn = json!([
            {"type": "reasoning", "id": "rs_1", "summary": []},
            {"type": "message", "role": "assistant",
                "content": [{"type": "output_text", "text": "checking"}]},
            {"type": "function_call", "call_id": "call_A", "name": "calc",
                "arguments": "{\"b\": 2, \"a\": 1}"},
            {"type": "custom_tool_call", "call_id": "call_B", "name": "apply_patch",
                "input": "*** Begin Patch"}
        ]);
        let mut ids = CallIds::default();
        let noise = Noise::none();
        let answer = response(
            &json!({"model": "m", "status": "completed", "output": turn}),
            &mut ids,
            &noise,
        )
        .unwrap();
        let mut input = turn.as_array().unwrap().clone();
        input.insert(0, json!({"role": "user", "content": "add"}));
        input.push(json!({"type": "function_call_output", "call_id": "call_A", "output": "3"}));
        input.push(
            json!({"type": "custom_tool_call_output", "call_id": "call_B",
            "output": [{"type": "input_text", "text": "done"}]}),
        );
        let next = request(&json!({"input": input}), &mut CallIds::default(), &noise).unwrap();
        assert_eq!(
            next.messages[1], answer.message,
            "one turn, reasoning dropped"
        );
        assert_eq!(answer.message.blocks.len(), 3);
        let Block::ToolUse { input, .. } = &answer.message.blocks[1] else {
            panic!("{answer:?}")
        };
        assert_eq!(input, r#"{"a":1,"b":2}"#);
        assert_eq!(answer.stop_reason.as_deref(), Some("completed"));
        assert_eq!(next.messages[2].role, Role::Tool);
        let Block::ToolResult { content, .. } = &next.messages[3].blocks[0] else {
            panic!("{next:?}")
        };
        assert_eq!(content, "done");
    }

    #[test]
    fn a_user_message_closes_the_assistant_turn() {
        let r = read(json!({"input": [
            {"role": "assistant", "content": "a"},
            {"role": "user", "content": "b"},
            {"role": "assistant", "content": "c"},
            {"role": "assistant", "content": "d"}
        ]}));
        assert_eq!(r.messages.len(), 3);
        assert_eq!(r.messages[2].blocks, [Block::text("c"), Block::text("d")]);
    }

    #[test]
    fn usage_counts_cached_input_once_and_an_incomplete_answer_says_why() {
        let r = response(
            &json!({"status": "incomplete", "incomplete_details": {"reason": "max_output_tokens"},
                "output": [], "usage": {"input_tokens": 100, "output_tokens": 7,
                    "input_tokens_details": {"cached_tokens": 60}}}),
            &mut CallIds::default(),
            &Noise::none(),
        )
        .unwrap();
        assert_eq!(r.stop_reason.as_deref(), Some("max_output_tokens"));
        assert!(r.message.blocks.is_empty());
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
    fn tools_sort_and_unmodelled_items_and_parts_are_kept() {
        let r = read(json!({"input": [
            {"role": "user", "content": [
                {"type": "input_text", "text": "look"},
                {"type": "input_image", "image_url": "data:x"}
            ]},
            {"type": "web_search_call", "id": "ws_1", "status": "completed"},
            {"role": "assistant", "content": [{"type": "refusal", "refusal": "no"}]}
        ], "tools": [{"type": "function", "name": "b"}, {"type": "function", "name": "a"}]}));
        assert!(r.tools[0].contains("\"a\""));
        assert!(
            matches!(&r.messages[0].blocks[1], Block::Other { kind, .. } if kind == "input_image")
        );
        assert_eq!(
            r.messages.len(),
            2,
            "the search call opens the assistant turn"
        );
        assert!(matches!(&r.messages[1].blocks[1], Block::Other { kind, .. } if kind == "refusal"));
    }

    #[test]
    fn codex_tools_in_the_input_are_tools_and_its_settings_are_dropped() {
        let r = read(json!({"input": [
            {"type": "additional_tools", "role": "developer",
                "tools": [{"type": "namespace", "name": "functions"}]},
            {"type": "message", "role": "developer", "content": [{"type": "input_text", "text": "rules"}]},
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]},
            {"type": "configuration_update", "reasoning": "{\"effort\":\"low\"}"},
            {"type": "additional_tools", "role": "developer",
                "tools": [{"type": "namespace", "name": "clock"}]}
        ], "tools": [{"type": "function", "name": "a"}]}));
        assert_eq!(r.tools.len(), 3);
        assert!(r.tools[1].contains("clock"), "{:?}", r.tools);
        assert_eq!(r.system.unwrap().blocks, [Block::text("rules")]);
        assert_eq!(
            r.messages.len(),
            1,
            "the settings and the later tools are not messages"
        );
    }

    #[test]
    fn an_unknown_item_with_a_role_keeps_it() {
        let r = read(json!({"input": [
            {"role": "user", "content": "a"},
            {"type": "context_note", "role": "developer", "note": "x"},
            {"type": "attachment", "role": "user", "file": "y"}
        ]}));
        let roles: Vec<Role> = r.messages.iter().map(|m| m.role).collect();
        assert_eq!(roles, [Role::User, Role::System, Role::User]);
    }

    #[test]
    fn malformed_bodies_name_what_is_missing() {
        let err = |body: Value| {
            request(&body, &mut CallIds::default(), &Noise::none())
                .unwrap_err()
                .to_string()
        };
        assert!(err(json!({})).contains("`input`"));
        assert!(err(json!({"input": [{"role": "robot"}]})).contains("robot"));
        assert!(err(json!({"input": [{"type": "function_call_output"}]})).contains("call_id"));
        assert!(err(json!({"input": [{"role": "user", "content": 3}]})).contains("content"));
        let res = |body: Value| {
            response(&body, &mut CallIds::default(), &Noise::none())
                .unwrap_err()
                .to_string()
        };
        assert!(res(json!({})).contains("output"));
        assert!(
            res(json!({"output": [
                {"role": "assistant", "content": "a"},
                {"role": "user", "content": "b"},
                {"role": "assistant", "content": "c"}
            ]}))
            .contains("more than one turn")
        );
    }
}
