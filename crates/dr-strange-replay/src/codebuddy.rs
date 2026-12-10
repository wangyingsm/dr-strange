//! CodeBuddy Code's raw API bodies, as `OTEL_LOG_RAW_API_BODIES` records them.
//!
//! A request body is the one sent, in whichever API the model speaks: Chat
//! Completions (`messages`) or Responses (`input`). Its answer is not a wire
//! body but CodeBuddy's own record of it: the `@openai/agents` output items, in
//! that SDK's camelCase (`callId`), with its usage (`inputTokens`, cached tokens
//! under `inputTokensDetails`). Those items are Responses items in all but
//! spelling, so they are read as one; no client ever received them, so they are
//! never served.

use serde_json::{Value, json};

use crate::live::Format;

/// The wire format a request body is in, by its shape.
pub fn format_of(request: &Value) -> Result<Format, String> {
    if request.get("messages").is_some() {
        Ok(Format::OpenAi)
    } else if request.get("input").is_some() {
        Ok(Format::Responses)
    } else {
        Err("its request is neither Chat Completions nor Responses".into())
    }
}

/// An answer record as the Responses body it stands for.
pub fn wire_answer(record: &Value) -> Value {
    let output: Vec<Value> = record
        .get("output")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|item| {
            let mut item = item.clone();
            if let Some(obj) = item.as_object_mut()
                && !obj.contains_key("call_id")
                && let Some(id) = obj.remove("callId")
            {
                obj.insert("call_id".into(), id);
            }
            item
        })
        .collect();
    let usage = record.get("usage").unwrap_or(&Value::Null);
    let details = usage.get("inputTokensDetails");
    let cached = details
        .and_then(|d| d.as_array().and_then(|a| a.first()).or(Some(d)))
        .and_then(|d| d.get("cached_tokens"))
        .cloned()
        .unwrap_or(json!(0));
    json!({
        "id": record.get("id").cloned().unwrap_or(Value::Null),
        "model": record.get("model").cloned().unwrap_or(Value::Null),
        "status": "completed",
        "output": output,
        "usage": {
            "input_tokens": usage.get("inputTokens").cloned().unwrap_or(json!(0)),
            "output_tokens": usage.get("outputTokens").cloned().unwrap_or(json!(0)),
            "input_tokens_details": {"cached_tokens": cached},
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canon::{Block, CallIds};
    use crate::noise::Noise;
    use crate::{openai, responses};

    #[test]
    fn a_request_names_its_format_by_shape() {
        assert_eq!(format_of(&json!({"messages": []})), Ok(Format::OpenAi));
        assert_eq!(format_of(&json!({"input": "hi"})), Ok(Format::Responses));
        assert!(format_of(&json!({"contents": []})).is_err());
    }

    #[test]
    fn an_answer_reads_as_the_call_the_next_request_replays() {
        let record = json!({"id": "resp_1", "request_id": "req_1", "model": "m",
            "started_at": 1, "attempt_no": 1,
            "output": [
                {"type": "reasoning", "content": [{"type": "input_text", "text": "hm"}]},
                {"type": "message", "role": "assistant", "status": "completed",
                    "content": [{"type": "output_text", "text": "Listing."}]},
                {"type": "function_call", "callId": "call_1", "name": "ls",
                    "arguments": "{\"path\":\".\"}", "status": "completed"}
            ],
            "usage": {"requests": 1, "inputTokens": 100, "outputTokens": 9, "totalTokens": 109,
                "inputTokensDetails": [{"cached_tokens": 60}]}});
        let wire = wire_answer(&record);
        let mut ids = CallIds::default();
        let noise = Noise::none();
        let answer = responses::response(&wire, &mut ids, &noise).unwrap();
        assert_eq!(answer.usage.input, 40);
        assert_eq!(answer.usage.cache_read, 60);
        assert_eq!(answer.model.as_deref(), Some("m"));
        let next = openai::request(
            &json!({"messages": [
                {"role": "user", "content": "list"},
                {"role": "assistant", "content": "Listing.", "tool_calls": [{"id": "call_1",
                    "type": "function", "function": {"name": "ls", "arguments": "{\"path\":\".\"}"}}]},
                {"role": "tool", "tool_call_id": "call_1", "content": "a.txt"}
            ]}),
            &mut ids,
            &noise,
        )
        .unwrap();
        assert_eq!(
            next.messages[1], answer.message,
            "the answer and the Chat Completions copy of it are one message"
        );
        assert!(matches!(
            next.messages[2].blocks[0],
            Block::ToolResult { .. }
        ));
    }

    #[test]
    fn usage_details_may_be_one_object_or_absent() {
        let one = wire_answer(&json!({"output": [], "usage": {"inputTokens": 5,
            "inputTokensDetails": {"cached_tokens": 2}}}));
        assert_eq!(one["usage"]["input_tokens_details"]["cached_tokens"], 2);
        let none = wire_answer(&json!({"output": []}));
        assert_eq!(none["usage"]["input_tokens"], 0);
        assert_eq!(none["usage"]["input_tokens_details"]["cached_tokens"], 0);
    }
}
