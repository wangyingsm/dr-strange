//! Streamed answers: a stream assembled into the format's whole response body,
//! and a whole body played back as a stream.
//!
//! A recorded answer is always kept whole, so one recording serves a client
//! that streams and one that does not. Playback sends each block in one delta:
//! what a client assembles from it is the recorded answer, not its original
//! chunking, which the model's serving stack decided and the model never saw.

use serde_json::{Map, Value, json};

use crate::error::{Error, Result};
use crate::live::Format;

/// One server-sent event: its `event:` name, if any, and its `data:` lines joined.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    /// The event's name.
    pub name: Option<String>,
    /// Its data.
    pub data: String,
}

/// Splits a stream into its events; comments and events without data are dropped.
pub fn events(stream: &str) -> Vec<Event> {
    let mut out = Vec::new();
    let mut name = None;
    let mut data: Vec<&str> = Vec::new();
    for line in lines(stream).chain(std::iter::once("")) {
        if line.is_empty() {
            if !data.is_empty() {
                out.push(Event {
                    name: name.take(),
                    data: data.join("\n"),
                });
            }
            name = None;
            data.clear();
        } else if let Some(v) = line.strip_prefix("data:") {
            data.push(v.strip_prefix(' ').unwrap_or(v));
        } else if let Some(v) = line.strip_prefix("event:") {
            name = Some(v.trim().to_string());
        }
    }
    out
}

/// The stream's lines, each ended by CRLF, LF or a bare CR.
fn lines(stream: &str) -> impl Iterator<Item = &str> {
    let mut rest = stream;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let end = rest.find(['\r', '\n']).unwrap_or(rest.len());
        let line = &rest[..end];
        let ending = if rest[end..].starts_with("\r\n") {
            2
        } else {
            usize::from(end < rest.len())
        };
        rest = &rest[end + ending..];
        Some(line)
    })
}

/// The whole response body a streamed answer adds up to.
pub fn assemble(format: Format, stream: &[u8]) -> Result<Value> {
    let text = String::from_utf8_lossy(stream);
    match format {
        Format::Anthropic => anthropic(&events(&text)),
        Format::OpenAi => openai(&events(&text)),
        Format::Responses => responses(&events(&text)),
        Format::Gemini => {
            let chunks: Vec<Value> = match serde_json::from_str::<Value>(text.trim()) {
                Ok(Value::Array(chunks)) => chunks,
                _ => events(&text)
                    .iter()
                    .map(|e| parse(&e.data))
                    .collect::<Result<_>>()?,
            };
            gemini(&chunks)
        }
    }
}

/// A whole body played back as the format's stream; Gemini's as server-sent
/// events when `sse`, else as the JSON array its plain stream is.
pub fn playback(format: Format, body: &Value, sse: bool) -> String {
    match format {
        Format::Anthropic => anthropic_stream(body),
        Format::OpenAi => openai_stream(body),
        Format::Responses => responses_stream(body),
        Format::Gemini if sse => format!("data: {body}\r\n\r\n"),
        Format::Gemini => format!("[{body}]"),
    }
}

fn parse(data: &str) -> Result<Value> {
    serde_json::from_str(data).map_err(|e| broken(&format!("an event is not JSON: {e}")))
}

fn broken(what: &str) -> Error {
    Error::Malformed {
        format: "a streamed answer",
        what: what.to_string(),
    }
}

