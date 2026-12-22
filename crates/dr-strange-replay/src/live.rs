//! Model calls folded one at a time, as `drsg serve` relays them.
//!
//! Each call arrives whole: the conversation so far, and the answer. It
//! continues the run whose last answer its conversation extends — among the
//! runs of the name a harness declared, when one is declared — and otherwise
//! starts a run. A run never forks: a call that extends none of a declared
//! name's runs starts its next one (`name~2`, `name~3`, …).
//!
//! A run is matched on its messages alone, so a call that changes the system
//! prompt or the tools still continues it; the change is counted, as an
//! import counts it.

use dr_strange_core::{Database, Dir, NodeRecord, PlaneHandle, Properties};

use serde_json::Value;

use crate::canon::{CallIds, Message, NodeKey};
use crate::claude_code::task_of;
use crate::error::Result;
use crate::fold::{
    self, Batch, ENDS, NEXT, OF, RUN, RunsPlane, Source, answer, int, opt, props, s, usage,
};
use crate::noise::Noise;
use crate::rev::{Stamp, Stamper};
use crate::runs;
use crate::sig::Signatures;
use crate::wire::{Request, Response, Usage};
use crate::{anthropic, gemini, openai, responses};

/// The wire format a call was made in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// Anthropic Messages.
    Anthropic,
    /// OpenAI Chat Completions.
    OpenAi,
    /// OpenAI Responses.
    Responses,
    /// Gemini `generateContent`.
    Gemini,
}

impl Format {
    /// The format a route names: `anthropic`, `openai`, `responses` or `gemini`.
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "anthropic" => Some(Format::Anthropic),
            "openai" => Some(Format::OpenAi),
            "responses" => Some(Format::Responses),
            "gemini" => Some(Format::Gemini),
            _ => None,
        }
    }

    /// Reads a request body in this format.
    pub fn request(self, body: &Value, ids: &mut CallIds, noise: &Noise) -> Result<Request> {
        match self {
            Format::Anthropic => anthropic::request(body, ids, noise),
            Format::OpenAi => openai::request(body, ids, noise),
            Format::Responses => responses::request(body, ids, noise),
            Format::Gemini => gemini::request(body, ids, noise),
        }
    }

    /// Reads a response body in this format, in the conversation `ids` belongs to.
    pub fn response(self, body: &Value, ids: &mut CallIds, noise: &Noise) -> Result<Response> {
        match self {
            Format::Anthropic => anthropic::response(body, ids, noise),
            Format::OpenAi => openai::response(body, ids, noise),
            Format::Responses => responses::response(body, ids, noise),
            Format::Gemini => gemini::response(body, ids, noise),
        }
    }

    /// The id a response body gives itself, if any.
    pub fn response_id(self, body: &Value) -> Option<String> {
        let field = match self {
            Format::Anthropic | Format::OpenAi | Format::Responses => "id",
            Format::Gemini => "responseId",
        };
        body.get(field).and_then(Value::as_str).map(str::to_string)
    }

    /// Sets every count in a response body's token usage to zero.
    pub fn zero_usage(self, body: &mut Value) {
        let field = match self {
            Format::Anthropic | Format::OpenAi | Format::Responses => "usage",
            Format::Gemini => "usageMetadata",
        };
        if let Some(usage) = body.get_mut(field) {
            zeroed(usage);
        }
    }

    /// The format as stored on an answer's hop.
    pub fn as_str(self) -> &'static str {
        match self {
            Format::Anthropic => "anthropic",
            Format::OpenAi => "openai",
            Format::Responses => "responses",
            Format::Gemini => "gemini",
        }
    }
}

/// `value` with every number in it, however deep, zero.
fn zeroed(value: &mut Value) {
    match value {
        Value::Number(n) => *n = 0.into(),
        Value::Array(items) => items.iter_mut().for_each(zeroed),
        Value::Object(fields) => fields.values_mut().for_each(zeroed),
        _ => {}
    }
}

/// Where an answer came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Served {
    /// The model, called for it.
    Live,
    /// A recorded run, replayed.
    Replay,
}

impl Served {
    /// The origin as stored on an answer's hop.
    pub fn as_str(self) -> &'static str {
        match self {
            Served::Live => "live",
            Served::Replay => "replay",
        }
    }
}

/// One relayed call.
#[derive(Debug, Clone, Copy)]
pub struct Call<'a> {
    /// The format it was made in.
    pub format: Format,
    /// What was asked.
    pub request: &'a Request,
    /// What was answered.
    pub response: &'a Response,
    /// The answer's body as the client received it, for a replay to serve;
    /// `None` when what was recorded is not a body any client received.
    pub raw: Option<&'a str>,
    /// The answer's id.
    pub request_id: &'a str,
    /// When it was answered.
    pub at: &'a str,
    /// Where the answer came from.
    pub served: Served,
    /// The run a replayed answer was served from.
    pub replayed_from: Option<&'a str>,
    /// The call ids the wire carried, which tell apart conversations that say the same.
    pub wire: Wire<'a>,
}

