//! A recorded answer for a call, found by walking the call's conversation
//! down the runs plane.
//!
//! A call is at a recorded state when its task and every message key the same
//! nodes a recorded run walked, and that run's answer there was made in the
//! call's own environment (system prompt and tools). A run whose tools changed
//! mid-way keeps its path under the environment it opened in, so the walk may
//! begin at any environment the task was opened in; but a different system
//! prompt is a different input, so an answer made under another never hits. At that
//! state each run recorded one answer. The answer most runs gave is served, its
//! latest recording, counting only answers given live: a replayed answer is
//! recorded too, as a copy, and is neither served nor counted. Under a pin only
//! the pinned runs' answers count, and
//! otherwise only those recorded for the model the call names and under the
//! call's own values of the parameters `[replay] match` lists, its thinking
//! switch and effort unless set otherwise (an answer recorded before requests'
//! models or parameters were kept counts for any). Only an answer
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
use crate::media::Media;
use crate::runs::{self, headline};
use crate::wire::{Params, Request};

/// What to look up a call in.
#[derive(Debug, Clone, Copy)]
pub struct Ask<'a> {
    /// The plane.
    pub plane: &'a RunsPlane,
    /// The call's wire format.
    pub format: Format,
    /// The runs whose answers are served; else every run's.
    pub pin: Option<Pin<'a>>,
    /// The model the call names: without a pin, only answers recorded for it
    /// are served.
    pub model: Option<&'a str>,
    /// The request parameters, by path, that without a pin only answers
    /// recorded under the call's own values are served for.
    pub params: &'a [String],
    /// Which recorded run the call's channel is bound to, and which other channels hold.
    pub claim: Claim<'a>,
}

/// A live channel's hold on the recorded runs, under a pin.
#[derive(Debug, Clone, Copy, Default)]
pub struct Claim<'a> {
    /// The run this channel was served from before, served again where it answered.
    pub prefer: Option<&'a str>,
    /// Runs other channels were served from, not served while another answered.
    pub avoid: &'a [String],
}

/// The recorded runs a pinned replay serves from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pin<'a> {
    /// One run, by name or key.
    Run(&'a str),
    /// Every run whose name starts with this.
    Prefix(&'a str),
}

impl Pin<'_> {
    /// Whether the run keyed `key` is one this pin names.
    pub fn admits(&self, key: &str) -> bool {
        match self {
            Pin::Run(run) => key == *run || run_name(key) == *run,
            Pin::Prefix(prefix) => run_name(key).starts_with(prefix),
        }
    }

    /// Why a state no pinned run answered live is a miss, `copied` when one
    /// reached it only as a replayed copy.
    fn unreached(&self, copied: bool) -> String {
        match (self, copied) {
            (Pin::Run(run), false) => format!("run `{run}` did not reach this point"),
            (Pin::Prefix(prefix), false) => {
                format!("no run named `{prefix}…` reached this point")
            }
            (Pin::Run(run), true) => {
                format!("run `{run}` reached this point only as a replayed copy")
            }
            (Pin::Prefix(prefix), true) => {
                format!("runs named `{prefix}…` reached this point only as replayed copies")
            }
        }
    }
}

