//! CodeBuddy Code's raw API bodies, as `OTEL_LOG_RAW_API_BODIES` records them.
//!
//! A request body is the one sent, in whichever API the model speaks: Chat
//! Completions (`messages`) or Responses (`input`). Its answer is not a wire
//! body but CodeBuddy's own record of it: the `@openai/agents` output items, in
//! that SDK's camelCase (`callId`), with its usage (`inputTokens`, cached tokens
//! under `inputTokensDetails`). Those items are Responses items in all but
//! spelling, so they are read as one; no client ever received them, so they are
//! never served.
//!
//! `file:<dir>` mode writes Claude Code's layout — an `index.jsonl` naming each
//! call's request and response files — but whole requests, not threads. A
//! session's calls are split into conversations as the live recording splits
//! them: a call continues the conversation whose messages so far, its last
//! answer included, begin its own, and carries only what follows them.

use std::path::Path;

use serde_json::{Value, json};

use crate::canon::{CallIds, Message};
use crate::claude_code::{Exchange, Export, Skipped, Thread};
use crate::error::{Error, Result};
use crate::live::Format;
use crate::noise::Noise;
use crate::responses;
use crate::wire::Request;

/// The wire format a request body is in, by its shape.
pub fn format_of(request: &Value) -> std::result::Result<Format, String> {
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

/// Reads the export in `dir`, cleaning text with `noise`.
pub fn read(dir: &Path, noise: &Noise) -> Result<Export> {
    let path = dir.join("index.jsonl");
    let text = std::fs::read_to_string(&path).map_err(|source| Error::Io {
        path: path.clone(),
        source,
    })?;
    let mut entries = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let entry: Value = serde_json::from_str(line).map_err(|source| Error::Json {
            path: path.clone(),
            source,
        })?;
        entries.push(entry);
    }
    entries.sort_by_key(|e| field(e, "timestamp"));
    let mut export = Export {
        rules: noise.fingerprint(),
        ..Export::default()
    };
    let mut open: Vec<Open> = Vec::new();
    for entry in &entries {
        match exchange(dir, entry, noise) {
            Ok((whole, ex)) => place(
                &mut export,
                &mut open,
                &field(entry, "session_id"),
                whole,
                ex,
            ),
            Err(reason) => export.skipped.push(Skipped {
                request_id: field(entry, "request_id"),
                reason,
            }),
        }
    }
    Ok(export)
}

/// One call read whole: its full conversation, and the exchange it makes.
fn exchange(
    dir: &Path,
    entry: &Value,
    noise: &Noise,
) -> std::result::Result<(Request, Exchange), String> {
    let body = |key: &str| -> std::result::Result<Value, String> {
        let path = dir.join(field(entry, key));
        let text =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
    };
    let request_body = body("request_file")?;
    let record = body("response_file")?;
    let format = format_of(&request_body)?;
    let mut ids = CallIds::default();
    let whole = format
        .request(&request_body, &mut ids, noise)
        .map_err(|e| e.to_string())?;
    let response =
        responses::response(&wire_answer(&record), &mut ids, noise).map_err(|e| e.to_string())?;
    let exchange = Exchange {
        at: field(entry, "timestamp"),
        request_id: Some(field(entry, "request_id"))
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| field(&record, "request_id")),
        message_id: field(&record, "id"),
        request: whole.clone(),
        response,
    };
    Ok((whole, exchange))
}

/// A conversation still open to a call that continues it.
pub(crate) struct Open {
    thread: usize,
    session: String,
    so_far: Vec<Message>,
}

/// Adds a call to the conversation of its session it continues, else to a new one.
pub(crate) fn place(
    export: &mut Export,
    open: &mut Vec<Open>,
    session: &str,
    whole: Request,
    mut ex: Exchange,
) {
    let continued = open
        .iter_mut()
        .filter(|o| o.session == session && whole.messages.starts_with(&o.so_far))
        .max_by_key(|o| o.so_far.len());
    let at = match continued {
        Some(o) => {
            let held = o.so_far.len();
            ex.request.messages = whole.messages[held..].to_vec();
            ex.request.rules = whole.rules[held..].to_vec();
            o
        }
        None => {
            export.threads.push(Thread {
                session: session.to_string(),
                exchanges: Vec::new(),
            });
            open.push(Open {
                thread: export.threads.len() - 1,
                session: session.to_string(),
                so_far: Vec::new(),
            });
            open.last_mut().expect("just pushed")
        }
    };
    at.so_far = whole.messages;
    at.so_far.push(ex.response.message.clone());
    export.threads[at.thread].exchanges.push(ex);
}