/// The raw call ids of one call: those its request carried and those its answer issued.
#[derive(Debug, Clone, Copy, Default)]
pub struct Wire<'a> {
    /// The ids the request carried.
    pub asked: &'a [String],
    /// The ids the answer issued.
    pub answered: &'a [String],
}

/// Where calls are folded, and under what rules.
#[derive(Debug, Clone, Copy)]
pub struct Recorder<'a> {
    /// The plane.
    pub plane: &'a RunsPlane,
    /// What saw the calls: the proxy, or an agent's own export.
    pub source: Source,
    /// The run name a harness declared, if any.
    pub declared: Option<&'a str>,
    /// The `[replay.signature]` rules each answer is signed under.
    pub signatures: &'a Signatures,
    /// The fingerprint of the normalisation rules the call was read under.
    pub rules: Option<&'a str>,
    /// Where the agent's code stood, read once at a run's first call.
    pub stamp: &'a Stamper,
}

/// What one call did to the plane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Appended {
    /// The run's name.
    pub run: String,
    /// Whether it continued a run rather than starting one.
    pub continued: bool,
    /// Messages written to the run's path, the answer included.
    pub messages: usize,
    /// The answer's node key.
    pub answer: String,
    /// The run's node key.
    pub key: String,
}

const KIND: &str = "run";
/// A run's property holding every raw call id its answers issued, space-separated.
const WIRE_IDS: &str = "wire_ids";

/// Where a call joins the plane: after which message, of which run.
struct Joint<'r> {
    /// The run continued, if one is.
    run: Option<&'r NodeRecord>,
    /// How many of the request's messages that run already holds.
    held: usize,
    /// The node the new messages hang from.
    at: NodeKey,
    /// The task a new run points at.
    task: Option<NodeKey>,
    /// The run's environment key.
    env: String,
    /// This call's own environment key.
    call_env: NodeKey,
    /// Whether this call names another environment than the run's.
    env_changed: bool,
}

/// Folds `call` into the plane, creating the plane if need be.
pub fn append(db: &Database, rec: &Recorder<'_>, call: &Call<'_>) -> Result<Appended> {
    let handle = fold::open_or_create(db, rec.plane)?;
    let messages = &call.request.messages;
    let chain = chain(messages);
    // Held from before the runs are read, so concurrent calls never pick the same run.
    let mut txn = handle.write()?;
    let runs = live_runs(&handle, rec.source, rec.declared)?;
    let carries = |r: &NodeRecord| {
        let ids = runs::text(r, WIRE_IDS);
        ids.split(' ')
            .any(|id| !id.is_empty() && call.wire.asked.iter().any(|a| a == id))
    };
    let found = (1..=messages.len()).rev().find_map(|k| {
        runs.iter()
            .filter(|r| runs::text(r, "tail") == chain[k].as_str())
            .max_by_key(|r| (carries(r), runs::text(r, "ended")))
            .map(|r| (k, r))
    });
    let run_name = match found {
        Some((_, run)) => name_of(run, rec.source),
        None => fresh_name(&runs, rec.source, rec.declared, call.at),
    };
    let run_key = NodeKey::named(KIND, &format!("{}:{run_name}", rec.source.as_str()));
    let hop = |fired: &[String]| hop(&run_key, rec.source, fired);

    let mut batch = Batch::default();
    let joint = join(
        &handle,
        &mut batch,
        found,
        call.request,
        LiveRun {
            key: &run_key,
            source: rec.source,
        },
    )?;
    let mut at = joint.at.clone();
    for (msg, fired) in messages[joint.held..]
        .iter()
        .zip(&call.request.rules[joint.held..])
    {
        at = batch.msg(&at, msg, hop(fired));
    }
    let mut answer_hop = hop(&call.response.rules);
    answer_hop.extend(answer(
        rec.signatures,
        call.request,
        call.response,
        call.request_id,
        call.at,
    ));
    answer_hop.extend(props([
        ("format", s(call.format.as_str())),
        ("served", s(call.served.as_str())),
        ("env", s(joint.call_env.as_str())),
    ]));
    if let Some(from) = call.replayed_from {
        answer_hop.extend(props([("replayed_from", s(from))]));
    }
    if let Some(raw) = call.raw {
        answer_hop.extend(props([
            ("raw", s(raw)),
            ("params", s(&call.request.params.to_json())),
        ]));
    }
    at = batch.msg(&at, &call.response.message, answer_hop);
    batch.edge(&run_key, &at, ENDS, Properties::new());
    let summary = Summary {
        joint: &joint,
        call,
        tail: NodeKey::child(&chain[messages.len()], &call.response.message),
        rec,
        run_name: &run_name,
    }
    .props();

    match joint.run {
        Some(run) => {
            for n in handle.neighbors(run.id, Dir::Out, Some(ENDS))? {
                txn.delete_edge(n.edge)?;
            }
            batch.upsert(&mut txn)?;
            for (key, prop) in summary {
                txn.set_prop(run.id, &key, prop)?;
            }
        }
        None => {
            unclaimed(&handle, &run_key, &run_name)?;
            batch.node(&run_key, RUN, summary);
            if let Some(task) = &joint.task {
                batch.edge(&run_key, task, OF, Properties::new());
            }
            batch.upsert(&mut txn)?;
        }
    }
    txn.commit()?;
    Ok(Appended {
        run: self::run_name(run_key.as_str()),
        continued: joint.run.is_some(),
        messages: messages.len() - joint.held + 1,
        answer: at.as_str().to_string(),
        key: run_key.as_str().to_string(),
    })
}

