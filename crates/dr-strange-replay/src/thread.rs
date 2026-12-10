//! Threaded calls made whole. A threaded API's call names an earlier answer
//! and carries only what is new since: OpenAI Responses by
//! `previous_response_id`, Anthropic's thread form by `thread.type:
//! continue` with `previous_message_id`. A proxy that keeps each answered
//! call can rebuild the whole conversation, so a continue is recorded and
//! looked up as the full call it stands for.
//!
//! A replayed answer is given an id of its own ([`Threads::issue`]), since no
//! provider ever issued it. A continue of such an id cannot be sent on as it
//! came: [`Threaded::forward`] is then the whole call, made to stand alone.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};

use ahash::AHashMap;
use serde_json::{Value, json};

use crate::live::Format;

/// Answered calls kept for a continue to name, oldest let go first.
const HELD: usize = 1024;

/// One answered call: the whole request, the answer, and who issued its id.
#[derive(Debug, Clone)]
struct Held {
    whole: Value,
    answer: Value,
    issued: bool,
}

/// What a threaded call stands for.
#[derive(Debug, Clone, PartialEq)]
pub enum Threaded {
    /// Not a continue: the call is whole as it came.
    Whole,
    /// A continue of a held answer.
    Continued {
        /// The whole call it stands for.
        whole: Value,
        /// What to send a provider instead of the call, when the answer it
        /// continues was issued here and no provider knows its id.
        forward: Option<Value>,
    },
    /// A continue of an answer this proxy does not hold.
    Unknown(String),
}

/// The answered calls of threaded APIs, by answer id.
#[derive(Debug, Default)]
pub struct Threads {
    held: AHashMap<String, Held>,
    order: VecDeque<String>,
    issued: AtomicU64,
}

impl Threads {
    /// What a call in `format` stands for.
    pub fn resolve(&self, format: Format, body: &Value) -> Threaded {
        let Some(previous) = previous(format, body) else {
            return Threaded::Whole;
        };
        let Some(held) = self.held.get(previous) else {
            return Threaded::Unknown(previous.to_string());
        };
        let whole = compose(format, held, body);
        let forward = held.issued.then(|| alone(format, &whole));
        Threaded::Continued { whole, forward }
    }

    /// Keeps an answered call for a continue to name by `id`. `issued` says
    /// the id was made here, not by a provider.
    pub fn hold(&mut self, id: &str, whole: Value, answer: Value, issued: bool) {
        if id.is_empty() {
            return;
        }
        let held = Held {
            whole,
            answer,
            issued,
        };
        if self.held.insert(id.to_string(), held).is_none() {
            self.order.push_back(id.to_string());
        }
        while self.order.len() > HELD {
            if let Some(oldest) = self.order.pop_front() {
                self.held.remove(&oldest);
            }
        }
    }

    /// A fresh answer id in `format`'s own shape, for a replayed answer.
    pub fn issue(&self, format: Format) -> String {
        let n = self.issued.fetch_add(1, Ordering::Relaxed);
        let prefix = match format {
            Format::Responses => "resp",
            _ => "msg",
        };
        format!("{prefix}_drsg{:x}{n:06x}", std::process::id())
    }
}

/// Whether answers in `format` may be continued by id.
pub fn threaded(format: Format) -> bool {
    matches!(format, Format::Anthropic | Format::Responses)
}

/// The answer a call continues, if it is a continue.
fn previous(format: Format, body: &Value) -> Option<&str> {
    match format {
        Format::Responses => body.get("previous_response_id")?.as_str(),
        Format::Anthropic => {
            let thread = body.get("thread")?;
            (thread.get("type")?.as_str()? == "continue")
                .then(|| thread.get("previous_message_id")?.as_str())
                .flatten()
        }
        _ => None,
    }
}

/// The whole call a continue stands for: the held call, its answer, then
/// what the continue adds, with the continue's own settings.
fn compose(format: Format, held: &Held, delta: &Value) -> Value {
    let mut whole = delta.clone();
    match format {
        Format::Responses => {
            let mut input = items(held.whole.get("input"));
            input.extend(
                held.answer
                    .get("output")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter(|item| item.get("type").and_then(Value::as_str) != Some("reasoning"))
                    .cloned(),
            );
            input.extend(items(delta.get("input")));
            whole["input"] = Value::Array(input);
        }
        _ => {
            let mut messages = list(held.whole.get("messages"));
            messages.push(json!({
                "role": "assistant",
                "content": held.answer.get("content").cloned().unwrap_or(json!([])),
            }));
            messages.extend(list(delta.get("messages")));
            whole["messages"] = Value::Array(messages);
            for kept in ["system", "tools"] {
                let given = delta.get(kept).is_some_and(|v| !is_empty(v));
                if !given && let Some(before) = held.whole.get(kept) {
                    whole[kept] = before.clone();
                }
            }
        }
    }
    whole
}

