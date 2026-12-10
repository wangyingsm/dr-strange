//! Model calls rebuilt from the body events an agent exports over OTLP.
//!
//! Claude Code, run with `OTEL_LOG_RAW_API_BODIES=1`, sends each request body
//! and each answer as a pair of events — `api_request_body` and
//! `api_response_body` — joined by `request_body_id`. They may arrive in
//! different export batches, so a request waits here for its answer. A body cut
//! at the content limit is refused, never folded as if whole, as is one only a
//! file holds (`file:` mode, read by `replay import` instead).
//!
//! Its bodies are threaded: a `continue` carries what is new since the answer
//! it names, and not the tools. The whole conversation is rebuilt from the call
//! that answer closed, which the mirror keeps for a while; a `continue` whose
//! predecessor it never saw is refused.

use std::collections::VecDeque;

use ahash::AHashMap;
use dr_strange_core::time::epoch_ms_to_rfc3339;
use serde_json::Value;

use crate::anthropic;
use crate::canon::CallIds;
use crate::noise::Noise;
use crate::otlp::{Attributes, Log};
use crate::wire::{Request, Response};

/// How many answered calls a `continue` can follow.
const HELD: usize = 512;
/// How long a request waits for its answer, in milliseconds.
const PATIENCE_MS: i64 = 15 * 60 * 1000;

/// One body event, whatever carried it: a log record or a span event.
#[derive(Debug, Clone, Copy)]
pub struct BodyEvent<'a> {
    /// A request's body, or an answer's.
    pub side: Side,
    /// When it was sent, in unix milliseconds.
    pub at_ms: i64,
    /// Its attributes: `body`, `body_truncated`, `request_body_id`, …
    pub attributes: &'a Attributes,
}

/// Which half of a call an event carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    /// `api_request_body`.
    Request,
    /// `api_response_body`.
    Response,
}

impl Side {
    /// The side an event name stands for, prefixed (`claude_code.…`) or not.
    pub fn of(name: &str) -> Option<Self> {
        let bare = name.rsplit('.').next().unwrap_or(name);
        match bare {
            "api_request_body" => Some(Side::Request),
            "api_response_body" => Some(Side::Response),
            _ => None,
        }
    }
}

/// The body events among a logs export's records.
pub fn body_events(logs: &[Log]) -> Vec<BodyEvent<'_>> {
    logs.iter()
        .filter_map(|log| {
            Some(BodyEvent {
                side: Side::of(&log.name)?,
                at_ms: log.at_ms,
                attributes: &log.attributes,
            })
        })
        .collect()
}

/// A call rebuilt whole.
#[derive(Debug, Clone, PartialEq)]
pub struct Rebuilt {
    /// The whole conversation it was asked in.
    pub request: Request,
    /// Its answer.
    pub response: Response,
    /// The answer's body, as sent.
    pub raw: String,
    /// The API's id for the request.
    pub request_id: String,
    /// When it was answered (RFC 3339).
    pub at: String,
    /// The agent's session.
    pub session: String,
}

/// A call left out, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    /// The request's id, else its body's.
    pub id: String,
    /// What was wrong.
    pub reason: String,
}

/// What a batch of events came to.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Taken {
    /// The calls rebuilt, in the order they were answered.
    pub calls: Vec<Rebuilt>,
    /// The calls refused.
    pub refused: Vec<Refused>,
}

/// A request waiting for its answer.
struct Pending {
    body: Result<Value, String>,
    at_ms: i64,
}

/// A call answered, for a `continue` to follow.
struct Held {
    request: Request,
    response: Response,
    ids: CallIds,
}

/// The calls of one agent, rebuilt as their events arrive.
pub struct Mirror {
    noise: Noise,
    pending: AHashMap<String, Pending>,
    held: AHashMap<String, Held>,
    order: VecDeque<String>,
}

impl Mirror {
    /// A mirror that cleans text with `noise`.
    pub fn new(noise: Noise) -> Self {
        Self {
            noise,
            pending: AHashMap::new(),
            held: AHashMap::new(),
            order: VecDeque::new(),
        }
    }