/// A recorded answer to serve.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    /// The body to serve.
    pub raw: String,
    /// The run it was recorded in.
    pub run: String,
    /// How many of the runs served from gave this answer here.
    pub runs: usize,
    /// How many of the runs served from answered at this state.
    pub of: usize,
    /// The model its response reported, when it reported one.
    pub model: Option<String>,
    /// The matched parameters it was recorded under, as JSON; `None` when it
    /// was recorded before parameters were kept.
    pub params: Option<String>,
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
    let Some(task_node) = handle.node_by_key(task.as_str())? else {
        return miss(0, "this task was never recorded", Vec::new());
    };
    let env = fold::env_key(&task, request);
    let walks = starts(&handle, task_node.id, &env)?
        .into_iter()
        .map(|start| walk(&handle, start, request))
        .collect::<Result<Vec<_>>>()?;
    let ends: Vec<&Walk> = walks.iter().filter(|w| w.held == messages).collect();
    if ends.is_empty() {
        let Some(deepest) = walks.iter().rev().max_by_key(|w| w.held) else {
            return miss(
                0,
                "this task was recorded with another system prompt or tools",
                Vec::new(),
            );
        };
        let siblings = siblings(&handle, deepest.node)?;
        return miss(
            deepest.held,
            "the conversation leaves the recorded runs here",
            siblings,
        );
    }
    let (answers, elsewhere) = made_here(&handle, &ends, &env)?;
    if answers.iter().all(|a| a.edges.is_empty()) {
        let reason = match elsewhere {
            0 => "no run was answered at this point",
            _ => "this task was recorded with another system prompt or tools",
        };
        return miss(messages, reason, Vec::new());
    }
    let node = ends[0].node;
    let unserved = |reason: &str| {
        let siblings = siblings(&handle, node)?;
        miss(messages, reason, siblings)
    };
    let answers = match served_from(answers, ask, &request.params) {
        Ok(answers) => answers,
        Err(reason) => return unserved(&reason),
    };
    let of: usize = answers.iter().map(|a| a.edges.len()).sum();
    let pick = claimed(&answers, ask).or_else(|| {
        answers
            .iter()
            .filter_map(|a| a.latest_in(ask.format).map(|e| (a, e)))
            .max_by(|(a, x), (b, y)| {
                (a.edges.len(), str_prop(x, "at")).cmp(&(b.edges.len(), str_prop(y, "at")))
            })
    });
    let Some((answer, edge)) = pick else {
        let Some(pin) = ask.pin else {
            return unserved(&format!(
                "no answer here was recorded in the {} format with a body to serve",
                ask.format.as_str()
            ));
        };
        let Some(latest) = answers.iter().flat_map(|a| &a.edges).max_by_key(|e| {
            (
                str_prop(e, "format") == ask.format.as_str(),
                str_prop(e, "at"),
            )
        }) else {
            return unserved(&pin.unreached(false));
        };
        let run = run_name(&run_of(latest));
        return unserved(&if str_prop(latest, "format") == ask.format.as_str() {
            format!("run `{run}` answered here, but kept no body a client received to serve")
        } else {
            format!(
                "run `{run}` answered here in another format than {}",
                ask.format.as_str()
            )
        });
    };
    Ok(Lookup::Hit(Hit {
        raw: str_prop(edge, "raw"),
        run: run_name(&run_of(edge)),
        runs: answer.edges.len(),
        of,
        model: Some(str_prop(edge, "model")).filter(|m| !m.is_empty()),
        params: recorded_params(edge).map(|p| p.pick(ask.params).to_json()),
    }))
}

/// The answer a channel's claim picks: its own run's, else one no other
/// channel holds; `None` when the claim decides nothing.
fn claimed<'a>(answers: &'a [Answer], ask: &Ask<'_>) -> Option<(&'a Answer, &'a EdgeRecord)> {
    let claim = ask.claim;
    if claim.prefer.is_none() && claim.avoid.is_empty() {
        return None;
    }
    let edges = || {
        answers.iter().flat_map(|a| {
            a.edges
                .iter()
                .filter(|e| str_prop(e, "format") == ask.format.as_str() && servable(e))
                .map(move |e| (a, e))
        })
    };
    let run = |e: &EdgeRecord| run_name(&run_of(e));
    if let Some(own) = claim.prefer
        && let Some(hit) = edges()
            .filter(|(_, e)| run(e) == own)
            .max_by_key(|(_, e)| str_prop(e, "at"))
    {
        return Some(hit);
    }
    edges()
        .filter(|(_, e)| !claim.avoid.contains(&run(e)))
        .min_by(|(a, x), (b, y)| {
            (b.edges.len(), str_prop(x, "at")).cmp(&(a.edges.len(), str_prop(y, "at")))
        })
}

/// How far a call's messages reach from one recorded environment.
struct Walk {
    /// The environment's key.
    start: String,
    /// How many of the call's messages it holds, in order.
    held: usize,
    /// The node the walk stopped at.
    node: NodeId,
}

/// The environments `task`'s runs opened in, the call's own `env` first.
fn starts(handle: &PlaneHandle<'_>, task: NodeId, env: &NodeKey) -> Result<Vec<(String, NodeId)>> {
    let mut out = Vec::new();
    for n in handle.neighbors(task, Dir::Out, Some(NEXT))? {
        if let Some(key) = handle.node(n.node)?.and_then(|e| e.external_key) {
            out.push((key, n.node));
        }
    }
    out.sort_by_key(|(key, id)| (key != env.as_str(), *id));
    out.dedup();
    Ok(out)
}