/// Refuses a new run whose key is already on the plane, rather than skip it.
fn unclaimed(handle: &PlaneHandle<'_>, key: &NodeKey, name: &str) -> Result<()> {
    match handle.node_by_key(key.as_str())? {
        Some(_) => Err(crate::Error::RunTaken(name.to_string())),
        None => Ok(()),
    }
}

/// Where a call joins the plane, queueing a new run's opening into `batch`.
fn join<'r>(
    handle: &PlaneHandle<'_>,
    batch: &mut Batch,
    found: Option<(usize, &'r NodeRecord)>,
    request: &Request,
    run: LiveRun<'_>,
) -> Result<Joint<'r>> {
    let messages = &request.messages;
    Ok(match found {
        Some((held, run)) => {
            let env = runs::text(run, "env");
            let task = stored_key(handle, run, OF)?;
            let call_env = fold::env_key(&task, request);
            Joint {
                run: Some(run),
                held,
                at: stored_key(handle, run, ENDS)?,
                task: None,
                env_changed: call_env.as_str() != env,
                call_env,
                env,
            }
        }
        None => {
            let (task, env) = batch.opening(&task_of(messages).unwrap_or_default(), request);
            batch.edge(
                &task,
                &env,
                NEXT,
                hop(run.key, run.source, &request.system_rules),
            );
            Joint {
                run: None,
                held: 0,
                env: env.as_str().to_string(),
                call_env: env.clone(),
                at: env,
                task: Some(task),
                env_changed: false,
            }
        }
    })
}

/// A live run's key and the source that records it.
#[derive(Clone, Copy)]
struct LiveRun<'a> {
    key: &'a NodeKey,
    source: Source,
}

/// A hop's properties on `run`, naming the user's rules that changed its message.
fn hop(run: &NodeKey, source: Source, fired: &[String]) -> Properties {
    let mut p = props([("run", s(run.as_str())), ("source", s(source.as_str()))]);
    if !fired.is_empty() {
        p.extend(props([("rules", s(&fired.join(",")))]));
    }
    p
}

/// The key of the node `run`'s `ty` edge points at.
fn stored_key(handle: &PlaneHandle<'_>, run: &NodeRecord, ty: &str) -> Result<NodeKey> {
    let target = match handle.neighbors(run.id, Dir::Out, Some(ty))?.first() {
        Some(n) => handle.node(n.node)?,
        None => None,
    };
    match target.and_then(|t| t.external_key) {
        Some(key) => Ok(NodeKey::stored(key)),
        None => Err(crate::Error::Malformed {
            format: "runs plane",
            what: format!(
                "run `{}` has no `{ty}` edge",
                run_name(run.external_key.as_deref().unwrap_or_default())
            ),
        }),
    }
}

/// The run's totals after one more call.
struct Summary<'a> {
    joint: &'a Joint<'a>,
    call: &'a Call<'a>,
    tail: NodeKey,
    rec: &'a Recorder<'a>,
    run_name: &'a str,
}

