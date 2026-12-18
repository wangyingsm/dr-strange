//! Gemini `generateContent` bodies, read into canonical messages.
//!
//! The model is named in the URL, not the body, so a reader's caller sets it.
//! A function call usually carries no id: each is named by its ordinal among
//! the conversation's calls, and a `functionResponse` answers the previous
//! model turn's call of the same name, else the next one unanswered. Thought
//! parts and `thoughtSignature` vary per call and never reach a key.

use serde_json::Value;

use crate::canon::{Block, CallIds, MADE_UP_ID, Message, Role, sorted_json};
use crate::error::{Error, Result};
use crate::noise::Noise;
use crate::wire::{Params, Request, Response, Usage};

const FORMAT: &str = "Gemini generateContent";

/// Reads a request body. `ids` carries the conversation's positional call ids;
/// the model is left for the caller to set from the URL.
pub fn request(body: &Value, ids: &mut CallIds, noise: &Noise) -> Result<Request> {
    noise.take_fired();
    let system = match body
        .get("systemInstruction")
        .or_else(|| body.get("system_instruction"))
    {
        None | Some(Value::Null) => None,
        Some(instruction) => Some(Message {
            role: Role::System,
            blocks: parts(instruction, &mut Calls::default(), ids, noise)?,
        }),
    };
    let system_rules = noise.take_fired();
    let mut calls = Calls::default();
    let mut messages = Vec::new();
    let mut rules = Vec::new();
    for turn in body
        .get("contents")
        .and_then(Value::as_array)
        .ok_or_else(|| malformed("a request has no `contents` array"))?
    {
        let role = match turn.get("role").and_then(Value::as_str) {
            Some("model") => Role::Assistant,
            Some("function") => Role::Tool,
            Some("user") | None => Role::User,
            Some(other) => return Err(malformed(&format!("a turn has role {other:?}"))),
        };
        if role == Role::Assistant {
            calls.answered.clear();
            calls.pending.clear();
        }
        messages.push(Message {
            role,
            blocks: parts(turn, &mut calls, ids, noise)?,
        });
        rules.push(noise.take_fired());
    }
    let mut tools: Vec<String> = Vec::new();
    for tool in body
        .get("tools")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        match tool
            .get("functionDeclarations")
            .or_else(|| tool.get("function_declarations"))
            .and_then(Value::as_array)
        {
            Some(declared) => tools.extend(declared.iter().map(sorted_json)),
            None => tools.push(sorted_json(tool)),
        }
    }
    tools.sort();
    Ok(Request {
        model: None,
        system,
        tools,
        messages,
        rules,
        system_rules,
        params: Params::of(
            body,
            &[
                "model",
                "contents",
                "systemInstruction",
                "system_instruction",
                "tools",
            ],
        ),
    })
}

/// Reads a response body, in the conversation `ids` belongs to.
pub fn response(body: &Value, ids: &mut CallIds, noise: &Noise) -> Result<Response> {
    let candidate = body
        .get("candidates")
        .and_then(Value::as_array)
        .and_then(|c| c.first())
        .ok_or_else(|| malformed("a response has no `candidates`"))?;
    noise.take_fired();
    let blocks = match candidate.get("content") {
        Some(content) => parts(content, &mut Calls::default(), ids, noise)?,
        None => Vec::new(),
    };
    let rules = noise.take_fired();
    let usage = body.get("usageMetadata");
    let count = |field: &str| {
        usage
            .and_then(|u| u.get(field))
            .and_then(Value::as_u64)
            .unwrap_or(0)
    };
    let cached = count("cachedContentTokenCount");
    Ok(Response {
        model: body
            .get("modelVersion")
            .and_then(Value::as_str)
            .map(str::to_string),
        stop_reason: candidate
            .get("finishReason")
            .and_then(Value::as_str)
            .map(str::to_string),
        message: Message {
            role: Role::Assistant,
            blocks,
        },
        usage: Usage {
            input: count("promptTokenCount").saturating_sub(cached),
            output: count("candidatesTokenCount") + count("thoughtsTokenCount"),
            cache_read: cached,
            cache_write: 0,
        },
        rules,
    })
}

/// The calls of the latest model turn, for pairing the responses that follow.
#[derive(Default)]
struct Calls {
    /// Each call's name and raw id, in order.
    pending: Vec<(String, String)>,
    /// Which of `pending` a response has answered.
    answered: Vec<bool>,
}