    /// Takes in a batch of events, returning the calls they complete.
    pub fn take(&mut self, events: &[BodyEvent<'_>]) -> Taken {
        let mut taken = Taken::default();
        for event in events {
            let id = text(event.attributes, "request_body_id");
            match event.side {
                Side::Request => {
                    let body = body(event.attributes);
                    self.pending.insert(
                        id,
                        Pending {
                            body,
                            at_ms: event.at_ms,
                        },
                    );
                }
                Side::Response => match self.answer(&id, event) {
                    Ok(call) => taken.calls.push(call),
                    Err(reason) => taken.refused.push(Refused {
                        id: Some(text(event.attributes, "request_id"))
                            .filter(|r| !r.is_empty())
                            .unwrap_or(id),
                        reason,
                    }),
                },
            }
        }
        let newest = events.iter().map(|e| e.at_ms).max().unwrap_or(0);
        self.pending
            .retain(|_, p| newest.saturating_sub(p.at_ms) < PATIENCE_MS);
        taken
    }

    fn answer(&mut self, id: &str, event: &BodyEvent<'_>) -> Result<Rebuilt, String> {
        let pending = self
            .pending
            .remove(id)
            .ok_or_else(|| format!("no request body arrived for `{id}`"))?;
        let request_body = pending.body.map_err(|why| format!("its request {why}"))?;
        let response_body = body(event.attributes).map_err(|why| format!("its answer {why}"))?;
        let thread = request_body.get("thread");
        let previous = match thread.and_then(|t| t.get("type")).and_then(Value::as_str) {
            Some("continue") => Some(
                thread
                    .and_then(|t| t.get("previous_message_id"))
                    .and_then(Value::as_str)
                    .ok_or("a `continue` names no previous message")?,
            ),
            _ => None,
        };
        let (mut request, mut ids) = match previous {
            None => (None, CallIds::default()),
            Some(prev) => {
                let held = self.held.get(prev).ok_or_else(|| {
                    format!("continues `{prev}`, which this server did not see answered")
                })?;
                (
                    Some((held.request.clone(), held.response.clone())),
                    held.ids.clone(),
                )
            }
        };
        let new =
            anthropic::request(&request_body, &mut ids, &self.noise).map_err(|e| e.to_string())?;
        let response = anthropic::response(&response_body, &mut ids, &self.noise)
            .map_err(|e| e.to_string())?;
        let whole = match request.take() {
            None => new,
            Some((mut before, answered)) => {
                before.messages.push(answered.message);
                before.rules.push(answered.rules);
                before.messages.extend(new.messages);
                before.rules.extend(new.rules);
                before.model = new.model.or(before.model);
                if new.system.is_some() {
                    before.system = new.system;
                    before.system_rules = new.system_rules;
                }
                if !new.tools.is_empty() {
                    before.tools = new.tools;
                }
                before
            }
        };
        let message_id = Some(text(event.attributes, "message.id"))
            .filter(|m| !m.is_empty())
            .or_else(|| {
                response_body
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_default();
        self.hold(
            message_id,
            Held {
                request: whole.clone(),
                response: response.clone(),
                ids,
            },
        );
        Ok(Rebuilt {
            request: whole,
            response,
            raw: response_body.to_string(),
            request_id: text(event.attributes, "request_id"),
            at: epoch_ms_to_rfc3339(event.at_ms),
            session: text(event.attributes, "session.id"),
        })
    }

    fn hold(&mut self, message_id: String, held: Held) {
        if message_id.is_empty() {
            return;
        }
        if self.held.insert(message_id.clone(), held).is_none() {
            self.order.push_back(message_id);
        }
        while self.order.len() > HELD {
            if let Some(oldest) = self.order.pop_front() {
                self.held.remove(&oldest);
            }
        }
    }
}

/// An event's body, or why it has none to read.
fn body(attributes: &Attributes) -> Result<Value, String> {
    let truncated = match attributes.get("body_truncated") {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => s == "true",
        _ => false,
    };
    if truncated {
        let length = attributes.get("body_length").map(Value::to_string);
        return Err(format!(
            "body was cut at the content limit (whole: {} characters); \
             raise CLAUDE_CODE_OTEL_CONTENT_MAX_LENGTH",
            length.as_deref().unwrap_or("unknown")
        ));
    }
    match attributes.get("body").and_then(Value::as_str) {
        Some(text) => serde_json::from_str(text).map_err(|e| format!("body is not JSON: {e}")),
        None if attributes.contains_key("body_ref") => {
            Err("body is in a file (`file:` mode); read it with `replay import`".into())
        }
        None => Err("event carries no body".into()),
    }
}

fn text(attributes: &Attributes, key: &str) -> String {
    match attributes.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::canon::Role;

    fn attrs(v: Value) -> Attributes {
        v.as_object().unwrap().clone()
    }

    fn request(id: &str, body: &Value) -> Attributes {
        attrs(
            json!({"event.name": "api_request_body", "request_body_id": id,
            "body": body.to_string(), "body_length": 10, "model": "m", "session.id": "s1"}),
        )
    }

    fn response(id: &str, request_id: &str, body: &Value) -> Attributes {
        attrs(
            json!({"event.name": "api_response_body", "request_body_id": id,
            "request_id": request_id, "message.id": body["id"], "body": body.to_string(),
            "session.id": "s1"}),
        )
    }

    fn answer(id: &str, content: Value) -> Value {
        json!({"id": id, "type": "message", "role": "assistant", "model": "m",
            "content": content, "stop_reason": "end_turn",
            "usage": {"input_tokens": 3, "output_tokens": 2}})
    }

    fn event(side: Side, at_ms: i64, attributes: &Attributes) -> BodyEvent<'_> {
        BodyEvent {
            side,
            at_ms,
            attributes,
        }
    }

    #[test]
    fn an_event_name_with_or_without_its_prefix_names_a_side() {
        assert_eq!(
            Side::of("claude_code.api_request_body"),
            Some(Side::Request)
        );
        assert_eq!(Side::of("api_response_body"), Some(Side::Response));
        assert_eq!(Side::of("claude_code.api_request"), None);
    }

    #[test]
    fn a_continue_is_rebuilt_whole_across_batches() {
        let mut mirror = Mirror::new(Noise::none());
        let create = json!({"model": "m", "thread": {"type": "create"},
            "system": [{"type": "text", "text": "be brief"}],
            "tools": [{"name": "ls", "input_schema": {}}],
            "messages": [{"role": "user", "content": "list files"}]});
        let first = answer(
            "msg_1",
            json!([{"type": "tool_use", "id": "toolu_1", "name": "ls", "input": {}}]),
        );
        let a = request("b1", &create);
        let taken = mirror.take(&[event(Side::Request, 1_000, &a)]);
        assert_eq!(taken, Taken::default(), "a request alone waits");
        let b = response("b1", "req_1", &first);
        let taken = mirror.take(&[event(Side::Response, 2_000, &b)]);
        assert_eq!(taken.calls.len(), 1);
        let one = &taken.calls[0];
        assert_eq!(one.request_id, "req_1");
        assert_eq!(one.session, "s1");
        assert_eq!(one.request.tools.len(), 1);

        let next = json!({"model": "m", "thread": {"type": "continue", "previous_message_id": "msg_1"},
            "system": [{"type": "text", "text": "be brief"}],
            "messages": [{"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_1", "content": "a.txt"}]}]});
        let c = request("b2", &next);
        let d = response(
            "b2",
            "req_2",
            &answer("msg_2", json!([{"type": "text", "text": "a.txt"}])),
        );
        let taken = mirror.take(&[
            event(Side::Request, 3_000, &c),
            event(Side::Response, 4_000, &d),
        ]);
        let two = &taken.calls[0];
        assert_eq!(
            two.request.messages.len(),
            3,
            "task, first answer, tool result"
        );
        assert_eq!(two.request.messages[1], one.response.message);
        assert_eq!(two.request.messages[2].role, Role::User);
        assert_eq!(two.request.rules.len(), 3);
        assert_eq!(two.request.tools, one.request.tools, "the tools carry over");
        assert_eq!(two.at, "1970-01-01T00:00:04Z");
        assert!(two.raw.contains("msg_2"));
    }