fn anthropic(events: &[Event]) -> Result<Value> {
    let mut message: Option<Value> = None;
    let mut blocks: Vec<Value> = Vec::new();
    let mut partial: Vec<String> = Vec::new();
    for event in events {
        let data = parse(&event.data)?;
        match data.get("type").and_then(Value::as_str).unwrap_or_default() {
            "message_start" => message = data.get("message").cloned(),
            "content_block_start" => {
                let at = bounded(&data, events.len())?;
                let block = data.get("content_block").cloned().unwrap_or(Value::Null);
                if blocks.len() <= at {
                    blocks.resize(at + 1, Value::Null);
                    partial.resize(at + 1, String::new());
                }
                blocks[at] = block;
            }
            "content_block_delta" => {
                let at = index(&data);
                let (Some(block), Some(delta)) = (blocks.get_mut(at), data.get("delta")) else {
                    return Err(broken("a delta names no started block"));
                };
                let piece = |k: &str| delta.get(k).and_then(Value::as_str).unwrap_or_default();
                match delta
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                {
                    "text_delta" => append(block, "text", piece("text")),
                    "thinking_delta" => append(block, "thinking", piece("thinking")),
                    "signature_delta" => append(block, "signature", piece("signature")),
                    "citations_delta" => {
                        if let Some(c) = delta.get("citation") {
                            push(block, "citations", c.clone());
                        }
                    }
                    "input_json_delta" => partial[at].push_str(piece("partial_json")),
                    _ => {}
                }
            }
            "message_delta" => {
                let m = message.get_or_insert_with(|| json!({}));
                if let Some(delta) = data.get("delta").and_then(Value::as_object) {
                    merge(m, delta);
                }
                if let Some(usage) = data.get("usage").and_then(Value::as_object) {
                    let u = m
                        .as_object_mut()
                        .map(|o| o.entry("usage").or_insert_with(|| json!({})));
                    if let Some(u) = u {
                        merge(u, usage);
                    }
                }
            }
            "error" => {
                return Err(broken(&format!("the stream ended in an error: {data}")));
            }
            _ => {}
        }
    }
    let mut message = message.ok_or_else(|| broken("no `message_start`"))?;
    for (block, json) in blocks.iter_mut().zip(partial) {
        if !json.is_empty() {
            let input = serde_json::from_str(&json)
                .map_err(|e| broken(&format!("a tool call's input is not JSON: {e}")))?;
            block["input"] = input;
        }
    }
    message["content"] = Value::Array(blocks.into_iter().filter(|b| !b.is_null()).collect());
    Ok(message)
}

fn openai(events: &[Event]) -> Result<Value> {
    let mut out = json!({"object": "chat.completion"});
    let mut choices: Vec<Value> = Vec::new();
    for event in events {
        if event.data.trim() == "[DONE]" {
            break;
        }
        let chunk = parse(&event.data)?;
        if let Some(error) = chunk.get("error") {
            return Err(broken(&format!("the stream ended in an error: {error}")));
        }
        for key in [
            "id",
            "model",
            "created",
            "system_fingerprint",
            "service_tier",
        ] {
            if let Some(v) = chunk.get(key).filter(|v| !v.is_null()) {
                out[key] = v.clone();
            }
        }
        if let Some(usage) = chunk.get("usage").filter(|u| !u.is_null()) {
            out["usage"] = usage.clone();
        }
        for c in chunk
            .get("choices")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let at = bounded(c, events.len())?;
            if choices.len() <= at {
                choices.resize_with(
                    at + 1,
                    || json!({"message": {"role": "assistant", "content": null}}),
                );
            }
            let choice = &mut choices[at];
            choice["index"] = json!(at);
            if let Some(reason) = c.get("finish_reason").filter(|r| !r.is_null()) {
                choice["finish_reason"] = reason.clone();
            }
            let Some(delta) = c.get("delta") else {
                continue;
            };
            let message = &mut choice["message"];
            if let Some(role) = delta.get("role").filter(|r| !r.is_null()) {
                message["role"] = role.clone();
            }
            for key in ["content", "refusal"] {
                if let Some(piece) = delta.get(key).and_then(Value::as_str) {
                    append(message, key, piece);
                }
            }
            for call in delta
                .get("tool_calls")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                tool_call(message, call, events.len())?;
            }
        }
    }
    out["choices"] = Value::Array(choices);
    Ok(out)
}

