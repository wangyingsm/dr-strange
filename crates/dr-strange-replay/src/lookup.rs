//! A recorded answer for a call, found by walking the call's conversation
//! down the runs plane.
//!
//! A call is at a recorded state when its task, its environment (system prompt
//! and tools) and every message key the same nodes a recorded run walked: a
//! different system prompt is a different input, so it never hits. At that
//! state each run recorded one answer; the pinned run's is served when a run is
//! pinned, else the answer most runs gave, its latest recording. Only an answer
//! recorded in the call's own wire format can be served, since what is served
//! is the body the client of that run received; one recorded from an agent's
//! export without such a body is never served.

use ahash::AHashMap;
use dr_strange_core::{
    Database, Dir, EdgeRecord, Error as StoreError, NodeId, PlaneHandle, PropValue,
};
use serde_json::Value;

use crate::canon::NodeKey;
use crate::claude_code::task_of;
use crate::error::Result;
use crate::fold::{self, NEXT, RunsPlane};
use crate::live::{Format, run_name};
use crate::runs::{self, headline};
use crate::wire::Request;

/// What to look up a call in.
#[derive(Debug, Clone, Copy)]
pub struct Ask<'a> {
    /// The plane.
    pub plane: &'a RunsPlane,
    /// The call's wire format.
    pub format: Format,
    /// The run whose answers are served, by name or key; else the most frequent.
    pub pin: Option<&'a str>,
}

/// A recorded answer to serve.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    /// The body to serve.
    pub raw: String,
    /// The run it was recorded in.
    pub run: String,
    /// How many runs gave this answer here.
    pub runs: usize,
    /// How many runs reached this state at all.
    pub of: usize,
}

/// One continuation the plane holds where a call left it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sibling {
    /// The message's role.
    pub role: String,
    /// Its first line.
    pub headline: String,
    /// The runs that went this way.
    pub runs: Vec<String>,
}

/// Why no answer can be served.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Miss {
    /// How many of the call's messages the plane holds, in order.
    pub held: usize,
    /// How many messages the call has.
    pub messages: usize,
    /// Why there was nothing to serve.
    pub reason: String,
    /// What the plane holds next, where the call left it.
    pub siblings: Vec<Sibling>,
}

impl Miss {
    /// A report for a person or an agent.
    pub fn render(&self) -> String {
        let mut out = format!(
            "no recorded answer: {} ({} of {} message(s) recorded)\n",
            self.reason, self.held, self.messages
        );
        if !self.siblings.is_empty() {
            out.push_str("recorded at that point:\n");
            for s in &self.siblings {
                out.push_str(&format!(
                    "  {} {:?} — {} run(s): {}\n",
                    s.role,
                    s.headline,
                    s.runs.len(),
                    s.runs.join(", ")
                ));
            }
        }
        out
    }
}

/// The outcome of a lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lookup {
    /// An answer to serve.
    Hit(Hit),
    /// None.
    Miss(Miss),
}