fn field(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canon::{Block, CallIds};
    use crate::noise::Noise;
    use crate::{openai, responses};

    /// Writes one call of `session` into `dir` and its index.
    fn write_call(dir: &Path, n: usize, session: &str, request: &Value, answer: &Value) {
        use std::io::Write as _;
        let id = format!("b{n}");
        std::fs::write(dir.join(format!("{id}.request.json")), request.to_string()).unwrap();
        std::fs::write(dir.join(format!("{id}.response.json")), answer.to_string()).unwrap();
        let line = json!({"timestamp": format!("2026-12-10T10:00:0{n}.000Z"),
            "session_id": session, "root_session_id": "root", "query_source": "main",
            "model": "m", "request_id": format!("req_{n}"), "message_id": id,
            "request_file": format!("{id}.request.json"),
            "response_file": format!("{id}.response.json")});
        let mut index = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("index.jsonl"))
            .unwrap();
        writeln!(index, "{line}").unwrap();
    }

    fn text_answer(id: &str, text: &str) -> Value {
        json!({"id": id, "request_id": "x", "model": "m", "output": [{"type": "message",
            "role": "assistant", "content": [{"type": "output_text", "text": text}]}],
            "usage": {"inputTokens": 3, "outputTokens": 1}})
    }

    #[test]
    fn a_files_export_splits_each_session_into_its_conversations() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let system = json!({"role": "system", "content": "be brief"});
        let task = json!({"role": "user", "content": "list"});
        let call = json!({"id": "resp_1", "request_id": "r", "model": "m", "output": [
            {"type": "function_call", "callId": "call_1", "name": "ls", "arguments": "{}"}],
            "usage": {"inputTokens": 5, "outputTokens": 2}});
        write_call(
            d,
            1,
            "s1",
            &json!({"model": "m", "messages": [system, task]}),
            &call,
        );
        write_call(
            d,
            2,
            "s1",
            &json!({"model": "m", "messages": [{"role": "user", "content": "other task"}]}),
            &text_answer("resp_9", "sure"),
        );
        write_call(
            d,
            3,
            "s1",
            &json!({"model": "m", "messages": [system, task,
            {"role": "assistant", "content": null, "tool_calls": [{"id": "call_1", "type": "function",
                "function": {"name": "ls", "arguments": "{}"}}]},
            {"role": "tool", "tool_call_id": "call_1", "content": "a.txt"}]}),
            &text_answer("resp_2", "a.txt"),
        );
        write_call(
            d,
            4,
            "s2",
            &json!({"model": "m", "messages": [system, task]}),
            &call,
        );
        std::fs::remove_file(d.join("b4.response.json")).unwrap();

        let export = read(d, &Noise::none()).unwrap();
        assert_eq!(
            export.threads.len(),
            2,
            "the second task is a conversation of its own"
        );
        let main = &export.threads[0];
        assert_eq!(main.session, "s1");
        assert_eq!(main.exchanges.len(), 2);
        assert_eq!(main.exchanges[0].request.messages.len(), 1);
        assert!(main.exchanges[0].request.system.is_some());
        assert_eq!(
            main.exchanges[1].request.messages.len(),
            1,
            "only the tool result is new"
        );
        assert_eq!(main.exchanges[1].request.rules.len(), 1);
        assert_eq!(main.exchanges[1].request_id, "req_3");
        assert_eq!(main.exchanges[1].message_id, "resp_2");
        assert_eq!(
            export.threads[1].exchanges[0].response.message.blocks.len(),
            1
        );
        assert_eq!(export.skipped.len(), 1);
        assert_eq!(export.skipped[0].request_id, "req_4");
        assert!(export.skipped[0].reason.contains("b4.response.json"));
    }

    #[test]
    fn a_files_export_without_an_index_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let err = read(dir.path(), &Noise::none()).unwrap_err().to_string();
        assert!(err.contains("index.jsonl"), "{err}");
    }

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