/// The response a Responses stream closes with; its output from the finished
/// items when the closing event left it empty.
fn responses(events: &[Event]) -> Result<Value> {
    let mut response: Option<Value> = None;
    let mut done: Vec<(usize, Value)> = Vec::new();
    for event in events {
        let data = parse(&event.data)?;
        match data.get("type").and_then(Value::as_str).unwrap_or_default() {
            "error" | "response.failed" => {
                return Err(broken(&format!("the stream ended in an error: {data}")));
            }
            "response.output_item.done" => {
                if let Some(item) = data.get("item") {
                    done.push((index_of(&data, "output_index"), item.clone()));
                }
            }
            _ => {
                if let Some(r) = data.get("response").filter(|r| r.is_object()) {
                    response = Some(r.clone());
                }
            }
        }
    }
    let mut response = response.ok_or_else(|| broken("the stream holds no response"))?;
    let empty = response
        .get("output")
        .and_then(Value::as_array)
        .is_none_or(Vec::is_empty);
    if empty && !done.is_empty() {
        done.sort_by_key(|(at, _)| *at);
        response["output"] = Value::Array(done.into_iter().map(|(_, item)| item).collect());
    }
    Ok(response)
}

/// Folds one streamed tool-call fragment into the message's calls; `bound`
/// is the stream's event count.
fn tool_call(message: &mut Value, fragment: &Value, bound: usize) -> Result<()> {
    let at = bounded(fragment, bound)?;
    let calls = message
        .as_object_mut()
        .map(|m| m.entry("tool_calls").or_insert_with(|| json!([])));
    let Some(Value::Array(calls)) = calls else {
        return Ok(());
    };
    if calls.len() <= at {
        calls.resize_with(
            at + 1,
            || json!({"type": "function", "function": {"name": "", "arguments": ""}}),
        );
    }
    let call = &mut calls[at];
    for key in ["id", "type"] {
        if let Some(v) = fragment.get(key).filter(|v| !v.is_null()) {
            call[key] = v.clone();
        }
    }
    if let Some(f) = fragment.get("function") {
        for key in ["name", "arguments"] {
            if let Some(piece) = f.get(key).and_then(Value::as_str) {
                append(&mut call["function"], key, piece);
            }
        }
    }
    Ok(())
}

fn gemini(chunks: &[Value]) -> Result<Value> {
    let mut out = json!({});
    let mut parts: Vec<Value> = Vec::new();
    let mut candidate = json!({"content": {"role": "model"}});
    for chunk in chunks {
        if let Some(error) = chunk.get("error") {
            return Err(broken(&format!("the stream ended in an error: {error}")));
        }
        for key in [
            "usageMetadata",
            "modelVersion",
            "responseId",
            "promptFeedback",
        ] {
            if let Some(v) = chunk.get(key) {
                out[key] = v.clone();
            }
        }
        let Some(c) = chunk.get("candidates").and_then(|c| c.get(0)) else {
            continue;
        };
        if let Some(obj) = c.as_object() {
            for (k, v) in obj {
                if k != "content" {
                    candidate[k] = v.clone();
                }
            }
        }
        for part in c
            .pointer("/content/parts")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let joins = |last: &Value| {
                last.get("text").is_some()
                    && part.get("text").is_some()
                    && last.get("thought") == part.get("thought")
            };
            match parts.last_mut() {
                Some(last) if joins(last) => {
                    let piece = part.get("text").and_then(Value::as_str).unwrap_or_default();
                    append(last, "text", piece);
                    if let Some(sig) = part.get("thoughtSignature") {
                        last["thoughtSignature"] = sig.clone();
                    }
                }
                _ => parts.push(part.clone()),
            }
        }
    }
    if chunks.is_empty() {
        return Err(broken("the stream held no response"));
    }
    candidate["content"]["parts"] = Value::Array(parts);
    out["candidates"] = json!([candidate]);
    Ok(out)
}