impl Calls {
    /// The raw id a response to `name` answers: the first unanswered call of
    /// that name, else the first unanswered call.
    fn answer(&mut self, name: &str) -> Option<String> {
        let open = |i: &usize| !self.answered.get(*i).copied().unwrap_or(false);
        let at = (0..self.pending.len())
            .filter(open)
            .find(|&i| self.pending[i].0 == name)
            .or_else(|| (0..self.pending.len()).find(open))?;
        self.answered[at] = true;
        Some(self.pending[at].1.clone())
    }
}

/// A turn's (or an instruction's) `parts` as blocks.
fn parts(turn: &Value, calls: &mut Calls, ids: &mut CallIds, noise: &Noise) -> Result<Vec<Block>> {
    let mut out = Vec::new();
    for part in turn
        .get("parts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if part.get("thought").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        if let Some(text) = part.get("text").and_then(Value::as_str) {
            out.extend(noise.clean(text).map(|t| Block::text(&t)));
        } else if let Some(call) = part
            .get("functionCall")
            .or_else(|| part.get("function_call"))
        {
            let name = str_of(call, "name")?;
            let raw = match call.get("id").and_then(Value::as_str) {
                Some(id) => id.to_string(),
                None => format!("{MADE_UP_ID}{}", ids.len()),
            };
            calls.pending.push((name.to_string(), raw.clone()));
            calls.answered.push(false);
            out.push(Block::tool_use(
                ids,
                &raw,
                name,
                &noise.rewrite_json(call.get("args").unwrap_or(&Value::Null)),
            ));
        } else if let Some(answer) = part
            .get("functionResponse")
            .or_else(|| part.get("function_response"))
        {
            let name = str_of(answer, "name")?;
            let raw = match answer.get("id").and_then(Value::as_str) {
                Some(id) => id.to_string(),
                None => calls
                    .answer(name)
                    .unwrap_or_else(|| format!("gemini-unpaired-{name}")),
            };
            let content =
                sorted_json(&noise.rewrite_json(answer.get("response").unwrap_or(&Value::Null)));
            out.push(Block::tool_result(ids, &raw, false, &content));
        } else {
            let mut kept = part.clone();
            if let Value::Object(map) = &mut kept {
                map.remove("thoughtSignature");
                map.remove("thought_signature");
            }
            out.push(Block::other("part", &kept));
        }
    }
    Ok(out)
}