impl Summary<'_> {
    /// `replay` once any of the run's answers was served from the recording,
    /// else `live`.
    fn served(&self, before: Option<&NodeRecord>) -> &'static str {
        let was = before.is_some_and(|r| runs::text(r, "served") == "replay");
        if was || self.call.served == Served::Replay {
            "replay"
        } else {
            "live"
        }
    }

    fn props(&self) -> Properties {
        let before = self.joint.run;
        let was = |key: &str| before.map_or(0, |r| u64::try_from(runs::int(r, key)).unwrap_or(0));
        let u = self.call.response.usage;
        let total = Usage {
            input: was("input_tokens") + u.input,
            output: was("output_tokens") + u.output,
            cache_read: was("cache_read_tokens") + u.cache_read,
            cache_write: was("cache_write_tokens") + u.cache_write,
        };
        let replayed = self.call.served == Served::Replay;
        let r = if replayed { u } else { Usage::default() };
        let replayed_total = Usage {
            input: was("replayed_input_tokens") + r.input,
            output: was("replayed_output_tokens") + r.output,
            cache_read: was("replayed_cache_read_tokens") + r.cache_read,
            cache_write: was("replayed_cache_write_tokens") + r.cache_write,
        };
        let started = before.map_or_else(|| self.call.at.to_string(), |r| runs::text(r, "started"));
        let mut p = props([
            ("source", s(self.rec.source.as_str())),
            ("session", s(self.run_name)),
            ("started", s(&started)),
            ("ended", s(self.call.at)),
            ("calls", int(was("calls") + 1)),
            (
                "env_changes",
                int(was("env_changes") + u64::from(self.joint.env_changed)),
            ),
            ("model", opt(self.call.response.model.as_deref())),
            ("served", s(self.served(before))),
            ("env", s(&self.joint.env)),
            ("tail", s(self.tail.as_str())),
        ]);
        let mut ids = before.map(|r| runs::text(r, WIRE_IDS)).unwrap_or_default();
        for id in self.call.wire.answered {
            ids.push(' ');
            ids.push_str(id);
        }
        p.extend(props([(WIRE_IDS, s(ids.trim()))]));
        p.extend(usage(total));
        p.extend(props([(
            "replayed_calls",
            int(was("replayed_calls") + u64::from(replayed)),
        )]));
        p.extend(
            usage(replayed_total)
                .into_iter()
                .map(|(k, v)| (format!("replayed_{k}"), v)),
        );
        if let Some(rules) = self.rec.rules {
            p.extend(props([("rules", s(rules))]));
        }
        if let Some(sig_rules) = self.rec.signatures.fingerprint() {
            p.extend(props([("sig_rules", s(&sig_rules))]));
        }
        let stamp = match before {
            Some(run) => Stamp::kept(run),
            None => self
                .rec
                .stamp
                .read()
                .map(|s| s.entries())
                .unwrap_or_default(),
        };
        for (key, value) in stamp {
            p.extend(props([(key, s(&value))]));
        }
        p
    }
}

/// The live runs `source` recorded, only those of `declared`'s name when one
/// is declared. An import's runs share a source but not the named key.
fn live_runs(
    handle: &PlaneHandle<'_>,
    source: Source,
    declared: Option<&str>,
) -> Result<Vec<NodeRecord>> {
    let prefix = format!("{KIND}:{}:", source.as_str());
    Ok(handle
        .query()
        .scan_label("Run")
        .nodes()?
        .into_iter()
        .filter(|r| {
            r.external_key
                .as_deref()
                .is_some_and(|k| k.starts_with(&prefix))
        })
        .filter(|r| {
            declared.is_none_or(|d| {
                let name = name_of(r, source);
                name == d || base(&name) == d
            })
        })
        .collect())
}

/// A live run's name: its key without the `run:<source>:` prefix.
fn name_of(run: &NodeRecord, source: Source) -> String {
    let key = run.external_key.as_deref().unwrap_or_default();
    let prefix = format!("{KIND}:{}:", source.as_str());
    key.strip_prefix(&prefix).unwrap_or(key).to_string()
}

/// A run key as a person names it: a proxy run by its name, another live run
/// as `<source>:<name>`, an imported one whole.
pub(crate) fn run_name(key: &str) -> String {
    let proxy = format!("{KIND}:{}:", Source::PROXY.as_str());
    if let Some(name) = key.strip_prefix(&proxy) {
        return name.to_string();
    }
    match key.strip_prefix(&format!("{KIND}:")) {
        Some(named) if named.contains(':') => named.to_string(),
        _ => key.to_string(),
    }
}

/// A name without its `~n` suffix: the name a harness declared.
pub(crate) fn base(name: &str) -> &str {
    name.rsplit_once('~')
        .filter(|(_, n)| n.parse::<u32>().is_ok())
        .map_or(name, |(b, _)| b)
}

/// The name a new run takes: the declared one, or its next free `~n`; else
/// one made from when it started.
fn fresh_name(runs: &[NodeRecord], source: Source, declared: Option<&str>, at: &str) -> String {
    let taken: Vec<String> = runs.iter().map(|r| name_of(r, source)).collect();
    let stem = match declared {
        Some(d) => d.to_string(),
        None => {
            let stamp: String = at.chars().filter(char::is_ascii_digit).take(14).collect();
            format!("auto-{stamp}")
        }
    };
    if !taken.contains(&stem) {
        return stem;
    }
    (2..)
        .map(|n| format!("{stem}~{n}"))
        .find(|name| !taken.contains(name))
        .unwrap_or(stem)
}