fn anthropic_stream(body: &Value) -> String {
    let mut out = String::new();
    let mut send = |name: &str, data: Value| {
        out.push_str(&format!("event: {name}\ndata: {data}\n\n"));
    };
    let mut start = body.clone();
    start["content"] = json!([]);
    start["stop_reason"] = Value::Null;
    start["stop_sequence"] = Value::Null;
    send(
        "message_start",
        json!({"type": "message_start", "message": start}),
    );
    for (i, block) in body
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
    {
        let kind = block
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let mut opening = block.clone();
        let delta = match kind {
            "text" => {
                opening["text"] = json!("");
                Some(json!({"type": "text_delta", "text": block["text"]}))
            }
            "thinking" => {
                opening["thinking"] = json!("");
                opening["signature"] = json!("");
                Some(json!({"type": "thinking_delta", "thinking": block["thinking"]}))
            }
            "tool_use" | "server_tool_use" => {
                opening["input"] = json!({});
                Some(
                    json!({"type": "input_json_delta", "partial_json": block["input"].to_string()}),
                )
            }
            _ => None,
        };
        send(
            "content_block_start",
            json!({"type": "content_block_start", "index": i, "content_block": opening}),
        );
        if let Some(delta) = delta {
            send(
                "content_block_delta",
                json!({"type": "content_block_delta", "index": i, "delta": delta}),
            );
        }
        if let Some(sig) = block.get("signature").filter(|_| kind == "thinking") {
            send(
                "content_block_delta",
                json!({"type": "content_block_delta", "index": i,
                "delta": {"type": "signature_delta", "signature": sig}}),
            );
        }
        send(
            "content_block_stop",
            json!({"type": "content_block_stop", "index": i}),
        );
    }
    send(
        "message_delta",
        json!({"type": "message_delta",
        "delta": {"stop_reason": body["stop_reason"], "stop_sequence": body["stop_sequence"]},
        "usage": body.get("usage").cloned().unwrap_or_else(|| json!({}))}),
    );
    send("message_stop", json!({"type": "message_stop"}));
    out
}

fn openai_stream(body: &Value) -> String {
    let mut out = String::new();
    let mut send = |data: Value| out.push_str(&format!("data: {data}\n\n"));
    let head = |choices: Value| {
        let mut chunk = json!({"object": "chat.completion.chunk", "choices": choices});
        for key in ["id", "model", "created", "system_fingerprint"] {
            if let Some(v) = body.get(key) {
                chunk[key] = v.clone();
            }
        }
        chunk
    };
    for (i, choice) in body
        .get("choices")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
    {
        let mut delta = choice.get("message").cloned().unwrap_or_else(|| json!({}));
        if let Some(Value::Array(calls)) = delta.get_mut("tool_calls") {
            for (n, call) in calls.iter_mut().enumerate() {
                call["index"] = json!(n);
            }
        }
        send(head(
            json!([{"index": i, "delta": delta, "finish_reason": null}]),
        ));
        send(head(
            json!([{"index": i, "delta": {}, "finish_reason": choice["finish_reason"]}]),
        ));
    }
    if let Some(usage) = body.get("usage") {
        let mut tail = head(json!([]));
        tail["usage"] = usage.clone();
        send(tail);
    }
    out.push_str("data: [DONE]\n\n");
    out
}

/// A Responses body as its event stream: each item opened, its text or
/// arguments in one delta, closed, then the response's closing event.
fn responses_stream(body: &Value) -> String {
    let mut out = String::new();
    let mut seq = 0u64;
    let mut send = |mut data: Value| {
        data["sequence_number"] = json!(seq);
        seq += 1;
        let name = data["type"].as_str().unwrap_or_default().to_string();
        out.push_str(&format!("event: {name}\ndata: {data}\n\n"));
    };
    let mut opening = body.clone();
    opening["status"] = json!("in_progress");
    opening["output"] = json!([]);
    send(json!({"type": "response.created", "response": opening}));
    let items = body.get("output").and_then(Value::as_array);
    for (at, item) in items.into_iter().flatten().enumerate() {
        let id = item.get("id").cloned().unwrap_or(Value::Null);
        let kind = item.get("type").and_then(Value::as_str).unwrap_or_default();
        let mut added = item.clone();
        match kind {
            "message" => added["content"] = json!([]),
            "function_call" => added["arguments"] = json!(""),
            _ => {}
        }
        send(json!({"type": "response.output_item.added", "output_index": at, "item": added}));
        if kind == "message" {
            let parts = item.get("content").and_then(Value::as_array);
            for (n, part) in parts.into_iter().flatten().enumerate() {
                let at_part = json!({"output_index": at, "item_id": id, "content_index": n});
                let mut empty = part.clone();
                let text = part.get("text").and_then(Value::as_str);
                if text.is_some() {
                    empty["text"] = json!("");
                }
                let event = |kind: &str, extra: Value| {
                    let mut e = at_part.clone();
                    e["type"] = json!(kind);
                    merge(&mut e, extra.as_object().unwrap_or(&Map::new()));
                    e
                };
                send(event("response.content_part.added", json!({"part": empty})));
                if let Some(text) = text {
                    send(event("response.output_text.delta", json!({"delta": text})));
                    send(event("response.output_text.done", json!({"text": text})));
                }
                send(event("response.content_part.done", json!({"part": part})));
            }
        } else if kind == "function_call" {
            let args = item.get("arguments").cloned().unwrap_or(json!(""));
            send(json!({"type": "response.function_call_arguments.delta",
                "output_index": at, "item_id": id, "delta": args}));
            send(json!({"type": "response.function_call_arguments.done",
                "output_index": at, "item_id": id, "arguments": args}));
        }
        send(json!({"type": "response.output_item.done", "output_index": at, "item": item}));
    }
    let closing = match body.get("status").and_then(Value::as_str) {
        Some("incomplete") => "response.incomplete",
        _ => "response.completed",
    };
    send(json!({"type": closing, "response": body}));
    out
}

