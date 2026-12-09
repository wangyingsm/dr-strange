//! Anthropic Messages API bodies, read into canonical messages.
//!
//! A request's `system` becomes a system message of its own, ahead of
//! `messages`; its tools are kept as a sorted list, because the order a harness
//! registers them in follows which tool server answered first. Thinking blocks
//! carry a per-call signature and never reach a key; `cache_control` is a
//! billing hint and is dropped wherever it appears.

use serde_json::Value;

use crate::canon::{Block, CallIds, Message, Role, sorted_json};
use crate::error::{Error, Result};
use crate::noise::Noise;

const FORMAT: &str = "Anthropic Messages";

/// A request body, canonicalised.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// The model asked for.
    pub model: Option<String>,
    /// The `system` field as a system message, when the request had one.
    pub system: Option<Message>,
    /// Each tool definition as sorted JSON, the list itself sorted.
    pub tools: Vec<String>,
    /// The `messages` field, in order.
    pub messages: Vec<Message>,
    /// For each message, the user's normalisation rules that changed it.
    pub rules: Vec<Vec<String>>,
    /// The user's normalisation rules that changed the system prompt.
    pub system_rules: Vec<String>,
}

/// What a response reports it cost.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    /// Input tokens billed at the full rate.
    pub input: u64,
    /// Output tokens, thinking included.
    pub output: u64,
    /// Input tokens read from the prompt cache.
    pub cache_read: u64,
    /// Input tokens written to the prompt cache.
    pub cache_write: u64,
}

/// A response body, canonicalised.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    /// The model that answered.
    pub model: Option<String>,
    /// Why it stopped (`end_turn`, `tool_use`, …).
    pub stop_reason: Option<String>,
    /// The answer.
    pub message: Message,
    /// Its token counts.
    pub usage: Usage,
    /// The user's normalisation rules that changed the answer.
    pub rules: Vec<String>,
}

/// Reads a request body. `ids` carries the conversation's positional call ids.
pub fn request(body: &Value, ids: &mut CallIds, noise: &Noise) -> Result<Request> {
    noise.take_fired();
    let mut messages = Vec::new();
    let mut rules = Vec::new();
    for m in body
        .get("messages")
        .and_then(Value::as_array)
        .ok_or_else(|| malformed("a request has no `messages` array"))?
    {
        messages.push(message(m, ids, noise)?);
        rules.push(noise.take_fired());
    }
    let system = match body.get("system") {
        None | Some(Value::Null) => None,
        Some(content) => Some(Message {
            role: Role::System,
            blocks: blocks(content, ids, noise)?,
        }),
    };
    let system_rules = noise.take_fired();
    let mut tools: Vec<String> = body
        .get("tools")
        .and_then(Value::as_array)
        .map(|tools| tools.iter().map(|t| sorted_json(&uncached(t))).collect())
        .unwrap_or_default();
    tools.sort();
    Ok(Request {
        model: str_field(body, "model"),
        system,
        tools,
        messages,
        rules,
        system_rules,
    })
}

/// Reads a response body, in the conversation `ids` belongs to.
pub fn response(body: &Value, ids: &mut CallIds, noise: &Noise) -> Result<Response> {
    let content = body
        .get("content")
        .ok_or_else(|| malformed("a response has no `content`"))?;
    noise.take_fired();
    let blocks = blocks(content, ids, noise)?;
    let rules = noise.take_fired();
    let usage = body.get("usage");
    let count = |field: &str| {
        usage
            .and_then(|u| u.get(field))
            .and_then(Value::as_u64)
            .unwrap_or(0)
    };
    Ok(Response {
        model: str_field(body, "model"),
        stop_reason: str_field(body, "stop_reason"),
        message: Message {
            role: Role::Assistant,
            blocks,
        },
        usage: Usage {
            input: count("input_tokens"),
            output: count("output_tokens"),
            cache_read: count("cache_read_input_tokens"),
            cache_write: count("cache_creation_input_tokens"),
        },
        rules,
    })
}

fn message(m: &Value, ids: &mut CallIds, noise: &Noise) -> Result<Message> {
    let role = match m.get("role").and_then(Value::as_str) {
        Some("user") => Role::User,
        Some("assistant") => Role::Assistant,
        Some("system") => Role::System,
        other => return Err(malformed(&format!("a message has role {other:?}"))),
    };
    let content = m
        .get("content")
        .ok_or_else(|| malformed("a message has no `content`"))?;
    Ok(Message {
        role,
        blocks: blocks(content, ids, noise)?,
    })
}

/// A `content` field — a bare string or an array of typed parts — as blocks.
fn blocks(content: &Value, ids: &mut CallIds, noise: &Noise) -> Result<Vec<Block>> {
    let parts = match content {
        Value::String(text) => return Ok(text_block(text, noise).into_iter().collect()),
        Value::Array(parts) => parts,
        _ => return Err(malformed("`content` is neither a string nor an array")),
    };
    let mut out = Vec::with_capacity(parts.len());
    for part in parts {
        if let Some(block) = block(part, ids, noise)? {
            out.push(block);
        }
    }
    Ok(out)
}

fn block(part: &Value, ids: &mut CallIds, noise: &Noise) -> Result<Option<Block>> {
    let kind = part
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| malformed("a content part has no `type`"))?;
    Ok(match kind {
        "text" => text_block(str_of(part, "text")?, noise),
        "thinking" | "redacted_thinking" => None,
        "tool_use" => Some(Block::tool_use(
            ids,
            str_of(part, "id")?,
            str_of(part, "name")?,
            &noise.rewrite_json(part.get("input").unwrap_or(&Value::Null)),
        )),
        "tool_result" => {
            let text = result_text(part.get("content").unwrap_or(&Value::Null), noise);
            let error = part.get("is_error").and_then(Value::as_bool) == Some(true);
            Some(Block::tool_result(
                ids,
                str_of(part, "tool_use_id")?,
                error,
                &text,
            ))
        }
        other => Some(Block::other(other, &uncached(part))),
    })
}

fn text_block(text: &str, noise: &Noise) -> Option<Block> {
    noise.clean(text).map(|t| Block::text(&t))
}

/// A tool result's content: its text parts joined, any other part as sorted JSON.
fn result_text(content: &Value, noise: &Noise) -> String {
    match content {
        Value::String(text) => noise.clean(text).unwrap_or_default(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| match p.get("text").and_then(Value::as_str) {
                Some(text) => noise.clean(text),
                None => Some(sorted_json(&uncached(p))),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Null => String::new(),
        other => sorted_json(other),
    }
}

/// `v` without its top-level `cache_control`.
fn uncached(v: &Value) -> Value {
    let mut v = v.clone();
    if let Value::Object(map) = &mut v {
        map.remove("cache_control");
    }
    v
}

fn str_of<'a>(part: &'a Value, field: &str) -> Result<&'a str> {
    part.get(field)
        .and_then(Value::as_str)
        .ok_or_else(|| malformed(&format!("a content part has no `{field}`")))
}

fn str_field(body: &Value, field: &str) -> Option<String> {
    body.get(field).and_then(Value::as_str).map(str::to_string)
}

fn malformed(what: &str) -> Error {
    Error::Malformed {
        format: FORMAT,
        what: what.to_string(),
    }
}

#[cfg(test)]
mod tests;