    #[test]
    fn cut_filed_orphaned_and_unanswered_bodies_are_refused() {
        let mut mirror = Mirror::new(Noise::none());
        let ask =
            json!({"thread": {"type": "create"}, "messages": [{"role": "user", "content": "hi"}]});
        let mut cut = request("cut", &ask);
        cut.insert("body_truncated".into(), json!("true"));
        cut.insert("body_length".into(), json!(70_000));
        let filed = attrs(json!({"request_body_id": "filed", "body_ref": "/x/1.request.json"}));
        let orphan_ask = json!({"thread": {"type": "continue", "previous_message_id": "msg_gone"},
            "messages": [{"role": "user", "content": "more"}]});
        let orphan = request("orphan", &orphan_ask);
        let ok = answer("m", json!([{"type": "text", "text": "x"}]));
        let events_owned = [
            (Side::Request, cut),
            (Side::Response, response("cut", "req_cut", &ok)),
            (Side::Request, filed),
            (Side::Response, response("filed", "", &ok)),
            (Side::Request, orphan),
            (Side::Response, response("orphan", "req_orphan", &ok)),
            (Side::Response, response("never", "req_never", &ok)),
        ];
        let events: Vec<BodyEvent<'_>> = events_owned
            .iter()
            .map(|(side, a)| event(*side, 0, a))
            .collect();
        let taken = mirror.take(&events);
        assert!(taken.calls.is_empty());
        let reasons: Vec<(&str, &str)> = taken
            .refused
            .iter()
            .map(|r| (r.id.as_str(), r.reason.as_str()))
            .collect();
        assert_eq!(reasons.len(), 4);
        assert_eq!(reasons[0].0, "req_cut");
        assert!(reasons[0].1.contains("70000"), "{}", reasons[0].1);
        assert!(reasons[0].1.contains("CLAUDE_CODE_OTEL_CONTENT_MAX_LENGTH"));
        assert_eq!(reasons[1].0, "filed", "no request id: the body's id");
        assert!(reasons[1].1.contains("replay import"));
        assert!(reasons[2].1.contains("msg_gone"));
        assert!(reasons[3].1.contains("no request body"));
    }