/// A part's `index`, 0 when it names none.
fn index(v: &Value) -> usize {
    v.get("index")
        .and_then(Value::as_u64)
        .and_then(|i| usize::try_from(i).ok())
        .unwrap_or(0)
}

/// A part's `index`, refused at `bound` or past it: a stream of `bound`
/// events starts fewer parts than that.
fn bounded(v: &Value, bound: usize) -> Result<usize> {
    let at = index(v);
    if at < bound {
        Ok(at)
    } else {
        Err(broken(&format!(
            "a part's `index` {at} is past the stream's {bound} events"
        )))
    }
}

/// The number at `key`, 0 when absent.
fn index_of(v: &Value, key: &str) -> usize {
    v.get(key)
        .and_then(Value::as_u64)
        .and_then(|i| usize::try_from(i).ok())
        .unwrap_or(0)
}

/// Appends `piece` to the string at `key`, starting it when absent or null.
fn append(v: &mut Value, key: &str, piece: &str) {
    match v.get_mut(key) {
        Some(Value::String(s)) => s.push_str(piece),
        _ => v[key] = Value::String(piece.to_string()),
    }
}

fn push(v: &mut Value, key: &str, item: Value) {
    match v.get_mut(key) {
        Some(Value::Array(a)) => a.push(item),
        _ => v[key] = json!([item]),
    }
}

/// Copies every field of `from` over `into`.
fn merge(into: &mut Value, from: &Map<String, Value>) {
    for (k, v) in from {
        into[k] = v.clone();
    }
}