/// Walks `request`'s messages down from `start` as far as the plane holds them.
fn walk(handle: &PlaneHandle<'_>, start: (String, NodeId), request: &Request) -> Result<Walk> {
    let (env, mut node) = start;
    let mut key = NodeKey::stored(env.clone());
    for (held, msg) in request.messages.iter().enumerate() {
        let next = NodeKey::child(&key, msg);
        match handle.node_by_key(next.as_str())? {
            Some(n) => {
                key = next;
                node = n.id;
            }
            None => {
                return Ok(Walk {
                    start: env,
                    held,
                    node,
                });
            }
        }
    }
    Ok(Walk {
        start: env,
        held: request.messages.len(),
        node,
    })
}

/// The answers at the walks' ends made in `env`, and how many were made in another.
fn made_here(
    handle: &PlaneHandle<'_>,
    ends: &[&Walk],
    env: &NodeKey,
) -> Result<(Vec<Answer>, usize)> {
    let mut out = Vec::new();
    let mut elsewhere = 0;
    for end in ends {
        for answer in answers(handle, end.node)? {
            let (here, other): (Vec<_>, Vec<_>) = answer
                .edges
                .into_iter()
                .partition(|e| made_in(e, &end.start) == env.as_str());
            elsewhere += other.len();
            if !here.is_empty() {
                out.push(Answer { edges: here });
            }
        }
    }
    Ok((out, elsewhere))
}