    #[test]
    fn a_request_never_answered_is_forgotten_and_old_answers_are_let_go() {
        let mut mirror = Mirror::new(Noise::none());
        let ask =
            json!({"thread": {"type": "create"}, "messages": [{"role": "user", "content": "hi"}]});
        let a = request("lost", &ask);
        mirror.take(&[event(Side::Request, 0, &a)]);
        let b = request("late", &ask);
        mirror.take(&[event(Side::Request, PATIENCE_MS + 1, &b)]);
        assert!(!mirror.pending.contains_key("lost"));
        assert!(mirror.pending.contains_key("late"));

        for n in 0..=HELD {
            let id = format!("b{n}");
            let q = request(&id, &ask);
            let r = response(&id, "r", &answer(&format!("msg_{n}"), json!([])));
            mirror.take(&[event(Side::Request, 0, &q), event(Side::Response, 0, &r)]);
        }
        assert_eq!(mirror.held.len(), HELD);
        assert!(!mirror.held.contains_key("msg_0"), "the oldest went first");
    }

    #[test]
    fn the_real_export_mirrors_to_what_the_file_import_reads() {
        let dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude-code");
        let noise = crate::claude_code::noise().unwrap();
        let export = crate::claude_code::read(&dir, &noise).unwrap();
        let index = std::fs::read_to_string(dir.join("index.jsonl")).unwrap();
        let file =
            |name: &Value| std::fs::read_to_string(dir.join(name.as_str().unwrap())).unwrap();
        let mut owned = Vec::new();
        for (n, line) in index.lines().filter(|l| !l.trim().is_empty()).enumerate() {
            let entry: Value = serde_json::from_str(line).unwrap();
            let id = format!("body-{n}");
            owned.push((
                Side::Request,
                attrs(json!({"request_body_id": id,
                "body": file(&entry["request_file"])})),
            ));
            owned.push((
                Side::Response,
                attrs(json!({"request_body_id": id,
                "request_id": entry["request_id"], "message.id": entry["message_id"],
                "body": file(&entry["response_file"])})),
            ));
        }
        let events: Vec<BodyEvent<'_>> = owned.iter().map(|(side, a)| event(*side, 0, a)).collect();
        let mut mirror = Mirror::new(noise);
        let taken = mirror.take(&events);
        assert!(taken.refused.is_empty(), "{:?}", taken.refused);
        let rebuilt: AHashMap<&str, &Rebuilt> = taken
            .calls
            .iter()
            .map(|c| (c.request_id.as_str(), c))
            .collect();
        let mut checked = 0;
        for thread in &export.threads {
            let mut so_far = Vec::new();
            for ex in &thread.exchanges {
                so_far.extend(ex.request.messages.iter().cloned());
                let call = rebuilt[ex.request_id.as_str()];
                assert_eq!(call.request.messages, so_far, "{}", ex.request_id);
                assert_eq!(call.response, ex.response, "{}", ex.request_id);
                so_far.push(ex.response.message.clone());
                checked += 1;
            }
        }
        assert_eq!(checked, taken.calls.len());
        assert!(checked > 5, "the fixture holds several continues");
    }

    #[test]
    fn body_events_are_picked_out_of_a_logs_export() {
        let log = |name: &str| Log {
            name: name.into(),
            at_ms: 7,
            body: Value::Null,
            attributes: Attributes::new(),
            origin: Default::default(),
            trace_id: String::new(),
        };
        let logs = [
            log("claude_code.api_request"),
            log("claude_code.api_request_body"),
            log("api_response_body"),
        ];
        let picked = body_events(&logs);
        assert_eq!(picked.len(), 2);
        assert_eq!(picked[1].side, Side::Response);
        assert_eq!(picked[0].at_ms, 7);
    }
}