/// Looks `request` up in the plane.
pub fn lookup(db: &Database, ask: &Ask<'_>, request: &Request) -> Result<Lookup> {
    let messages = request.messages.len();
    let miss = |held, reason: &str, siblings| {
        Ok(Lookup::Miss(Miss {
            held,
            messages,
            reason: reason.to_string(),
            siblings,
        }))
    };
    let handle = match db.plane(ask.plane.as_str()) {
        Ok(h) => h,
        Err(StoreError::NotFound(_)) => return miss(0, "nothing is recorded yet", Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let task = NodeKey::of("task", &[&task_of(&request.messages).unwrap_or_default()]);
    let mut key = fold::env_key(&task, request);
    let Some(mut node) = handle.node_by_key(key.as_str())?.map(|n| n.id) else {
        let reason = match handle.node_by_key(task.as_str())? {
            Some(_) => "this task was recorded with another system prompt or tools",
            None => "this task was never recorded",
        };
        return miss(0, reason, Vec::new());
    };
    for (held, msg) in request.messages.iter().enumerate() {
        let next = NodeKey::child(&key, msg);
        match handle.node_by_key(next.as_str())? {
            Some(n) => {
                key = next;
                node = n.id;
            }
            None => {
                let siblings = siblings(&handle, node)?;
                return miss(
                    held,
                    "the conversation leaves the recorded runs here",
                    siblings,
                );
            }
        }
    }
    let answers = answers(&handle, node)?;
    let of: usize = answers.iter().map(|a| a.edges.len()).sum();
    if of == 0 {
        return miss(messages, "no run was answered at this point", Vec::new());
    }
    let pick = match ask.pin {
        Some(pin) => answers.iter().find_map(|a| {
            a.edges
                .iter()
                .find(|e| names(&run_of(e), pin))
                .map(|e| (a, e))
        }),
        None => answers
            .iter()
            .filter_map(|a| a.latest_in(ask.format).map(|e| (a, e)))
            .max_by(|(a, x), (b, y)| {
                (a.edges.len(), str_prop(x, "at")).cmp(&(b.edges.len(), str_prop(y, "at")))
            }),
    };
    let unserved = |reason: &str| {
        let siblings = siblings(&handle, node)?;
        miss(messages, reason, siblings)
    };
    let Some((answer, edge)) = pick else {
        return match ask.pin {
            Some(pin) => unserved(&format!("run `{pin}` did not reach this point")),
            None => unserved(&format!(
                "no answer here was recorded in the {} format with a body to serve",
                ask.format.as_str()
            )),
        };
    };
    if str_prop(edge, "format") != ask.format.as_str() {
        return unserved(&format!(
            "run `{}` answered here in another format than {}",
            run_name(&run_of(edge)),
            ask.format.as_str()
        ));
    }
    if !servable(edge) {
        return unserved(&format!(
            "run `{}` answered here, but kept no body a client received to serve",
            run_name(&run_of(edge))
        ));
    }
    Ok(Lookup::Hit(Hit {
        raw: str_prop(edge, "raw"),
        run: run_name(&run_of(edge)),
        runs: answer.edges.len(),
        of,
    }))
}

/// The runs that answered at one state with one message.
struct Answer {
    edges: Vec<EdgeRecord>,
}

impl Answer {
    /// The latest recording of this answer in `format`.
    fn latest_in(&self, format: Format) -> Option<&EdgeRecord> {
        self.edges
            .iter()
            .filter(|e| str_prop(e, "format") == format.as_str() && servable(e))
            .max_by_key(|e| str_prop(e, "at"))
    }
}

/// The answers recorded at `node`, one per distinct message, in a stable order.
fn answers(handle: &PlaneHandle<'_>, node: NodeId) -> Result<Vec<Answer>> {
    let mut by_dst: AHashMap<NodeId, Vec<EdgeRecord>> = AHashMap::new();
    for n in handle.neighbors(node, Dir::Out, Some(NEXT))? {
        let Some(dst) = handle.node(n.node)? else {
            continue;
        };
        if runs::text(&dst, "role") != "assistant" {
            continue;
        }
        if let Some(edge) = handle.edge(n.edge)? {
            by_dst.entry(n.node).or_default().push(edge);
        }
    }
    let mut out: Vec<(NodeId, Answer)> = by_dst
        .into_iter()
        .map(|(id, edges)| (id, Answer { edges }))
        .collect();
    out.sort_by_key(|(id, _)| *id);
    Ok(out.into_iter().map(|(_, a)| a).collect())
}

/// Every continuation recorded from `node`, the most travelled first.
fn siblings(handle: &PlaneHandle<'_>, node: NodeId) -> Result<Vec<Sibling>> {
    let mut by_dst: AHashMap<NodeId, Vec<String>> = AHashMap::new();
    for n in handle.neighbors(node, Dir::Out, Some(NEXT))? {
        if let Some(edge) = handle.edge(n.edge)? {
            by_dst
                .entry(n.node)
                .or_default()
                .push(run_name(&run_of(&edge)));
        }
    }
    let mut out = Vec::new();
    for (id, mut runs) in by_dst {
        let Some(dst) = handle.node(id)? else {
            continue;
        };
        runs.sort();
        out.push(Sibling {
            role: runs::text(&dst, "role"),
            headline: headline(&gist(&runs::text(&dst, "content"))),
            runs,
        });
    }
    out.sort_by(|a, b| b.runs.len().cmp(&a.runs.len()).then(a.runs.cmp(&b.runs)));
    Ok(out)
}

/// A stored message's content as a person reads it: its text, a call by its
/// tool's name, a result as `result`.
fn gist(content: &str) -> String {
    let Ok(Value::Array(blocks)) = serde_json::from_str::<Value>(content) else {
        return content.to_string();
    };
    blocks
        .iter()
        .map(|b| match b.get("type").and_then(Value::as_str) {
            Some("text") => b
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            Some("tool_use") => format!(
                "{}(…)",
                b.get("name").and_then(Value::as_str).unwrap_or_default()
            ),
            Some("tool_result") => "result".to_string(),
            _ => "…".to_string(),
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

fn run_of(edge: &EdgeRecord) -> String {
    str_prop(edge, "run")
}

/// Whether the run keyed `key` is the one `pin` names.
fn names(key: &str, pin: &str) -> bool {
    key == pin || run_name(key) == pin
}

/// Whether an answer's hop holds a body a replay can serve.
fn servable(edge: &EdgeRecord) -> bool {
    edge.properties.contains_key("raw")
}

fn str_prop(edge: &EdgeRecord, key: &str) -> String {
    match edge.properties.get(key).map(|p| &p.value) {
        Some(PropValue::Str(s)) => s.clone(),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::canon::CallIds;
    use crate::live::{Call, Recorder, Served, append};
    use crate::noise::Noise;
    use crate::openai;
    use crate::sig::Signatures;

    fn plane() -> RunsPlane {
        RunsPlane::of("agent")
    }

    fn read(convo: &Value) -> Request {
        openai::request(
            &json!({"messages": convo}),
            &mut CallIds::default(),
            &Noise::none(),
        )
        .unwrap()
    }

    fn record(db: &Database, run: &str, convo: Value, answer: &str, at: &str) {
        record_body(db, run, convo, answer, at, true);
    }

    fn record_body(db: &Database, run: &str, convo: Value, answer: &str, at: &str, body: bool) {
        let mut ids = CallIds::default();
        let noise = Noise::none();
        let request = openai::request(&json!({"messages": convo}), &mut ids, &noise).unwrap();
        let raw = json!({"choices": [{"message": {"role": "assistant", "content": answer}}]});
        let response = openai::response(&raw, &mut ids, &noise).unwrap();
        let plane = plane();
        let raw = raw.to_string();
        append(
            db,
            &Recorder {
                plane: &plane,
                source: crate::fold::Source::PROXY,
                declared: Some(run),
                signatures: Signatures::none_ref(),
                rules: None,
                stamp: &crate::rev::Stamper::NONE,
            },
            &Call {
                format: Format::OpenAi,
                request: &request,
                response: &response,
                raw: body.then_some(raw.as_str()),
                request_id: "r",
                at,
                served: Served::Live,
            },
        )
        .unwrap();
    }

    fn ask<'a>(plane: &'a RunsPlane, format: Format, pin: Option<&'a str>) -> Ask<'a> {
        Ask { plane, format, pin }
    }

    fn user(text: &str) -> Value {
        json!({"role": "user", "content": text})
    }

    /// Three runs of one question: two answered `yes`, one `no`.
    fn recorded() -> Database {
        let db = Database::in_memory().unwrap();
        record(&db, "a", json!([user("q")]), "yes", "2026-12-10T10:00:00Z");
        record(&db, "b", json!([user("q")]), "no", "2026-12-10T10:00:01Z");
        record(&db, "c", json!([user("q")]), "yes", "2026-12-10T10:00:02Z");
        db
    }

    fn hit(found: Lookup) -> Hit {
        match found {
            Lookup::Hit(hit) => hit,
            Lookup::Miss(miss) => panic!("{}", miss.render()),
        }
    }

    fn miss(found: Lookup) -> Miss {
        match found {
            Lookup::Miss(miss) => miss,
            Lookup::Hit(hit) => panic!("{hit:?}"),
        }
    }

    #[test]
    fn the_answer_most_runs_gave_is_served_from_its_latest_recording() {
        let db = recorded();
        let p = plane();
        let found = hit(lookup(
            &db,
            &ask(&p, Format::OpenAi, None),
            &read(&json!([user("q")])),
        )
        .unwrap());
        assert!(found.raw.contains("\"yes\""));
        assert_eq!((found.run.as_str(), found.runs, found.of), ("c", 2, 3));
    }

    #[test]
    fn a_pinned_run_is_served_its_own_answer_by_name_or_key() {
        let db = recorded();
        let p = plane();
        let q = read(&json!([user("q")]));
        let by_name = hit(lookup(&db, &ask(&p, Format::OpenAi, Some("b")), &q).unwrap());
        assert!(by_name.raw.contains("\"no\""));
        let by_key = hit(lookup(&db, &ask(&p, Format::OpenAi, Some("run:proxy:b")), &q).unwrap());
        assert_eq!(by_key, by_name);
        let absent = miss(lookup(&db, &ask(&p, Format::OpenAi, Some("zz")), &q).unwrap());
        assert!(absent.reason.contains("`zz`"), "{}", absent.render());
        assert_eq!(absent.siblings.len(), 2);
    }

    #[test]
    fn a_conversation_that_leaves_the_tree_names_what_was_recorded_there() {
        let db = recorded();
        let p = plane();
        let off = read(&json!([user("q"), {"role": "assistant", "content": "maybe"}, user("so?")]));
        let m = miss(lookup(&db, &ask(&p, Format::OpenAi, None), &off).unwrap());
        assert_eq!((m.held, m.messages), (1, 3));
        assert_eq!(m.siblings[0].runs, ["a", "c"], "the most travelled first");
        assert_eq!(m.siblings[1].runs, ["b"]);
        let text = m.render();
        assert!(text.contains("1 of 3"), "{text}");
        assert!(text.contains("\"yes\""), "{text}");
    }

    #[test]
    fn a_gist_reads_text_calls_and_results() {
        let content = r#"[{"type":"text","text":"look"},{"type":"tool_use","name":"ls","call":"c0","input":{}},{"type":"tool_result","call":"c0","error":false,"content":"a"},{"type":"other","kind":"x","value":1}]"#;
        assert_eq!(gist(content), "look · ls(…) · result · …");
        assert_eq!(gist("plain"), "plain");
    }

    #[test]
    fn an_answer_kept_without_a_body_is_never_served() {
        let db = Database::in_memory().unwrap();
        let p = plane();
        let q = read(&json!([user("q")]));
        record_body(
            &db,
            "agent",
            json!([user("q")]),
            "yes",
            "2026-12-10T10:00:00Z",
            false,
        );
        let unpinned = miss(lookup(&db, &ask(&p, Format::OpenAi, None), &q).unwrap());
        assert!(
            unpinned.reason.contains("body to serve"),
            "{}",
            unpinned.reason
        );
        let pinned = miss(lookup(&db, &ask(&p, Format::OpenAi, Some("agent")), &q).unwrap());
        assert!(pinned.reason.contains("kept no body"), "{}", pinned.reason);
        record(
            &db,
            "proxy",
            json!([user("q")]),
            "no",
            "2026-12-10T10:00:01Z",
        );
        let served = hit(lookup(&db, &ask(&p, Format::OpenAi, None), &q).unwrap());
        assert_eq!(served.run, "proxy", "the one with a body is served");
        assert_eq!(served.of, 2);
    }

    #[test]
    fn another_format_another_system_prompt_or_no_plane_is_a_miss_that_says_so() {
        let db = recorded();
        let p = plane();
        let q = read(&json!([user("q")]));
        let format = miss(lookup(&db, &ask(&p, Format::Anthropic, None), &q).unwrap());
        assert!(format.reason.contains("anthropic"), "{}", format.reason);
        let pinned = miss(lookup(&db, &ask(&p, Format::Gemini, Some("a")), &q).unwrap());
        assert!(
            pinned.reason.contains("another format"),
            "{}",
            pinned.reason
        );
        let system = read(&json!([{"role": "system", "content": "s"}, user("q")]));
        let env = miss(lookup(&db, &ask(&p, Format::OpenAi, None), &system).unwrap());
        assert!(env.reason.contains("system prompt"), "{}", env.reason);
        let unknown = miss(
            lookup(
                &db,
                &ask(&p, Format::OpenAi, None),
                &read(&json!([user("new")])),
            )
            .unwrap(),
        );
        assert!(
            unknown.reason.contains("never recorded"),
            "{}",
            unknown.reason
        );
        let empty = Database::in_memory().unwrap();
        let none = miss(lookup(&empty, &ask(&p, Format::OpenAi, None), &q).unwrap());
        assert!(
            none.reason.contains("nothing is recorded"),
            "{}",
            none.reason
        );
    }
}