/// The environment an answer was made in: its hop's own, else the one its walk began at.
fn made_in(edge: &EdgeRecord, start: &str) -> String {
    match str_prop(edge, "env") {
        env if env.is_empty() => start.to_string(),
        env => env,
    }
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
            _ => Media::stored(b).map_or_else(|| "…".to_string(), |m| m.label()),
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

fn run_of(edge: &EdgeRecord) -> String {
    str_prop(edge, "run")
}

/// The recordings `ask` may be served from: answers given live, a pin's runs'
/// or else those made for the model the call names under its own `params`;
/// why none are, when none are.
fn served_from(
    answers: Vec<Answer>,
    ask: &Ask<'_>,
    params: &Params,
) -> std::result::Result<Vec<Answer>, String> {
    let copies: Vec<String> = answers
        .iter()
        .flat_map(|a| &a.edges)
        .filter(|e| copied(e))
        .map(run_of)
        .collect();
    let answers = kept(answers, |e| !copied(e));
    if answers.is_empty() {
        return Err(format!(
            "only replayed copies were recorded here ({}), no answer given live",
            copies.len()
        ));
    }
    let answers = match (ask.pin, ask.model) {
        (Some(pin), _) => {
            let answers = kept(answers, |e| pin.admits(&run_of(e)));
            if answers.is_empty() {
                return Err(pin.unreached(copies.iter().any(|run| pin.admits(run))));
            }
            return Ok(answers);
        }
        (None, Some(model)) => {
            let others = other_models(&answers, model);
            let answers = kept(answers, |e| asked_for(e, model));
            if answers.is_empty() {
                return Err(format!(
                    "no run asking for `{model}` answered here, only {}",
                    others.join(", ")
                ));
            }
            answers
        }
        (None, None) => answers,
    };
    under(answers, params, ask.params)
}

/// `answers` with only the recordings made under `params` at each of `paths`;
/// why none are, naming the values they were made under, when none are.
fn under(
    answers: Vec<Answer>,
    params: &Params,
    paths: &[String],
) -> std::result::Result<Vec<Answer>, String> {
    let mut others: Vec<String> = answers
        .iter()
        .flat_map(|a| &a.edges)
        .filter_map(recorded_params)
        .map(|p| format!("`{}`", p.pick(paths).to_json()))
        .collect();
    let answers = kept(answers, |e| {
        recorded_params(e).is_none_or(|p| p.agree(params, paths))
    });
    if answers.is_empty() {
        others.sort_unstable();
        others.dedup();
        return Err(format!(
            "no run asking with `{}` answered here, only {}",
            params.pick(paths).to_json(),
            others.join(", ")
        ));
    }
    Ok(answers)
}

/// The parameters an answer was recorded under; `None` for one recorded
/// before they were kept, which is served under any.
fn recorded_params(edge: &EdgeRecord) -> Option<Params> {
    match edge.properties.get("params").map(|p| &p.value) {
        Some(PropValue::Str(text)) => Params::from_json(text),
        _ => None,
    }
}

/// `answers` with only the recordings `keep` admits, those left empty dropped.
fn kept(answers: Vec<Answer>, keep: impl Fn(&EdgeRecord) -> bool) -> Vec<Answer> {
    answers
        .into_iter()
        .map(|a| Answer {
            edges: a.edges.into_iter().filter(|e| keep(e)).collect(),
        })
        .filter(|a| !a.edges.is_empty())
        .collect()
}

/// Whether an answer hop is a replayed copy rather than an answer given live.
fn copied(edge: &EdgeRecord) -> bool {
    str_prop(edge, "served") == "replay"
}

/// Whether an answer was recorded for a call naming `model`; one recorded
/// before requests' models were kept is, for any.
fn asked_for(edge: &EdgeRecord, model: &str) -> bool {
    let asked = str_prop(edge, "request_model");
    asked.is_empty() || asked == model
}

/// The models other than `model` that the answers were recorded for, each once, sorted.
fn other_models(answers: &[Answer], model: &str) -> Vec<String> {
    let mut out: Vec<String> = answers
        .iter()
        .flat_map(|a| &a.edges)
        .map(|e| format!("`{}`", str_prop(e, "request_model")))
        .filter(|m| m != &format!("`{model}`"))
        .collect();
    out.sort_unstable();
    out.dedup();
    out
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
        record_call(db, run, json!({"messages": convo}), answer, at, body);
    }

    fn record_call(db: &Database, run: &str, call: Value, answer: &str, at: &str, body: bool) {
        record_reply(db, run, call, json!({}), (answer, at, body));
    }

    /// Records `call` answered `answer` at `at`, the response's other fields
    /// taken from `reply`.
    fn record_reply(db: &Database, run: &str, call: Value, reply: Value, said: (&str, &str, bool)) {
        record_served(db, run, call, reply, said, Served::Live);
    }

    /// [`record_reply`], recorded as served `served`.
    fn record_served(
        db: &Database,
        run: &str,
        call: Value,
        reply: Value,
        said: (&str, &str, bool),
        served: Served,
    ) {
        let (answer, at, body) = said;
        let mut ids = CallIds::default();
        let noise = Noise::none();
        let request = openai::request(&call, &mut ids, &noise).unwrap();
        let mut raw = json!({"choices": [{"message": {"role": "assistant", "content": answer}}]});
        if let (Some(raw), Some(reply)) = (raw.as_object_mut(), reply.as_object()) {
            raw.extend(reply.clone());
        }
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
                served,
                replayed_from: None,
                wire: Default::default(),
            },
        )
        .unwrap();
    }

    fn ask<'a>(plane: &'a RunsPlane, format: Format, pin: Option<&'a str>) -> Ask<'a> {
        Ask {
            plane,
            format,
            pin: pin.map(Pin::Run),
            model: None,
            params: &[],
            claim: Default::default(),
        }
    }

    fn prefixed<'a>(plane: &'a RunsPlane, prefix: &'a str) -> Ask<'a> {
        Ask {
            plane,
            format: Format::OpenAi,
            pin: Some(Pin::Prefix(prefix)),
            model: None,
            params: &[],
            claim: Default::default(),
        }
    }

    fn answered(found: &Hit) -> &str {
        ["yes", "no", "first", "second", "third"]
            .into_iter()
            .find(|a| found.raw.contains(&format!("\"{a}\"")))
            .unwrap_or_default()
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
    fn a_prefix_pin_serves_every_run_of_a_declared_name_and_no_other() {
        let db = Database::in_memory().unwrap();
        let p = plane();
        for (task, answer, at) in [
            ("t1", "first", "2026-12-10T10:00:00Z"),
            ("t2", "second", "2026-12-10T10:00:01Z"),
            ("t3", "third", "2026-12-10T10:00:02Z"),
        ] {
            record(&db, "base", json!([user(task)]), answer, at);
            record(
                &db,
                "other",
                json!([user(task)]),
                "no",
                "2026-12-10T11:00:00Z",
            );
        }
        let mut runs = Vec::new();
        for (task, answer) in [("t1", "first"), ("t2", "second"), ("t3", "third")] {
            let found =
                hit(lookup(&db, &prefixed(&p, "base"), &read(&json!([user(task)]))).unwrap());
            assert_eq!(answered(&found), answer, "{task}");
            assert_eq!((found.runs, found.of), (1, 1), "only the pinned runs count");
            runs.push(found.run);
        }
        assert_eq!(runs, ["base", "base~2", "base~3"]);
        let exact = ask(&p, Format::OpenAi, Some("base~2"));
        assert_eq!(
            answered(&hit(
                lookup(&db, &exact, &read(&json!([user("t2")]))).unwrap()
            )),
            "second"
        );
        let other = miss(lookup(&db, &exact, &read(&json!([user("t1")]))).unwrap());
        assert!(
            other.reason.contains("`base~2` did not reach"),
            "{}",
            other.reason
        );
        let none = miss(lookup(&db, &prefixed(&p, "zz"), &read(&json!([user("t1")]))).unwrap());
        assert!(
            none.reason.contains("no run named `zz…`"),
            "{}",
            none.reason
        );
        assert_eq!(
            none.siblings.len(),
            2,
            "what was recorded there is still named"
        );
    }

    #[test]
    fn a_prefix_needs_no_numbered_suffix_and_matches_as_plain_text() {
        let db = Database::in_memory().unwrap();
        let p = plane();
        record(
            &db,
            "base/a",
            json!([user("t1")]),
            "first",
            "2026-12-10T10:00:00Z",
        );
        record(
            &db,
            "base/b",
            json!([user("t2")]),
            "second",
            "2026-12-10T10:00:01Z",
        );
        record(
            &db,
            "baseline",
            json!([user("t1")]),
            "no",
            "2026-12-10T10:00:02Z",
        );
        let t1 = read(&json!([user("t1")]));
        let t2 = read(&json!([user("t2")]));
        assert_eq!(
            answered(&hit(lookup(&db, &prefixed(&p, "base/"), &t1).unwrap())),
            "first"
        );
        assert_eq!(
            answered(&hit(lookup(&db, &prefixed(&p, "base/"), &t2).unwrap())),
            "second"
        );
        let wide = hit(lookup(&db, &prefixed(&p, "base"), &t1).unwrap());
        assert_eq!(
            (answered(&wide), wide.of),
            ("no", 2),
            "`base` also covers `baseline`"
        );
    }

    #[test]
    fn runs_under_a_prefix_answering_one_state_serve_the_majority_then_the_latest() {
        let db = Database::in_memory().unwrap();
        let p = plane();
        let q = json!([user("q")]);
        record(&db, "b", q.clone(), "yes", "2026-12-10T10:00:00Z");
        record(&db, "b", q.clone(), "no", "2026-12-10T10:00:01Z");
        record(&db, "b", q.clone(), "yes", "2026-12-10T10:00:02Z");
        record(&db, "a", q.clone(), "no", "2026-12-10T10:00:03Z");
        record(&db, "a", q.clone(), "no", "2026-12-10T10:00:04Z");
        let q = read(&q);
        let majority = hit(lookup(&db, &prefixed(&p, "b"), &q).unwrap());
        assert_eq!((answered(&majority), majority.run.as_str()), ("yes", "b~3"));
        assert_eq!((majority.runs, majority.of), (2, 3));
        record(&db, "b", json!([user("q")]), "no", "2026-12-10T10:00:05Z");
        let tie = hit(lookup(&db, &prefixed(&p, "b"), &q).unwrap());
        assert_eq!(
            (answered(&tie), tie.run.as_str()),
            ("no", "b~4"),
            "a tie goes to the latest"
        );
    }

    #[test]
    fn a_claim_serves_its_own_run_else_the_earliest_answer_no_other_channel_holds() {
        let db = Database::in_memory().unwrap();
        let p = plane();
        let q = json!([user("q")]);
        record(&db, "b", q.clone(), "yes", "2026-12-10T10:00:00Z");
        record(&db, "b", q.clone(), "no", "2026-12-10T10:00:01Z");
        record(&db, "b", q.clone(), "yes", "2026-12-10T10:00:02Z");
        let q = read(&q);
        let claiming = |claim| Ask {
            claim,
            ..prefixed(&p, "b")
        };
        let served = |claim| {
            let found = hit(lookup(&db, &claiming(claim), &q).unwrap());
            (answered(&found).to_string(), found.run)
        };
        let own = Claim {
            prefer: Some("b~2"),
            avoid: &[],
        };
        assert_eq!(served(own), ("no".into(), "b~2".into()));
        let taken = ["b".to_string(), "b~3".to_string()];
        let free = Claim {
            prefer: None,
            avoid: &taken,
        };
        assert_eq!(
            served(free),
            ("no".into(), "b~2".into()),
            "the one run left"
        );
        let taken = ["b~2".to_string()];
        let first = Claim {
            prefer: None,
            avoid: &taken,
        };
        assert_eq!(
            served(first),
            ("yes".into(), "b".into()),
            "the most-given answer, from its earliest run, so the next channel gets the next"
        );
    }

    /// Records `run` asking `model` the question `q` and the response,
    /// reporting `reported`, answering `answer`.
    fn record_as(db: &Database, run: &str, model: &str, reported: &str, answer: &str, at: &str) {
        record_reply(
            db,
            run,
            json!({"model": model, "messages": [user("q")]}),
            json!({"model": reported}),
            (answer, at, true),
        );
    }

    fn asking<'a>(plane: &'a RunsPlane, model: &'a str) -> Ask<'a> {
        Ask {
            plane,
            format: Format::OpenAi,
            pin: None,
            model: Some(model),
            params: &[],
            claim: Default::default(),
        }
    }

    /// Records `q` asked with `params` besides its messages, answered `answer`.
    fn record_with(db: &Database, run: &str, params: Value, answer: &str, at: &str) {
        let mut call = json!({"messages": [user("q")]});
        if let (Some(call), Some(params)) = (call.as_object_mut(), params.as_object()) {
            call.extend(params.clone());
        }
        record_call(db, run, call, answer, at, true);
    }

    /// `q` asked with `params`.
    fn read_with(params: Value) -> Request {
        let mut call = json!({"messages": [user("q")]});
        if let (Some(call), Some(params)) = (call.as_object_mut(), params.as_object()) {
            call.extend(params.clone());
        }
        openai::request(&call, &mut CallIds::default(), &Noise::none()).unwrap()
    }

    fn matching<'a>(plane: &'a RunsPlane, params: &'a [String]) -> Ask<'a> {
        Ask {
            params,
            ..ask(plane, Format::OpenAi, None)
        }
    }

    #[test]
    fn a_call_is_served_only_answers_recorded_under_its_own_thinking_switch() {
        let db = Database::in_memory().unwrap();
        let p = plane();
        let off = json!({"thinking": {"type": "disabled"}});
        record_with(
            &db,
            "on",
            json!({"thinking": {"type": "enabled"}}),
            "first",
            "2026-12-10T10:00:00Z",
        );
        record_with(&db, "off1", off.clone(), "second", "2026-12-10T10:00:01Z");
        record_with(&db, "off2", off.clone(), "second", "2026-12-10T10:00:02Z");
        let names = crate::config::Matched::default().0;
        let on = hit(lookup(
            &db,
            &matching(&p, &names),
            &read_with(json!({"thinking": {"type": "enabled"}})),
        )
        .unwrap());
        assert_eq!((answered(&on), on.runs, on.of), ("first", 1, 1));
        assert_eq!(
            on.params.as_deref(),
            Some(r#"{"thinking":{"type":"enabled"}}"#)
        );
        let off = hit(lookup(&db, &matching(&p, &names), &read_with(off)).unwrap());
        assert_eq!((answered(&off), off.runs, off.of), ("second", 2, 2));
        let unset = miss(lookup(&db, &matching(&p, &names), &read_with(json!({}))).unwrap());
        assert_eq!(
            unset.reason,
            r#"no run asking with `{}` answered here, only `{"thinking":{"type":"disabled"}}`, `{"thinking":{"type":"enabled"}}`"#,
            "a call that leaves it unset is a call of its own"
        );
        let pinned = Ask {
            pin: Some(Pin::Run("on")),
            ..matching(&p, &names)
        };
        let crossed = hit(lookup(&db, &pinned, &read_with(json!({}))).unwrap());
        assert_eq!(
            answered(&crossed),
            "first",
            "a pin crosses parameters by name"
        );
    }

    #[test]
    fn a_parameter_not_matched_on_does_not_split_the_answers() {
        let db = Database::in_memory().unwrap();
        let p = plane();
        record_with(
            &db,
            "a",
            json!({"temperature": 0}),
            "yes",
            "2026-12-10T10:00:00Z",
        );
        record_with(
            &db,
            "b",
            json!({"temperature": 1}),
            "yes",
            "2026-12-10T10:00:01Z",
        );
        let names = crate::config::Matched::default().0;
        let found = hit(lookup(
            &db,
            &matching(&p, &names),
            &read_with(json!({"temperature": 0.5})),
        )
        .unwrap());
        assert_eq!((found.runs, found.of), (2, 2));
        assert_eq!(
            found.params.as_deref(),
            Some("{}"),
            "none of the matched ones was set"
        );
        let temperature = ["temperature".to_string()];
        let split = hit(lookup(
            &db,
            &matching(&p, &temperature),
            &read_with(json!({"temperature": 1})),
        )
        .unwrap());
        assert_eq!(
            (split.run.as_str(), split.of),
            ("b", 1),
            "once named, it does"
        );
    }

    /// Takes the parameters off every answer, as a plane recorded before they were kept.
    fn unkept(db: &Database) {
        let handle = db.plane(plane().as_str()).unwrap();
        let mut txn = handle.write().unwrap();
        for node in handle.query().scan_label("Msg").nodes().unwrap() {
            for edge in handle.neighbors(node.id, Dir::In, Some(NEXT)).unwrap() {
                let null = dr_strange_core::PropDesc::new(PropValue::Null);
                txn.set_edge_prop(edge.edge, "params", null).unwrap();
            }
        }
        txn.commit().unwrap();
    }

    #[test]
    fn an_answer_recorded_before_parameters_were_kept_is_served_under_any_until_stamped() {
        let db = Database::in_memory().unwrap();
        let p = plane();
        record_with(
            &db,
            "old~1",
            json!({"reasoning_effort": "low"}),
            "yes",
            "2026-12-10T10:00:00Z",
        );
        record_with(
            &db,
            "old~2",
            json!({"reasoning_effort": "low"}),
            "yes",
            "2026-12-10T10:00:01Z",
        );
        unkept(&db);
        let names = crate::config::Matched::default().0;
        let high = read_with(json!({"reasoning_effort": "high"}));
        let found = hit(lookup(&db, &matching(&p, &names), &high).unwrap());
        assert_eq!((answered(&found), found.params.as_deref()), ("yes", None));

        let set = [crate::stamp::parse_param("reasoning_effort=low").unwrap()];
        let runs = ["prefix:old".to_string(), "gone".to_string()];
        let preview =
            crate::stamp::stamp_params(&db, &p, &runs, &set, fold::Mode::Preview).unwrap();
        assert_eq!(
            (preview.runs.len(), preview.answers, preview.applied),
            (2, 2, false)
        );
        assert_eq!(preview.unknown, ["gone"]);
        assert!(
            hit(lookup(&db, &matching(&p, &names), &high).unwrap())
                .params
                .is_none(),
            "a preview writes nothing"
        );
        let done = crate::stamp::stamp_params(&db, &p, &runs, &set, fold::Mode::Apply).unwrap();
        assert!(
            done.render(&p)
                .starts_with(r#"stamped `reasoning_effort="low"` on 2 answer(s) of 2 run(s)"#),
            "{}",
            done.render(&p)
        );
        let refused = miss(lookup(&db, &matching(&p, &names), &high).unwrap());
        assert!(
            refused
                .reason
                .contains(r#"only `{"reasoning_effort":"low"}`"#),
            "{}",
            refused.reason
        );
        let low = hit(lookup(
            &db,
            &matching(&p, &names),
            &read_with(json!({"reasoning_effort": "low"})),
        )
        .unwrap());
        assert_eq!(
            (low.runs, low.params.as_deref()),
            (2, Some(r#"{"reasoning_effort":"low"}"#))
        );
    }

    #[test]
    fn a_call_is_served_only_the_answers_recorded_for_the_model_it_names() {
        let db = Database::in_memory().unwrap();
        let p = plane();
        record_as(&db, "a1", "A", "A", "yes", "2026-12-10T10:00:00Z");
        record_as(&db, "a2", "A", "A", "yes", "2026-12-10T10:00:01Z");
        record_as(&db, "b1", "B", "B", "no", "2026-12-10T10:00:02Z");
        let q = read(&json!([user("q")]));
        let b = hit(lookup(&db, &asking(&p, "B"), &q).unwrap());
        assert_eq!((answered(&b), b.run.as_str()), ("no", "b1"));
        assert_eq!((b.runs, b.of), (1, 1), "A's runs are not counted");
        let a = hit(lookup(&db, &asking(&p, "A"), &q).unwrap());
        assert_eq!((answered(&a), a.runs, a.of), ("yes", 2, 2));
        let c = miss(lookup(&db, &asking(&p, "C"), &q).unwrap());
        assert!(
            c.reason
                .contains("no run asking for `C` answered here, only `A`, `B`"),
            "{}",
            c.reason
        );
        assert_eq!(
            c.siblings.len(),
            2,
            "what was recorded there is still named"
        );
        let any = hit(lookup(&db, &ask(&p, Format::OpenAi, None), &q).unwrap());
        assert_eq!(
            (answered(&any), any.of),
            ("yes", 3),
            "a call naming none, as before"
        );
        let pinned = Ask {
            pin: Some(Pin::Run("b1")),
            ..asking(&p, "A")
        };
        let crossed = hit(lookup(&db, &pinned, &q).unwrap());
        assert_eq!(answered(&crossed), "no", "a pin crosses models by name");
    }

    #[test]
    fn an_answer_is_found_by_the_model_its_request_named_not_the_one_reported() {
        let db = Database::in_memory().unwrap();
        let p = plane();
        record_as(
            &db,
            "dated",
            "gpt-x",
            "gpt-x-2026-01-01",
            "yes",
            "2026-12-10T10:00:00Z",
        );
        let q = read(&json!([user("q")]));
        let found = hit(lookup(&db, &asking(&p, "gpt-x"), &q).unwrap());
        assert_eq!(found.run, "dated");
        assert_eq!(
            found.model.as_deref(),
            Some("gpt-x-2026-01-01"),
            "as reported"
        );
        let reported = miss(lookup(&db, &asking(&p, "gpt-x-2026-01-01"), &q).unwrap());
        assert!(
            reported.reason.contains("only `gpt-x`"),
            "{}",
            reported.reason
        );
    }

    #[test]
    fn an_answer_recorded_without_its_requests_model_is_served_to_any() {
        let db = recorded();
        let p = plane();
        let q = read(&json!([user("q")]));
        let old = hit(lookup(&db, &asking(&p, "anything"), &q).unwrap());
        assert_eq!((answered(&old), old.of), ("yes", 3), "as before the filter");
        assert_eq!(old.model, None, "its response reported none");
    }

    #[test]
    fn replayed_copies_are_neither_served_nor_counted() {
        let db = recorded();
        let p = plane();
        let q = json!([user("q")]);
        for (n, at) in [
            "2026-12-10T11:00:00Z",
            "2026-12-10T11:00:01Z",
            "2026-12-10T11:00:02Z",
        ]
        .into_iter()
        .enumerate()
        {
            let call = json!({"messages": q});
            record_served(
                &db,
                &format!("copy{n}"),
                call,
                json!({}),
                ("no", at, true),
                Served::Replay,
            );
        }
        let read = read(&q);
        let served = hit(lookup(&db, &ask(&p, Format::OpenAi, None), &read).unwrap());
        assert_eq!((answered(&served), served.runs, served.of), ("yes", 2, 3));
        let pinned = miss(lookup(&db, &ask(&p, Format::OpenAi, Some("copy0")), &read).unwrap());
        assert!(
            pinned
                .reason
                .contains("`copy0` reached this point only as a replayed copy"),
            "{}",
            pinned.reason
        );

        let only = Database::in_memory().unwrap();
        let call = json!({"messages": q});
        record_served(
            &only,
            "copy",
            call,
            json!({}),
            ("no", "2026-12-10T11:00:00Z", true),
            Served::Replay,
        );
        let m = miss(lookup(&only, &ask(&p, Format::OpenAi, None), &read).unwrap());
        assert!(
            m.reason
                .contains("only replayed copies were recorded here (1)"),
            "{}",
            m.reason
        );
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
    fn a_call_after_the_tools_changed_mid_run_is_served_only_in_its_own_tools() {
        let db = Database::in_memory().unwrap();
        let p = plane();
        let first = json!([user("q")]);
        let later = json!([user("q"), {"role": "assistant", "content": "load"}, user("loaded")]);
        record_call(
            &db,
            "a",
            json!({"messages": first}),
            "load",
            "2026-12-10T10:00:00Z",
            true,
        );
        let grown = |convo: &Value| json!({"messages": convo, "tools": [{"name": "fs"}]});
        record_call(
            &db,
            "a",
            grown(&later),
            "done",
            "2026-12-10T10:00:01Z",
            true,
        );
        let read_call =
            |call: &Value| openai::request(call, &mut CallIds::default(), &Noise::none()).unwrap();

        let served = hit(lookup(
            &db,
            &ask(&p, Format::OpenAi, None),
            &read_call(&grown(&later)),
        )
        .unwrap());
        assert!(served.raw.contains("\"done\""), "{}", served.raw);
        assert_eq!((served.run.as_str(), served.of), ("a", 1));
        let opened = hit(lookup(&db, &ask(&p, Format::OpenAi, None), &read(&first)).unwrap());
        assert!(
            opened.raw.contains("\"load\""),
            "the opening call is still served"
        );

        let before = miss(lookup(&db, &ask(&p, Format::OpenAi, None), &read(&later)).unwrap());
        assert!(
            before.reason.contains("system prompt or tools"),
            "{}",
            before.reason
        );
        let other = json!({"messages": later, "tools": [{"name": "web"}]});
        let other = miss(lookup(&db, &ask(&p, Format::OpenAi, None), &read_call(&other)).unwrap());
        assert!(
            other.reason.contains("system prompt or tools"),
            "{}",
            other.reason
        );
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
