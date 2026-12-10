//! The Vercel AI SDK's telemetry spans: how OpenCode reports its model calls.
//!
//! Each provider call is one span — `ai.streamText.doStream`, or
//! `ai.generateText.doGenerate` — that holds the whole call: the prompt in the
//! SDK's own message format (`ai.prompt.messages`), the tools, and the step's
//! answer as text, tool calls and usage. No wire body is among them, so a call
//! is read into Anthropic Messages, whose shape the SDK's prompt follows, and
//! is never served. The span's provider names the API the call was made in.

use dr_strange_core::time::epoch_ms_to_rfc3339;
use serde_json::{Map, Value, json};

use crate::anthropic;
use crate::canon::CallIds;
use crate::live::Format;
use crate::mirror::{Rebuilt, Refused, Taken};
use crate::noise::Noise;
use crate::otlp::{Attributes, Span};

/// The spans that each hold one provider call.
pub const CALL_SPANS: [&str; 2] = ["ai.streamText.doStream", "ai.generateText.doGenerate"];

/// The calls among a traces export's spans.
pub fn calls(spans: &[Span], noise: &Noise) -> Taken {
    let mut taken = Taken::default();
    let mut ordered: Vec<&Span> = spans
        .iter()
        .filter(|s| CALL_SPANS.contains(&s.name.as_str()))
        .collect();
    ordered.sort_by_key(|s| s.end_ms);
    for span in ordered {
        match call(span, noise) {
            Ok(call) => taken.calls.push(call),
            Err(reason) => taken.refused.push(Refused {
                id: span.span_id.clone(),
                reason,
            }),
        }
    }
    taken
}

/// The API a provider id names; an OpenAI-compatible one where none is named.
pub fn format_of(provider: &str) -> Format {
    if provider.starts_with("anthropic") || provider.ends_with(".messages") {
        Format::Anthropic
    } else if provider.ends_with(".responses") {
        Format::Responses
    } else if provider.starts_with("google") || provider.starts_with("vertex") {
        Format::Gemini
    } else {
        Format::OpenAi
    }
}

fn call(span: &Span, noise: &Noise) -> Result<Rebuilt, String> {
    let a = &span.attributes;
    let prompt: Value = match a.get("ai.prompt.messages").and_then(Value::as_str) {
        Some(text) => serde_json::from_str(text).map_err(|e| format!("its prompt: {e}"))?,
        None => return Err("it carries no prompt; telemetry's recordInputs is off".into()),
    };
    let tools = a
        .get("ai.prompt.tools")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|t| match t {
            Value::String(s) => serde_json::from_str(s).map_err(|e| format!("a tool: {e}")),
            other => Ok(other.clone()),
        })
        .collect::<Result<Vec<Value>, String>>()?;
    let mut ids = CallIds::default();
    let request = anthropic::request(
        &request_body(&prompt, tools, text(a, "ai.model.id"))?,
        &mut ids,
        noise,
    )
    .map_err(|e| e.to_string())?;
    let response =
        anthropic::response(&response_body(a)?, &mut ids, noise).map_err(|e| e.to_string())?;
    Ok(Rebuilt {
        format: format_of(&text(a, "ai.model.provider")),
        request,
        response,
        raw: None,
        request_id: text(a, "ai.response.id"),
        at: epoch_ms_to_rfc3339(span.end_ms),
        session: text(a, "ai.telemetry.metadata.sessionId"),
    })
}

/// The prompt as an Anthropic Messages request: leading system messages become
/// its `system`, and each `tool` message a user message of tool results.
fn request_body(prompt: &Value, tools: Vec<Value>, model: String) -> Result<Value, String> {
    let messages = prompt.as_array().ok_or("its prompt is not a list")?;
    let lead = messages
        .iter()
        .take_while(|m| m.get("role").and_then(Value::as_str) == Some("system"))
        .count();
    let system: Vec<Value> = messages[..lead]
        .iter()
        .map(|m| json!({"type": "text", "text": text(m, "content")}))
        .collect();
    let mut out = Vec::new();
    for m in &messages[lead..] {
        let role = m.get("role").and_then(Value::as_str).unwrap_or_default();
        let content = match m.get("content") {
            Some(Value::String(s)) => vec![json!({"type": "text", "text": s})],
            Some(Value::Array(parts)) => parts.iter().map(part).collect(),
            _ => return Err(format!("a {role} message has no content")),
        };
        let role = match role {
            "tool" => "user",
            "user" | "assistant" | "system" => role,
            other => return Err(format!("a message has role {other:?}")),
        };
        out.push(json!({"role": role, "content": content}));
    }
    let mut body = Map::new();
    body.insert("model".into(), Value::String(model));
    if !system.is_empty() {
        body.insert("system".into(), Value::Array(system));
    }
    body.insert("messages".into(), Value::Array(out));
    body.insert("tools".into(), Value::Array(tools));
    Ok(Value::Object(body))
}