#[cfg(test)]
mod lean_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canon::{Block, CallIds};
    use crate::noise::Noise;
    use crate::wire::Response;

    fn sse(events: &[(&str, Value)]) -> String {
        events
            .iter()
            .map(|(name, data)| format!("event: {name}\r\ndata: {data}\r\n\r\n"))
            .collect()
    }

    fn read(format: Format, body: &Value) -> Response {
        format
            .response(body, &mut CallIds::default(), &Noise::none())
            .unwrap()
    }

    /// Text in two deltas, then a tool call whose input is cut mid-JSON.
    fn anthropic_stream_fixture() -> String {
        sse(&[
            (
                "message_start",
                json!({"type": "message_start", "message": {"id": "msg_1", "type": "message",
                "role": "assistant", "model": "m", "content": [], "stop_reason": null,
                "usage": {"input_tokens": 12, "output_tokens": 1}}}),
            ),
            ("ping", json!({"type": "ping"})),
            (
                "content_block_start",
                json!({"type": "content_block_start", "index": 0,
                "content_block": {"type": "text", "text": ""}}),
            ),
            (
                "content_block_delta",
                json!({"type": "content_block_delta", "index": 0,
                "delta": {"type": "text_delta", "text": "Let me "}}),
            ),
            (
                "content_block_delta",
                json!({"type": "content_block_delta", "index": 0,
                "delta": {"type": "text_delta", "text": "look."}}),
            ),
            (
                "content_block_stop",
                json!({"type": "content_block_stop", "index": 0}),
            ),
            (
                "content_block_start",
                json!({"type": "content_block_start", "index": 1,
                "content_block": {"type": "tool_use", "id": "toolu_1", "name": "ls", "input": {}}}),
            ),
            (
                "content_block_delta",
                json!({"type": "content_block_delta", "index": 1,
                "delta": {"type": "input_json_delta", "partial_json": "{\"pa"}}),
            ),
            (
                "content_block_delta",
                json!({"type": "content_block_delta", "index": 1,
                "delta": {"type": "input_json_delta", "partial_json": "th\": \"/tmp\"}"}}),
            ),
            (
                "content_block_stop",
                json!({"type": "content_block_stop", "index": 1}),
            ),
            (
                "message_delta",
                json!({"type": "message_delta",
                "delta": {"stop_reason": "tool_use", "stop_sequence": null},
                "usage": {"output_tokens": 30}}),
            ),
            ("message_stop", json!({"type": "message_stop"})),
        ])
    }

    #[test]
    fn an_anthropic_stream_adds_up_to_its_message() {
        let body = assemble(Format::Anthropic, anthropic_stream_fixture().as_bytes()).unwrap();
        assert_eq!(body["content"][0]["text"], "Let me look.");
        assert_eq!(body["content"][1]["input"], json!({"path": "/tmp"}));
        assert_eq!(body["stop_reason"], "tool_use");
        assert_eq!(
            body["usage"],
            json!({"input_tokens": 12, "output_tokens": 30})
        );
        let r = read(Format::Anthropic, &body);
        assert_eq!(r.message.blocks.len(), 2);
        assert_eq!(r.usage.output, 30);
    }

    #[test]
    fn an_openai_stream_adds_up_to_its_completion() {
        let chunk = |delta: Value, finish: Value| {
            format!(
                "data: {}\n\n",
                json!({"id": "c1", "model": "m", "object": "chat.completion.chunk",
                "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]})
            )
        };
        let stream = [
            chunk(json!({"role": "assistant", "content": ""}), Value::Null),
            chunk(json!({"content": "Run"}), Value::Null),
            chunk(json!({"content": "ning."}), Value::Null),
            chunk(
                json!({"tool_calls": [{"index": 0, "id": "call_1", "type": "function",
                "function": {"name": "calc", "arguments": ""}}]}),
                Value::Null,
            ),
            chunk(
                json!({"tool_calls": [{"index": 0, "function": {"arguments": "{\"a\":"}}]}),
                Value::Null,
            ),
            chunk(
                json!({"tool_calls": [{"index": 0, "function": {"arguments": " 1}"}}]}),
                Value::Null,
            ),
            chunk(json!({}), json!("tool_calls")),
            format!(
                "data: {}\n\n",
                json!({"id": "c1", "choices": [],
                "usage": {"prompt_tokens": 5, "completion_tokens": 3}})
            ),
            "data: [DONE]\n\n".to_string(),
        ]
        .concat();
        let body = assemble(Format::OpenAi, stream.as_bytes()).unwrap();
        let message = &body["choices"][0]["message"];
        assert_eq!(message["content"], "Running.");
        assert_eq!(
            message["tool_calls"][0]["function"]["arguments"],
            "{\"a\": 1}"
        );
        assert_eq!(body["choices"][0]["finish_reason"], "tool_calls");
        let r = read(Format::OpenAi, &body);
        let Block::ToolUse { input, .. } = &r.message.blocks[1] else {
            panic!("{r:?}")
        };
        assert_eq!(input, r#"{"a":1}"#);
        assert_eq!(r.usage.output, 3);
    }

    #[test]
    fn a_gemini_stream_joins_its_text_and_keeps_the_last_usage() {
        let chunk = |parts: Value, extra: Value| {
            let mut c = json!({"candidates": [{"content": {"role": "model", "parts": parts}}],
                "modelVersion": "g-1", "responseId": "r1"});
            if let Some(obj) = extra.as_object() {
                for (k, v) in obj {
                    if k == "finishReason" {
                        c["candidates"][0][k] = v.clone();
                    } else {
                        c[k] = v.clone();
                    }
                }
            }
            c
        };
        let chunks = [
            chunk(json!([{"text": "thinking", "thought": true}]), json!({})),
            chunk(json!([{"text": "Hi "}]), json!({})),
            chunk(
                json!([{"text": "there"}, {"functionCall": {"name": "f", "args": {}}}]),
                json!({"finishReason": "STOP", "usageMetadata": {"promptTokenCount": 4, "candidatesTokenCount": 2}}),
            ),
        ];
        let as_sse: String = chunks
            .iter()
            .map(|c| format!("data: {c}\r\n\r\n"))
            .collect();
        let as_array = Value::Array(chunks.to_vec()).to_string();
        let a = assemble(Format::Gemini, as_sse.as_bytes()).unwrap();
        let b = assemble(Format::Gemini, as_array.as_bytes()).unwrap();
        assert_eq!(a, b, "the SSE and the array form add up alike");
        let parts = &a["candidates"][0]["content"]["parts"];
        assert_eq!(parts.as_array().unwrap().len(), 3, "thought, text, call");
        assert_eq!(parts[1]["text"], "Hi there");
        assert_eq!(a["candidates"][0]["finishReason"], "STOP");
        assert_eq!(read(Format::Gemini, &a).usage.output, 2);
    }

    #[test]
    fn a_part_index_past_the_stream_is_refused_not_allocated() {
        let far = 1u64 << 40;
        let anthropic = sse(&[
            (
                "message_start",
                json!({"type": "message_start", "message": {"role": "assistant"}}),
            ),
            (
                "content_block_start",
                json!({"type": "content_block_start", "index": far,
                "content_block": {"type": "text", "text": ""}}),
            ),
        ]);
        let chunk = |c: Value| format!("data: {}\n\n", json!({"choices": [c]}));
        let choice = chunk(json!({"index": far, "delta": {"content": "x"}}));
        let call = chunk(json!({"index": 0, "delta": {"tool_calls": [{"index": far}]}}));
        for (format, stream) in [
            (Format::Anthropic, anthropic),
            (Format::OpenAi, choice),
            (Format::OpenAi, call),
        ] {
            let err = assemble(format, stream.as_bytes()).unwrap_err();
            assert!(err.to_string().contains("index"), "{err}");
        }
    }

    #[test]
    fn a_bare_carriage_return_ends_a_line() {
        let got = events("event: a\rdata: 1\r\rdata: 2\r\n\r\ndata: 3\n\n");
        let got: Vec<_> = got
            .iter()
            .map(|e| (e.name.as_deref(), e.data.as_str()))
            .collect();
        assert_eq!(got, [(Some("a"), "1"), (None, "2"), (None, "3")]);
    }

    #[test]
    fn playback_adds_up_to_what_was_recorded() {
        let anthropic = assemble(Format::Anthropic, anthropic_stream_fixture().as_bytes()).unwrap();
        let openai = json!({"id": "c1", "model": "m", "object": "chat.completion",
            "choices": [{"index": 0, "finish_reason": "tool_calls", "message": {"role": "assistant",
                "content": "Sure.", "tool_calls": [{"id": "call_1", "type": "function",
                    "function": {"name": "calc", "arguments": "{\"a\":1}"}}]}}],
            "usage": {"prompt_tokens": 5, "completion_tokens": 3}});
        let gemini = json!({"candidates": [{"content": {"role": "model", "parts": [{"text": "hi"}]},
            "finishReason": "STOP"}], "usageMetadata": {"promptTokenCount": 1}});
        for (format, body) in [
            (Format::Anthropic, anthropic),
            (Format::OpenAi, openai),
            (Format::Responses, responses_body()),
            (Format::Gemini, gemini),
        ] {
            for sse in [true, false] {
                let played = playback(format, &body, sse);
                let back = assemble(format, played.as_bytes()).unwrap();
                assert_eq!(
                    read(format, &back),
                    read(format, &body),
                    "{format:?} sse={sse}"
                );
            }
        }
    }

    fn responses_body() -> Value {
        json!({"id": "resp_1", "object": "response", "model": "m", "status": "completed",
            "output": [
                {"type": "reasoning", "id": "rs_1", "summary": []},
                {"type": "message", "id": "msg_1", "role": "assistant", "status": "completed",
                    "content": [{"type": "output_text", "text": "Sure.", "annotations": []}]},
                {"type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "calc",
                    "arguments": "{\"a\":1}", "status": "completed"}
            ],
            "usage": {"input_tokens": 5, "output_tokens": 3}})
    }

    #[test]
    fn a_responses_stream_adds_up_to_its_closing_response() {
        let body = responses_body();
        let played = playback(Format::Responses, &body, true);
        assert!(played.starts_with("event: response.created\n"));
        assert!(played.contains("event: response.output_text.delta\n"));
        assert!(played.contains("\"delta\":\"{\\\"a\\\":1}\""), "{played}");
        assert_eq!(
            assemble(Format::Responses, played.as_bytes()).unwrap(),
            body
        );
        let mut cut = body.clone();
        cut["status"] = json!("incomplete");
        assert!(playback(Format::Responses, &cut, true).contains("event: response.incomplete\n"));
    }

    #[test]
    fn a_responses_stream_whose_close_has_no_output_takes_the_finished_items() {
        let item = |at: usize, text: &str| {
            json!({"type": "response.output_item.done", "output_index": at,
                "item": {"type": "message", "role": "assistant",
                    "content": [{"type": "output_text", "text": text}]}})
        };
        let stream: String = [
            item(1, "b"),
            item(0, "a"),
            json!({"type": "response.completed", "response": {"id": "r", "output": []}}),
        ]
        .iter()
        .map(|d| format!("data: {d}\n\n"))
        .collect();
        let body = assemble(Format::Responses, stream.as_bytes()).unwrap();
        assert_eq!(body["output"][0]["content"][0]["text"], "a");
        assert_eq!(body["output"][1]["content"][0]["text"], "b");
        for failed in [
            json!({"type": "error", "message": "x"}),
            json!({"type": "response.failed", "response": {"id": "r"}}),
        ] {
            let text = format!("data: {failed}\n\n");
            assert!(assemble(Format::Responses, text.as_bytes()).is_err());
        }
        assert!(assemble(Format::Responses, b"").is_err());
    }

    #[test]
    fn a_thinking_block_plays_back_with_its_signature() {
        let body = json!({"id": "m", "content": [{"type": "thinking", "thinking": "hm", "signature": "sig"},
            {"type": "text", "text": "ok"}], "stop_reason": "end_turn", "usage": {}});
        let back = assemble(
            Format::Anthropic,
            playback(Format::Anthropic, &body, true).as_bytes(),
        )
        .unwrap();
        assert_eq!(back["content"], body["content"]);
    }

    #[test]
    fn a_stream_that_errors_or_says_nothing_is_not_an_answer() {
        let failed = sse(&[(
            "error",
            json!({"type": "error", "error": {"type": "overloaded_error"}}),
        )]);
        assert!(assemble(Format::Anthropic, failed.as_bytes()).is_err());
        assert!(assemble(Format::Anthropic, b"").is_err());
        let failed = format!("data: {}\n\n", json!({"error": {"message": "x"}}));
        assert!(assemble(Format::OpenAi, failed.as_bytes()).is_err());
        assert!(assemble(Format::Gemini, b"").is_err());
        assert!(assemble(Format::Gemini, b"data: {not json}\n\n").is_err());
    }

    #[test]
    fn events_join_multi_line_data_and_skip_comments() {
        let parsed = events(": keep-alive\n\nevent: a\ndata: one\ndata: two\n\ndata: three");
        assert_eq!(
            parsed,
            [
                Event {
                    name: Some("a".into()),
                    data: "one\ntwo".into()
                },
                Event {
                    name: None,
                    data: "three".into()
                },
            ]
        );
    }
}