/// Each prefix's key over messages alone: `chain[k]` covers the first `k`.
fn chain(messages: &[Message]) -> Vec<NodeKey> {
    let mut out = vec![NodeKey::of("chain", &[])];
    for m in messages {
        out.push(NodeKey::child(&out[out.len() - 1], m));
    }
    out
}

#[cfg(test)]
mod tests {
    use ahash::AHashSet;
    use dr_strange_core::{PropValue, Properties};
    use serde_json::{Value, json};

    use super::*;
    use crate::canon::CallIds;
    use crate::noise::Noise;
    use crate::openai;
    use crate::path::Paths;

    const PLANE: &str = "agent";

    fn call(
        db: &Database,
        declared: Option<&str>,
        convo: Value,
        answer: &str,
        at: &str,
    ) -> Appended {
        call_from(db, Source::PROXY, declared, convo, answer, at)
    }

    fn call_from(
        db: &Database,
        source: Source,
        declared: Option<&str>,
        convo: Value,
        answer: &str,
        at: &str,
    ) -> Appended {
        call_as(db, (source, declared), convo, (answer, at, Served::Live))
    }

    /// One call of `declared`'s run from `source`, answered `answer` at `at`
    /// and served as `served`.
    fn call_as(
        db: &Database,
        who: (Source, Option<&str>),
        convo: Value,
        how: (&str, &str, Served),
    ) -> Appended {
        call_wired(db, who, convo, how, Wire::default())
    }

    /// [`call_as`], its request having carried and its answer issued the raw call ids `wire` names.
    fn call_wired(
        db: &Database,
        (source, declared): (Source, Option<&str>),
        convo: Value,
        (answer, at, served): (&str, &str, Served),
        wire: Wire<'_>,
    ) -> Appended {
        let mut ids = CallIds::default();
        let noise = Noise::none();
        let request = openai::request(
            &json!({"model": "m", "messages": convo, "temperature": 0}),
            &mut ids,
            &noise,
        )
        .unwrap();
        let raw = json!({"model": "m", "choices": [{"finish_reason": "stop",
            "message": {"role": "assistant", "content": answer}}],
            "usage": {"prompt_tokens": 10, "completion_tokens": 2}});
        let response = openai::response(&raw, &mut ids, &noise).unwrap();
        let plane = RunsPlane::of(PLANE);
        let rec = Recorder {
            plane: &plane,
            source,
            declared,
            signatures: Signatures::none_ref(),
            rules: None,
            stamp: &Stamper::NONE,
        };
        let raw = raw.to_string();
        let call = Call {
            format: Format::OpenAi,
            request: &request,
            response: &response,
            raw: Some(&raw),
            request_id: &format!("id-{at}"),
            at,
            served,
            replayed_from: (served == Served::Replay).then_some("earlier"),
            wire,
        };
        append(db, &rec, &call).unwrap()
    }

    fn user(text: &str) -> Value {
        json!({"role": "user", "content": text})
    }

    fn assistant(text: &str) -> Value {
        json!({"role": "assistant", "content": text})
    }