/// One prompt part as an Anthropic content block.
fn part(p: &Value) -> Value {
    match p.get("type").and_then(Value::as_str).unwrap_or_default() {
        "text" => json!({"type": "text", "text": text(p, "text")}),
        "reasoning" => json!({"type": "thinking", "thinking": text(p, "text")}),
        "tool-call" => json!({"type": "tool_use", "id": text(p, "toolCallId"),
            "name": text(p, "toolName"), "input": input(p.get("input"))}),
        "tool-result" => {
            let output = p.get("output").unwrap_or(&Value::Null);
            let kind = output
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let content = match kind {
                "execution-denied" => output.get("reason").cloned().unwrap_or(json!("denied")),
                _ => output.get("value").cloned().unwrap_or(Value::Null),
            };
            json!({"type": "tool_result", "tool_use_id": text(p, "toolCallId"),
                "is_error": kind.starts_with("error") || kind == "execution-denied",
                "content": content})
        }
        _ => p.clone(),
    }
}

/// The step's answer as an Anthropic Messages response.
fn response_body(a: &Attributes) -> Result<Value, String> {
    let mut content = Vec::new();
    let answer = text(a, "ai.response.text");
    if !answer.is_empty() {
        content.push(json!({"type": "text", "text": answer}));
    }
    if let Some(calls) = a.get("ai.response.toolCalls").and_then(Value::as_str) {
        let calls: Vec<Value> =
            serde_json::from_str(calls).map_err(|e| format!("its tool calls: {e}"))?;
        content.extend(calls.iter().map(|c| {
            json!({"type": "tool_use", "id": text(c, "toolCallId"),
                "name": text(c, "toolName"), "input": input(c.get("input"))})
        }));
    }
    if content.is_empty() && !a.contains_key("ai.response.finishReason") {
        return Err("it carries no answer; the call did not finish".into());
    }
    let count = |key: &str| a.get(key).and_then(Value::as_u64);
    let read = count("ai.usage.inputTokenDetails.cacheReadTokens")
        .or_else(|| count("ai.usage.cachedInputTokens"))
        .unwrap_or(0);
    let write = count("ai.usage.inputTokenDetails.cacheWriteTokens").unwrap_or(0);
    let input = count("ai.usage.inputTokenDetails.noCacheTokens").unwrap_or_else(|| {
        count("ai.usage.inputTokens")
            .unwrap_or(0)
            .saturating_sub(read + write)
    });
    Ok(json!({
        "id": text(a, "ai.response.id"),
        "model": text(a, "ai.response.model"),
        "stop_reason": text(a, "ai.response.finishReason"),
        "content": content,
        "usage": {
            "input_tokens": input,
            "output_tokens": count("ai.usage.outputTokens").unwrap_or(0),
            "cache_read_input_tokens": read,
            "cache_creation_input_tokens": write,
        },
    }))
}

/// A tool call's input: an object, or the JSON text of one.
fn input(v: Option<&Value>) -> Value {
    match v {
        Some(Value::String(s)) => serde_json::from_str(s).unwrap_or_else(|_| json!(s)),
        Some(v) => v.clone(),
        None => json!({}),
    }
}