/// The whole call made to stand alone: it names no earlier answer.
fn alone(format: Format, whole: &Value) -> Value {
    let mut out = whole.clone();
    if let Some(body) = out.as_object_mut() {
        match format {
            Format::Responses => {
                body.remove("previous_response_id");
            }
            _ => {
                body.insert("thread".into(), json!({"type": "create"}));
            }
        }
    }
    out
}

/// A Responses `input`: a string is one user message.
fn items(input: Option<&Value>) -> Vec<Value> {
    match input {
        Some(Value::String(text)) => vec![json!({"role": "user", "content": text})],
        other => list(other),
    }
}

fn list(value: Option<&Value>) -> Vec<Value> {
    value.and_then(Value::as_array).cloned().unwrap_or_default()
}

fn is_empty(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Array(a) => a.is_empty(),
        Value::String(s) => s.is_empty(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_responses_continue_is_the_held_input_its_output_and_the_new_input() {
        let mut threads = Threads::default();
        let first = json!({"model": "m", "input": "add 1 and 2", "tools": [{"type": "function", "name": "calc"}]});
        let answer = json!({"id": "resp_1", "output": [
            {"type": "reasoning", "id": "rs_1", "summary": []},
            {"type": "function_call", "call_id": "c", "name": "calc", "arguments": "{}"}
        ]});
        assert_eq!(threads.resolve(Format::Responses, &first), Threaded::Whole);
        threads.hold("resp_1", first.clone(), answer, false);
        let next = json!({"model": "m", "previous_response_id": "resp_1",
            "input": [{"type": "function_call_output", "call_id": "c", "output": "3"}]});
        let Threaded::Continued { whole, forward } = threads.resolve(Format::Responses, &next)
        else {
            panic!("not continued");
        };
        assert_eq!(forward, None, "a provider's own id is sent on as it came");
        let input = whole["input"].as_array().unwrap();
        assert_eq!(input.len(), 3, "{whole}");
        assert_eq!(input[0], json!({"role": "user", "content": "add 1 and 2"}));
        assert_eq!(
            input[1]["type"], "function_call",
            "reasoning is not carried"
        );
        assert_eq!(input[2]["type"], "function_call_output");

        threads.hold("resp_drsg1", whole.clone(), json!({"output": []}), true);
        let issued = json!({"previous_response_id": "resp_drsg1", "input": "go on"});
        let Threaded::Continued {
            forward: Some(alone),
            ..
        } = threads.resolve(Format::Responses, &issued)
        else {
            panic!("an issued id must be forwarded whole");
        };
        assert!(alone.get("previous_response_id").is_none(), "{alone}");
        assert_eq!(alone["input"].as_array().unwrap().len(), 4);
        assert_eq!(
            threads.resolve(
                Format::Responses,
                &json!({"previous_response_id": "resp_gone"})
            ),
            Threaded::Unknown("resp_gone".into())
        );
    }

    #[test]
    fn an_anthropic_continue_keeps_the_held_system_and_tools_when_it_sends_none() {
        let mut threads = Threads::default();
        let create = json!({"model": "m", "thread": {"type": "create"}, "system": "be brief",
            "tools": [{"name": "calc"}], "messages": [{"role": "user", "content": "hi"}]});
        assert_eq!(threads.resolve(Format::Anthropic, &create), Threaded::Whole);
        threads.hold(
            "msg_1",
            create,
            json!({"id": "msg_1", "content": [{"type": "text", "text": "hello"}]}),
            true,
        );
        let next = json!({"model": "m", "thread": {"type": "continue", "previous_message_id": "msg_1"},
            "messages": [{"role": "user", "content": "again"}]});
        let Threaded::Continued { whole, forward } = threads.resolve(Format::Anthropic, &next)
        else {
            panic!("not continued");
        };
        assert_eq!(whole["system"], "be brief");
        assert_eq!(whole["tools"][0]["name"], "calc");
        let messages = whole["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[1]["content"][0]["text"], "hello");
        assert_eq!(forward.unwrap()["thread"], json!({"type": "create"}));
        assert_eq!(threads.resolve(Format::OpenAi, &next), Threaded::Whole);
    }

    #[test]
    fn issued_ids_differ_take_the_format_s_shape_and_old_answers_are_let_go() {
        let mut threads = Threads::default();
        let (a, b) = (
            threads.issue(Format::Responses),
            threads.issue(Format::Anthropic),
        );
        assert!(a.starts_with("resp_drsg") && b.starts_with("msg_drsg") && a[5..] != b[4..]);
        for n in 0..=HELD {
            threads.hold(&format!("m{n}"), json!({}), json!({}), false);
        }
        threads.hold("", json!({}), json!({}), false);
        assert_eq!(threads.held.len(), HELD);
        assert!(!threads.held.contains_key("m0"));
        assert!(threaded(Format::Responses) && !threaded(Format::Gemini));
    }
}