    fn run<'db>(handle: &PlaneHandle<'db>, name: &str) -> NodeRecord {
        handle
            .node_by_key(&format!("run:proxy:{name}"))
            .unwrap()
            .unwrap_or_else(|| panic!("no run `{name}`"))
    }

    fn num(props: &Properties, key: &str) -> i64 {
        match props.get(key).map(|p| &p.value) {
            Some(PropValue::Int(n)) => *n,
            other => panic!("`{key}` is {other:?}"),
        }
    }

    #[test]
    fn concurrent_first_calls_under_one_name_each_start_their_own_run() {
        const N: usize = 8;
        let db = Database::in_memory().unwrap();
        let gate = std::sync::Barrier::new(N);
        let names: Vec<String> = std::thread::scope(|s| {
            let calls: Vec<_> = (0..N)
                .map(|i| {
                    let (db, gate) = (&db, &gate);
                    s.spawn(move || {
                        gate.wait();
                        let convo = json!([user(&format!("task {i}"))]);
                        call(db, Some("batch"), convo, "done", "2026-12-22T10:00:00Z").run
                    })
                })
                .collect();
            calls.into_iter().map(|c| c.join().unwrap()).collect()
        });
        let distinct: AHashSet<&String> = names.iter().collect();
        assert_eq!(distinct.len(), N, "every call took its own name: {names:?}");

        let handle = db.plane("agent_runs").unwrap();
        let runs = handle.query().scan_label("Run").nodes().unwrap();
        assert_eq!(runs.len(), N);
        for r in &runs {
            assert_eq!(num(&r.properties, "calls"), 1, "{:?}", r.external_key);
            let ends = handle.neighbors(r.id, Dir::Out, Some(ENDS)).unwrap();
            assert_eq!(ends.len(), 1, "{:?}", r.external_key);
        }
    }

    #[test]
    fn a_declared_name_ending_in_a_number_takes_its_own_next_name() {
        let db = Database::in_memory().unwrap();
        let at = "2026-12-22T10:00:00Z";
        let first = call(&db, Some("x~2"), json!([user("a")]), "1", at);
        let second = call(&db, Some("x~2"), json!([user("b")]), "2", at);
        assert_eq!(first.run, "x~2");
        assert_eq!(second.run, "x~2~2");
    }

    #[test]
    fn a_conversation_called_twice_is_one_run_ending_at_its_latest_answer() {
        let db = Database::in_memory().unwrap();
        let first = call(&db, None, json!([user("hi")]), "a1", "2026-12-10T10:00:00Z");
        assert!(!first.continued);
        assert_eq!(first.messages, 2);
        let second = call(
            &db,
            None,
            json!([user("hi"), assistant("a1"), user("more")]),
            "a2",
            "2026-12-10T10:00:05Z",
        );
        assert_eq!(second.run, first.run);
        assert!(second.continued);
        assert_eq!(second.messages, 2, "the new question and its answer");

        let handle = db.plane("agent_runs").unwrap();
        assert_eq!(handle.query().scan_label("Run").nodes().unwrap().len(), 1);
        let node = run(&handle, &first.run);
        assert_eq!(num(&node.properties, "calls"), 2);
        assert_eq!(num(&node.properties, "input_tokens"), 20);
        assert_eq!(runs::text(&node, "started"), "2026-12-10T10:00:00Z");
        assert_eq!(runs::text(&node, "ended"), "2026-12-10T10:00:05Z");
        let task = handle.neighbors(node.id, Dir::Out, Some(OF)).unwrap()[0].node;
        let path = Paths::new(&handle)
            .of_run(node.external_key.clone().unwrap(), task)
            .unwrap();
        assert_eq!(path.nodes.len(), 6, "task, env, hi, a1, more, a2");
        let end = handle.neighbors(node.id, Dir::Out, Some(ENDS)).unwrap();
        assert_eq!(end.len(), 1, "the old end is moved, not kept");
        assert_eq!(path.nodes.last(), Some(&end[0].node));
    }

    #[test]
    fn an_unrelated_conversation_starts_another_run_named_apart() {
        let db = Database::in_memory().unwrap();
        let at = "2026-12-10T10:00:00Z";
        let a = call(&db, None, json!([user("one")]), "x", at);
        let b = call(&db, None, json!([user("two")]), "y", at);
        assert_eq!(a.run, "auto-20261210100000");
        assert_eq!(b.run, "auto-20261210100000~2");
        assert!(!b.continued);
    }

    #[test]
    fn a_declared_name_is_used_and_what_does_not_extend_it_takes_the_next() {
        let db = Database::in_memory().unwrap();
        let at = "2026-12-10T10:00:00Z";
        assert_eq!(
            call(&db, Some("exp"), json!([user("go")]), "a", at).run,
            "exp"
        );
        assert_eq!(
            call(&db, Some("exp"), json!([user("aside")]), "b", at).run,
            "exp~2"
        );
        let back = call(
            &db,
            Some("exp"),
            json!([user("go"), assistant("a"), user("on")]),
            "c",
            at,
        );
        assert_eq!(back.run, "exp");
        assert!(back.continued);
        let other = call(
            &db,
            Some("new"),
            json!([user("go"), assistant("a"), user("on")]),
            "c",
            at,
        );
        assert_eq!(other.run, "new", "another name never continues `exp`");
    }

    #[test]
    fn a_changed_system_prompt_continues_the_run_and_is_counted() {
        let db = Database::in_memory().unwrap();
        let at = "2026-12-10T10:00:00Z";
        let first = call(
            &db,
            None,
            json!([{"role": "system", "content": "s1"}, user("hi")]),
            "a",
            at,
        );
        let second = call(
            &db,
            None,
            json!([{"role": "system", "content": "s2"}, user("hi"), assistant("a"), user("on")]),
            "b",
            at,
        );
        assert_eq!(second.run, first.run);
        let handle = db.plane("agent_runs").unwrap();
        assert_eq!(num(&run(&handle, &first.run).properties, "env_changes"), 1);
    }

    #[test]
    fn a_run_is_a_replay_once_any_answer_was_served_from_the_recording() {
        let db = Database::in_memory().unwrap();
        let first = json!([user("hi")]);
        let second = json!([user("hi"), assistant("a1"), user("more")]);
        let third = json!([
            user("hi"),
            assistant("a1"),
            user("more"),
            assistant("a2"),
            user("end")
        ]);
        let live = |convo: Value, answer, at| {
            call_as(
                &db,
                (Source::PROXY, Some("x")),
                convo,
                (answer, at, Served::Live),
            )
        };
        let done = live(first, "a1", "2026-12-10T10:00:00Z");
        let handle = db.plane("agent_runs").unwrap();
        let served = |handle: &PlaneHandle<'_>| runs::text(&run(handle, &done.run), "served");
        assert_eq!(served(&handle), "live");
        call_as(
            &db,
            (Source::PROXY, Some("x")),
            second,
            ("a2", "2026-12-10T10:00:01Z", Served::Replay),
        );
        let handle = db.plane("agent_runs").unwrap();
        assert_eq!(served(&handle), "replay");
        live(third, "a3", "2026-12-10T10:00:02Z");
        let handle = db.plane("agent_runs").unwrap();
        assert_eq!(served(&handle), "replay", "it stays a replay");
    }

    #[test]
    fn a_run_counts_its_replayed_calls_and_their_tokens_apart_and_names_where_each_came_from() {
        let db = Database::in_memory().unwrap();
        let convo = [
            json!([user("hi")]),
            json!([user("hi"), assistant("a1"), user("more")]),
            json!([
                user("hi"),
                assistant("a1"),
                user("more"),
                assistant("a2"),
                user("end")
            ]),
        ];
        let served = [Served::Live, Served::Replay, Served::Replay];
        let mut done = None;
        for (i, (convo, served)) in convo.into_iter().zip(served).enumerate() {
            let at = format!("2026-12-10T10:00:0{i}Z");
            let answer = format!("a{}", i + 1);
            done = Some(call_as(
                &db,
                (Source::PROXY, Some("x")),
                convo,
                (&answer, &at, served),
            ));
        }
        let done = done.unwrap();
        let handle = db.plane("agent_runs").unwrap();
        let node = run(&handle, &done.run);
        let n = |k| num(&node.properties, k);
        assert_eq!((n("calls"), n("replayed_calls")), (3, 2));
        assert_eq!((n("input_tokens"), n("output_tokens")), (30, 6));
        assert_eq!(
            (n("replayed_input_tokens"), n("replayed_output_tokens")),
            (20, 4)
        );
        let end = handle.neighbors(node.id, Dir::Out, Some(ENDS)).unwrap()[0].node;
        let into = handle.neighbors(end, Dir::In, Some(NEXT)).unwrap();
        let hop = handle.edge(into[0].edge).unwrap().unwrap();
        assert_eq!(
            hop.properties.get("replayed_from").map(|p| &p.value),
            Some(&PropValue::Str("earlier".into()))
        );
        let listed = runs::runs(&handle, &Default::default()).unwrap();
        assert!(
            listed.contains(
                "3 call(s), 2 replayed · m · tokens in 30 out 6 cache read 0 write 0, \
                 of which replayed in 20 out 4 cache read 0 write 0"
            ),
            "{listed}"
        );
    }

    #[test]
    fn zeroing_usage_clears_every_count_in_each_format_and_nothing_else() {
        let mut openai = json!({"id": "x", "usage": {"prompt_tokens": 5, "completion_tokens": 3,
            "completion_tokens_details": {"reasoning_tokens": 2}}});
        Format::OpenAi.zero_usage(&mut openai);
        assert_eq!(
            openai,
            json!({"id": "x", "usage": {"prompt_tokens": 0, "completion_tokens": 0,
                "completion_tokens_details": {"reasoning_tokens": 0}}})
        );
        let mut gemini = json!({"usageMetadata": {"promptTokenCount": 4, "thoughtsTokenCount": 9},
            "modelVersion": "g"});
        Format::Gemini.zero_usage(&mut gemini);
        assert_eq!(
            gemini,
            json!({"usageMetadata": {"promptTokenCount": 0, "thoughtsTokenCount": 0},
                "modelVersion": "g"})
        );
        let mut none = json!({"content": []});
        Format::Anthropic.zero_usage(&mut none);
        assert_eq!(none, json!({"content": []}), "no usage is left as it is");
    }

    #[test]
    fn the_answer_hop_keeps_what_a_replay_serves() {
        let db = Database::in_memory().unwrap();
        let done = call(&db, None, json!([user("hi")]), "a1", "2026-12-10T10:00:00Z");
        let handle = db.plane("agent_runs").unwrap();
        let node = run(&handle, &done.run);
        let end = handle.neighbors(node.id, Dir::Out, Some(ENDS)).unwrap()[0].node;
        let into = handle.neighbors(end, Dir::In, Some(NEXT)).unwrap();
        let hop = handle.edge(into[0].edge).unwrap().unwrap();
        let text = |k: &str| match hop.properties.get(k).map(|p| &p.value) {
            Some(PropValue::Str(v)) => v.clone(),
            other => panic!("`{k}` is {other:?}"),
        };
        assert_eq!(text("format"), "openai");
        assert_eq!(text("served"), "live");
        assert_eq!(text("request_id"), "id-2026-12-10T10:00:00Z");
        assert!(text("raw").contains("\"a1\""));
        assert_eq!(text("request_model"), "m", "the model the request named");
        assert_eq!(
            text("params"),
            r#"{"temperature":0}"#,
            "what else it asked with"
        );
    }

    #[test]
    fn each_format_reads_its_own_bodies_and_names_its_answers_id() {
        let noise = Noise::none();
        let bodies = [
            (
                Format::Anthropic,
                json!({"messages": [user("hi")]}),
                json!({"id": "msg_1", "content": "a"}),
            ),
            (
                Format::OpenAi,
                json!({"messages": [user("hi")]}),
                json!({"id": "chatcmpl-1", "choices": [{"message": {"role": "assistant", "content": "a"}}]}),
            ),
            (
                Format::Responses,
                json!({"input": [user("hi")]}),
                json!({"id": "resp_1", "output": [{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "a"}]}]}),
            ),
            (
                Format::Gemini,
                json!({"contents": [{"role": "user", "parts": [{"text": "hi"}]}]}),
                json!({"responseId": "r1", "candidates": [{"content": {"parts": [{"text": "a"}]}}]}),
            ),
        ];
        for (format, request, response) in bodies {
            assert_eq!(Format::parse(format.as_str()), Some(format));
            let mut ids = CallIds::default();
            let read = format.request(&request, &mut ids, &noise).unwrap();
            assert_eq!(read.messages.len(), 1, "{format:?}");
            let answer = format.response(&response, &mut ids, &noise).unwrap();
            assert_eq!(
                answer.message.role,
                crate::canon::Role::Assistant,
                "{format:?}"
            );
            assert!(format.response_id(&response).is_some(), "{format:?}");
        }
        assert_eq!(Format::parse("cohere"), None);
    }

    #[test]
    fn each_source_continues_only_its_own_runs_and_names_them_apart() {
        let db = Database::in_memory().unwrap();
        let first = json!([user("hi")]);
        let proxy = call(&db, None, first.clone(), "hello", "2026-12-10T10:00:00Z");
        let agent = call_from(
            &db,
            Source::CLAUDE_CODE,
            None,
            first,
            "hello",
            "2026-12-10T10:00:00Z",
        );
        assert!(
            !agent.continued,
            "a proxy run is not the agent's to continue"
        );
        let next = json!([user("hi"), {"role": "assistant", "content": "hello"}, user("more")]);
        let more = call_from(
            &db,
            Source::CLAUDE_CODE,
            None,
            next,
            "ok",
            "2026-12-10T10:01:00Z",
        );
        assert!(more.continued);
        assert_eq!(more.run, agent.run);
        assert_eq!(proxy.run, "auto-20261210100000");
        assert_eq!(agent.run, "claude-code:auto-20261210100000");
        assert_eq!(run_name("run:claude-code:x"), "claude-code:x");
        assert_eq!(run_name("run:proxy:x"), "x");
        assert_eq!(
            run_name("run:0a1b"),
            "run:0a1b",
            "an imported run's key is whole"
        );
    }

    #[test]
    fn only_a_numeric_suffix_is_a_run_number() {
        assert_eq!(base("exp~2"), "exp");
        assert_eq!(base("exp~x"), "exp~x");
        assert_eq!(base("exp"), "exp");
    }

    #[test]
    fn a_call_continues_the_run_whose_answers_issued_the_ids_it_carries() {
        let db = Database::in_memory().unwrap();
        let who = (Source::PROXY, Some("x"));
        let first = [user("hi")];
        let issued = |id: &str| vec![id.to_string()];
        let (a, b) = (issued("call_a"), issued("call_b"));
        let one = call_wired(
            &db,
            who,
            json!(first),
            ("hello", "2026-12-18T00:00:01Z", Served::Live),
            Wire {
                asked: &[],
                answered: &a,
            },
        );
        let two = call_wired(
            &db,
            who,
            json!(first),
            ("hello", "2026-12-18T00:00:02Z", Served::Live),
            Wire {
                asked: &[],
                answered: &b,
            },
        );
        assert_ne!(one.run, two.run, "the same words, two runs");
        let next = json!([user("hi"), {"role": "assistant", "content": "hello"}, user("more")]);
        let carried = call_wired(
            &db,
            who,
            next.clone(),
            ("ok", "2026-12-18T00:00:03Z", Served::Live),
            Wire {
                asked: &a,
                answered: &[],
            },
        );
        assert_eq!(
            carried.run, one.run,
            "the run that issued call_a, though the other ended later"
        );
        let bare = call(&db, Some("x"), next, "ok", "2026-12-18T00:00:04Z");
        assert_eq!(
            bare.run, two.run,
            "with no ids to go by, the run still ending there"
        );
    }
}