fn text(v: &(impl Get + ?Sized), key: &str) -> String {
    v.field(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// A field of a JSON object, whether held as span attributes or as a value.
trait Get {
    fn field(&self, key: &str) -> Option<&Value>;
}

impl Get for Attributes {
    fn field(&self, key: &str) -> Option<&Value> {
        self.get(key)
    }
}

impl Get for Value {
    fn field(&self, key: &str) -> Option<&Value> {
        self.get(key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canon::Block;

    fn span(name: &str, end_ms: i64, attributes: Value) -> Span {
        Span {
            name: name.into(),
            trace_id: String::new(),
            span_id: format!("s{end_ms}"),
            parent_id: String::new(),
            start_ms: 0,
            end_ms,
            attributes: attributes.as_object().cloned().unwrap(),
            events: Vec::new(),
            origin: Default::default(),
        }
    }

    fn step(end_ms: i64, prompt: &Value, answer: Value) -> Span {
        let mut attributes = json!({
            "ai.model.provider": "anthropic.messages", "ai.model.id": "m",
            "ai.prompt.messages": prompt.to_string(),
            "ai.prompt.tools": [json!({"type": "function", "name": "ls",
                "inputSchema": {"type": "object"}}).to_string()],
            "ai.response.id": format!("r{end_ms}"), "ai.response.model": "m",
            "ai.telemetry.metadata.sessionId": "ses_1",
            "ai.usage.inputTokens": 100, "ai.usage.outputTokens": 7,
            "ai.usage.inputTokenDetails.noCacheTokens": 30,
            "ai.usage.inputTokenDetails.cacheReadTokens": 70});
        attributes
            .as_object_mut()
            .unwrap()
            .extend(answer.as_object().cloned().unwrap());
        span("ai.streamText.doStream", end_ms, attributes)
    }

    #[test]
    fn each_call_span_is_a_whole_call_whose_answer_the_next_prompt_repeats() {
        let first = json!([
            {"role": "system", "content": "be brief"},
            {"role": "system", "content": "env"},
            {"role": "user", "content": [{"type": "text", "text": "list"}]}]);
        let call = json!({"type": "tool-call", "toolCallId": "t1", "toolName": "ls",
            "input": {"path": "."}});
        let mut second = first.as_array().unwrap().clone();
        second.push(json!({"role": "assistant", "content": [
            {"type": "reasoning", "text": "hm"},
            {"type": "text", "text": "Listing."}, call]}));
        second.push(json!({"role": "tool", "content": [{"type": "tool-result",
            "toolCallId": "t1", "toolName": "ls", "output": {"type": "text", "value": "a.txt"}}]}));
        let spans = [
            span("ai.streamText", 9, json!({})),
            step(
                2,
                &Value::Array(second),
                json!({"ai.response.text": "a.txt",
                "ai.response.finishReason": "stop"}),
            ),
            step(
                1,
                &first,
                json!({"ai.response.text": "Listing.",
                "ai.response.reasoning": "hm", "ai.response.finishReason": "tool-calls",
                "ai.response.toolCalls": json!([call]).to_string()}),
            ),
        ];
        let taken = calls(&spans, &Noise::none());
        assert!(taken.refused.is_empty(), "{:?}", taken.refused);
        let [one, two] = &taken.calls[..] else {
            panic!("{:?}", taken.calls)
        };
        assert_eq!(one.request_id, "r1", "in the order they were answered");
        assert_eq!(one.format, Format::Anthropic);
        assert_eq!(one.raw, None);
        assert_eq!(one.session, "ses_1");
        assert_eq!(one.request.tools.len(), 1);
        assert_eq!(one.request.system.as_ref().unwrap().blocks.len(), 2);
        assert_eq!(
            two.request.messages[1], one.response.message,
            "the answer and the next prompt's copy of it are one message"
        );
        assert!(matches!(
            two.request.messages[2].blocks[0],
            Block::ToolResult { .. }
        ));
        assert_eq!(one.response.usage.input, 30);
        assert_eq!(one.response.usage.cache_read, 70);
        assert_eq!(one.response.stop_reason.as_deref(), Some("tool-calls"));
    }

    #[test]
    fn a_span_without_its_prompt_or_its_answer_is_refused_and_saying_why() {
        let no_prompt = span("ai.generateText.doGenerate", 1, json!({}));
        let no_answer = span(
            "ai.streamText.doStream",
            2,
            json!({"ai.prompt.messages": "[]"}),
        );
        let taken = calls(&[no_prompt, no_answer], &Noise::none());
        assert!(taken.calls.is_empty());
        assert!(taken.refused[0].reason.contains("recordInputs"));
        assert!(taken.refused[1].reason.contains("did not finish"));
    }

    #[test]
    fn tool_results_of_every_kind_and_string_inputs_read() {
        let p = |output: Value| {
            part(&json!({"type": "tool-result", "toolCallId": "t",
            "output": output}))
        };
        assert_eq!(
            p(json!({"type": "error-text", "value": "boom"}))["is_error"],
            true
        );
        assert_eq!(
            p(json!({"type": "json", "value": {"a": 1}}))["content"]["a"],
            1
        );
        let denied = p(json!({"type": "execution-denied"}));
        assert_eq!(
            (denied["is_error"].clone(), denied["content"].clone()),
            (json!(true), json!("denied"))
        );
        assert_eq!(input(Some(&json!("{\"a\":1}")))["a"], 1);
        assert_eq!(input(Some(&json!("not json"))), json!("not json"));
        assert_eq!(input(None), json!({}));
    }

    #[test]
    fn a_provider_names_its_api() {
        assert_eq!(format_of("anthropic.messages"), Format::Anthropic);
        assert_eq!(format_of("openai.responses"), Format::Responses);
        assert_eq!(format_of("google.generative-ai"), Format::Gemini);
        assert_eq!(format_of("openrouter.chat"), Format::OpenAi);
    }
}