fn str_of<'v>(v: &'v Value, key: &str) -> Result<&'v str> {
    v.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| malformed(&format!("no string `{key}`")))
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
    fn the_generation_config_is_a_parameter() {
        let r = read(json!({"contents": [{"parts": [{"text": "hi"}]}],
            "generationConfig": {"thinkingConfig": {"thinkingBudget": 0}}}));
        assert_eq!(
            r.params
                .get("generationConfig.thinkingConfig.thinkingBudget"),
            Some(&json!(0))
        );
    }

    #[test]
    fn the_system_instruction_is_the_system_prompt_and_the_model_is_left_unset() {
        let r = read(json!({
            "systemInstruction": {"parts": [{"text": "be brief"}]},
            "contents": [{"role": "user", "parts": [{"text": "hi"}]}]
        }));
        assert_eq!(r.model, None);
        assert_eq!(r.system.unwrap().blocks, [Block::text("be brief")]);
        assert_eq!(r.messages[0].role, Role::User);
        let snake =
            read(json!({"system_instruction": {"parts": [{"text": "be brief"}]}, "contents": []}));
        assert!(snake.system.is_some());
    }

    #[test]
    fn thoughts_and_their_signatures_never_reach_the_message() {
        let a = read(json!({"contents": [{"role": "model", "parts": [
            {"text": "pondering", "thought": true},
            {"text": "Four."}
        ]}]}));
        let b = read(json!({"contents": [{"role": "model", "parts": [{"text": "Four."}]}]}));
        assert_eq!(a.messages, b.messages);
        let signed = read(json!({"contents": [{"role": "model", "parts": [
            {"executableCode": {"code": "1"}, "thoughtSignature": "abc"}
        ]}]}));
        let unsigned = read(json!({"contents": [{"role": "model", "parts": [
            {"executableCode": {"code": "1"}}
        ]}]}));
        assert_eq!(signed.messages, unsigned.messages);
    }

    #[test]
    fn a_call_without_an_id_is_answered_by_the_next_response_of_its_name() {
        let r = read(json!({"contents": [
            {"role": "user", "parts": [{"text": "add then double"}]},
            {"role": "model", "parts": [
                {"functionCall": {"name": "add", "args": {"a": 1}}},
                {"functionCall": {"name": "double", "args": {"x": 2}}}
            ]},
            {"role": "user", "parts": [
                {"functionResponse": {"name": "double", "response": {"y": 4}}},
                {"functionResponse": {"name": "add", "response": {"y": 1}}}
            ]}
        ]}));
        let call = |i: usize| match &r.messages[1].blocks[i] {
            Block::ToolUse { call, .. } => call.clone(),
            other => panic!("{other:?}"),
        };
        let answered = |i: usize| match &r.messages[2].blocks[i] {
            Block::ToolResult { call, .. } => call.clone(),
            other => panic!("{other:?}"),
        };
        assert_eq!(answered(0), call(1), "`double` answers the second call");
        assert_eq!(answered(1), call(0));
    }

    #[test]
    fn a_call_keys_alike_read_in_the_response_and_again_as_history() {
        let mut ids = CallIds::default();
        let noise = Noise::none();
        let first = json!({"contents": [{"role": "user", "parts": [{"text": "go"}]}]});
        request(&first, &mut ids, &noise).unwrap();
        let answer = response(
            &json!({"candidates": [{"content": {"role": "model", "parts": [
                {"functionCall": {"name": "ls", "args": {}}}
            ]}, "finishReason": "STOP"}], "modelVersion": "g-1"}),
            &mut ids,
            &noise,
        )
        .unwrap();
        let fresh = read(json!({"contents": [
            {"role": "user", "parts": [{"text": "go"}]},
            {"role": "model", "parts": [{"functionCall": {"name": "ls", "args": {}}}]},
            {"role": "user", "parts": [{"functionResponse": {"name": "ls", "response": {"out": "a"}}}]}
        ]}));
        assert_eq!(answer.message, fresh.messages[1]);
        assert_eq!(answer.model.as_deref(), Some("g-1"));
        assert_eq!(answer.stop_reason.as_deref(), Some("STOP"));
    }

    #[test]
    fn explicit_ids_pair_a_call_with_its_response() {
        let r = read(json!({"contents": [
            {"role": "model", "parts": [{"functionCall": {"id": "x1", "name": "f", "args": {}}}]},
            {"role": "user", "parts": [{"functionResponse": {"id": "x1", "name": "g", "response": {}}}]}
        ]}));
        let (Block::ToolUse { call: a, .. }, Block::ToolResult { call: b, .. }) =
            (&r.messages[0].blocks[0], &r.messages[1].blocks[0])
        else {
            panic!("{r:?}")
        };
        assert_eq!(a, b);
    }

    #[test]
    fn declarations_are_one_sorted_list_and_other_tools_are_kept_whole() {
        let r = read(json!({"contents": [], "tools": [
            {"functionDeclarations": [{"name": "b"}, {"name": "a"}]},
            {"googleSearch": {}}
        ]}));
        assert_eq!(r.tools.len(), 3);
        let at = |name: &str| r.tools.iter().position(|t| t.contains(name)).unwrap();
        assert!(at("\"a\"") < at("\"b\""), "{:?}", r.tools);
        assert!(r.tools.iter().any(|t| t.contains("googleSearch")));
    }

    #[test]
    fn usage_counts_thoughts_as_output_and_cache_once() {
        let r = response(
            &json!({"candidates": [{"content": {"parts": [{"text": "hi"}]}}],
                "usageMetadata": {"promptTokenCount": 100, "cachedContentTokenCount": 30,
                    "candidatesTokenCount": 5, "thoughtsTokenCount": 20}}),
            &mut CallIds::default(),
            &Noise::none(),
        )
        .unwrap();
        assert_eq!(
            r.usage,
            Usage {
                input: 70,
                output: 25,
                cache_read: 30,
                cache_write: 0
            }
        );
    }

    #[test]
    fn a_blocked_candidate_is_an_empty_answer_and_malformed_bodies_say_why() {
        let blocked = response(
            &json!({"candidates": [{"finishReason": "SAFETY"}]}),
            &mut CallIds::default(),
            &Noise::none(),
        )
        .unwrap();
        assert!(blocked.message.blocks.is_empty());
        let err = |body: Value| {
            request(&body, &mut CallIds::default(), &Noise::none())
                .unwrap_err()
                .to_string()
        };
        assert!(err(json!({})).contains("`contents`"));
        assert!(err(json!({"contents": [{"role": "robot", "parts": []}]})).contains("robot"));
        let none = response(&json!({}), &mut CallIds::default(), &Noise::none()).unwrap_err();
        assert!(none.to_string().contains("candidates"));
    }
}
